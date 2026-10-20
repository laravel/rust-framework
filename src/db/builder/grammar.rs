//! SQL compilation for PostgreSQL, MySQL and SQLite.
//!
//! The compiler writes each placeholder as it binds the value, so bindings always match their
//! placeholders' order, including inside raw fragments and subqueries.

use std::fmt::Write;

use crate::db::{Driver, Value};
use crate::{Error, Result};

use super::expr::{Comparison, DatePart, Direction, Expr, Fragment, Matching, Node, Order};
use super::{JoinKind, JoinSource, Lock, Rows, Select, col};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Aggregate {
    Count,
    Min,
    Max,
    Sum,
    Avg,
}

impl Aggregate {
    const fn function(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Min => "min",
            Self::Max => "max",
            Self::Sum => "sum",
            Self::Avg => "avg",
        }
    }
}

/// How an insert treats rows that already exist.
pub(super) enum Insert {
    Plain,
    Ignore,
    Upsert {
        unique_by: Vec<String>,
        update: Vec<String>,
    },
    ReturningId(&'static str),
}

pub(super) struct Compiler {
    driver: Driver,
    sql: String,
    bindings: Vec<Value<'static>>,
}

const fn dialect(driver: Driver) -> &'static str {
    match driver {
        Driver::Postgres => "PostgreSQL",
        Driver::MySql => "MySQL",
        Driver::Sqlite => "SQLite",
    }
}

impl Compiler {
    pub(super) const fn new(driver: Driver) -> Self {
        Self {
            driver,
            sql: String::new(),
            bindings: Vec::new(),
        }
    }

    pub(super) fn finish(self) -> (String, Vec<Value<'static>>) {
        (self.sql, self.bindings)
    }

    fn unsupported(&self, feature: &str) -> Error {
        Error::msg(
            500,
            format!(
                "The query builder doesn't support {feature} on {}",
                dialect(self.driver)
            ),
        )
    }

    fn push(&mut self, sql: &str) {
        self.sql.push_str(sql);
    }

    fn bind(&mut self, value: Value<'static>) {
        // PostgreSQL caches a statement's parameter types by its text, and builders produce the same text
        // for `eq(1)` and `eq(1_i64)`, so numbers always bind at their widest...
        let value = match (self.driver, value) {
            (Driver::Postgres, Value::SmallInteger(value)) => Value::BigInteger(value.map(i64::from)),
            (Driver::Postgres, Value::Integer(value)) => Value::BigInteger(value.map(i64::from)),
            (Driver::Postgres, Value::Real(value)) => Value::Double(value.map(f64::from)),
            (_, value) => value,
        };
        self.bindings.push(value);
        if self.driver == Driver::Postgres {
            write!(self.sql, "${}", self.bindings.len()).expect("writing to a String cannot fail");
        } else {
            self.sql.push('?');
        }
    }

    fn quote(&mut self, identifier: &str) {
        if identifier == "*" {
            self.sql.push('*');
            return;
        }

        let quote = if self.driver == Driver::MySql { '`' } else { '"' };
        self.sql.push(quote);
        for c in identifier.chars() {
            if c == quote {
                self.sql.push(quote);
            }
            self.sql.push(c);
        }
        self.sql.push(quote);
    }

    /// Quote a possibly qualified and aliased name, such as `users.name as author`.
    fn wrap(&mut self, name: &str) {
        if let Some((name, alias)) = split_alias(name) {
            self.wrap(name);
            self.push(" as ");
            self.quote(alias);
            return;
        }

        for (index, part) in name.trim().split('.').enumerate() {
            if index > 0 {
                self.sql.push('.');
            }
            self.quote(part);
        }
    }

    fn list<T>(&mut self, items: &[T], mut item: impl FnMut(&mut Self, &T) -> Result<()>) -> Result<()> {
        for (index, value) in items.iter().enumerate() {
            if index > 0 {
                self.push(", ");
            }
            item(self, value)?;
        }

        Ok(())
    }

    fn values(&mut self, values: &[Value<'static>]) {
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                self.push(", ");
            }
            self.bind(value.clone());
        }
    }

    pub(super) fn select(&mut self, select: &Select) -> Result<()> {
        if select.unions.is_empty() {
            self.select_body(select)?;
            self.orders_and_limit(select)?;
            self.lock(select);
            return Ok(());
        }

        // The base query's sorts and limit apply to the combined result, while each union keeps its own...
        self.union_part(|compiler| compiler.select_body(select))?;
        for union in &select.unions {
            self.push(if union.all { " union all " } else { " union " });
            self.union_part(|compiler| compiler.select(&union.query))?;
        }
        self.orders_and_limit(select)
    }

    fn union_part(&mut self, part: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.push(if self.driver == Driver::Sqlite {
            "select * from ("
        } else {
            "("
        });
        part(self)?;
        self.push(")");
        Ok(())
    }

    fn select_body(&mut self, select: &Select) -> Result<()> {
        self.push(if select.distinct { "select distinct " } else { "select " });
        if select.columns.is_empty() {
            self.push("*");
        } else {
            self.list(&select.columns, Self::expr)?;
        }
        self.from(select)?;

        if !select.groups.is_empty() {
            self.push(" group by ");
            self.list(&select.groups, Self::expr)?;
        }
        if !select.havings.is_empty() {
            self.push(" having ");
            self.conjunction(&select.havings, " and ")?;
        }

        Ok(())
    }

    /// The `from`, `join` and `where` clauses.
    fn from(&mut self, select: &Select) -> Result<()> {
        self.push(" from ");
        self.wrap(&select.table);
        self.joins(select)?;
        self.filters(select)
    }

    fn joins(&mut self, select: &Select) -> Result<()> {
        for join in &select.joins {
            self.push(match join.kind {
                JoinKind::Inner => " inner join ",
                JoinKind::Left => " left join ",
                JoinKind::Right => " right join ",
                JoinKind::Cross => " cross join ",
            });
            match &join.source {
                JoinSource::Table(table) => self.wrap(table),
                JoinSource::Subquery(query, alias) => {
                    self.push("(");
                    self.select(query)?;
                    self.push(") as ");
                    self.quote(alias);
                }
            }
            if let Some(on) = &join.on {
                self.push(" on ");
                self.expr(on)?;
            }
        }

        Ok(())
    }

    fn filters(&mut self, select: &Select) -> Result<()> {
        if select.filters.is_empty() {
            return Ok(());
        }

        self.push(" where ");
        self.conjunction(&select.filters, " and ")
    }

    fn orders_and_limit(&mut self, select: &Select) -> Result<()> {
        self.orders(&select.orders)?;
        self.limit(select.limit, select.offset);
        Ok(())
    }

    fn orders(&mut self, orders: &[Order]) -> Result<()> {
        if orders.is_empty() {
            return Ok(());
        }

        self.push(" order by ");
        self.list(orders, |compiler, order| {
            compiler.expr(&order.expr)?;
            compiler.push(match order.direction {
                Direction::Ascending => " asc",
                Direction::Descending => " desc",
                Direction::Unordered => "",
            });
            Ok(())
        })
    }

    fn limit(&mut self, limit: Option<u64>, offset: Option<u64>) {
        match (limit, self.driver) {
            (Some(limit), _) => write!(self.sql, " limit {limit}").expect("writing to a String cannot fail"),
            // MySQL and SQLite only accept an offset after a limit, so an offset alone gets the largest one...
            (None, Driver::MySql) if offset.is_some() => self.push(" limit 18446744073709551615"),
            (None, Driver::Sqlite) if offset.is_some() => self.push(" limit -1"),
            (None, _) => {}
        }
        if let Some(offset) = offset {
            write!(self.sql, " offset {offset}").expect("writing to a String cannot fail");
        }
    }

    fn lock(&mut self, select: &Select) {
        match (select.lock, self.driver) {
            (None, _) | (Some(_), Driver::Sqlite) => {}
            (Some(Lock::Update), _) => self.push(" for update"),
            (Some(Lock::Share), Driver::Postgres) => self.push(" for share"),
            (Some(Lock::Share), Driver::MySql) => self.push(" lock in share mode"),
        }
    }

    pub(super) fn exists(&mut self, select: &Select) -> Result<()> {
        self.push("select exists(");
        self.select(select)?;
        self.push(") as ");
        self.quote("exists");
        Ok(())
    }

    /// Aggregate the matching rows. Grouped, limited, distinct and union queries aggregate over their
    /// result rows, as a derived table.
    pub(super) fn aggregate(&mut self, select: &Select, aggregate: Aggregate, column: Option<&Expr>) -> Result<()> {
        let over_results = !select.unions.is_empty()
            || !select.groups.is_empty()
            || !select.havings.is_empty()
            || select.limit.is_some()
            || select.offset.is_some()
            || select.distinct;

        self.push("select ");
        self.push(aggregate.function());
        self.push("(");
        if !over_results {
            match column {
                Some(column) => self.expr(column)?,
                None => self.push("*"),
            }
            self.push(") as ");
            self.quote("aggregate");
            return self.from(select);
        }

        match column.map(|column| &column.0) {
            None => self.push("*"),
            Some(Node::Column(name)) => {
                let name = split_alias(name).map_or(name.as_str(), |(_, alias)| alias);
                self.quote(name.rsplit('.').next().unwrap_or(name));
            }
            Some(_) => return Err(self.unsupported("aggregating an expression over grouped or limited rows")),
        }
        self.push(") as ");
        self.quote("aggregate");
        self.push(" from (");
        self.select(select)?;
        self.push(") as ");
        self.quote("temp_table");
        Ok(())
    }

    pub(super) fn insert(&mut self, select: &Select, rows: &Rows, insert: &Insert) -> Result<()> {
        self.push(match (insert, self.driver) {
            (Insert::Ignore, Driver::MySql) => "insert ignore into ",
            (Insert::Ignore, Driver::Sqlite) => "insert or ignore into ",
            _ => "insert into ",
        });
        self.wrap(&select.table);

        if rows.columns.is_empty() {
            if self.driver == Driver::MySql {
                self.push(" () values ");
                self.push(&vec!["()"; rows.values.len()].join(", "));
            } else if rows.values.len() == 1 {
                self.push(" default values");
            } else {
                return Err(self.unsupported("inserting several rows without columns"));
            }
        } else {
            self.push(" (");
            self.list(&rows.columns, |compiler, column| {
                compiler.wrap(column);
                Ok(())
            })?;
            self.push(") values ");
            self.list(&rows.values, |compiler, row| {
                compiler.push("(");
                compiler.values(row);
                compiler.push(")");
                Ok(())
            })?;
        }

        match insert {
            Insert::Plain => {}
            Insert::Ignore => {
                if self.driver == Driver::Postgres {
                    self.push(" on conflict do nothing");
                }
            }
            Insert::Upsert { unique_by, update } => self.upsert(unique_by, update)?,
            Insert::ReturningId(key) => {
                // MySQL reports the generated ID in its completion metadata instead...
                if self.driver != Driver::MySql {
                    self.push(" returning ");
                    self.quote(key);
                }
            }
        }

        Ok(())
    }

    fn upsert(&mut self, unique_by: &[String], update: &[String]) -> Result<()> {
        if self.driver == Driver::MySql {
            self.push(" on duplicate key update ");
            return self.list(update, |compiler, column| {
                compiler.wrap(column);
                compiler.push(" = values(");
                compiler.wrap(column);
                compiler.push(")");
                Ok(())
            });
        }

        self.push(" on conflict (");
        self.list(unique_by, |compiler, column| {
            compiler.wrap(column);
            Ok(())
        })?;
        self.push(") do update set ");
        self.list(update, |compiler, column| {
            compiler.wrap(column);
            compiler.push(" = ");
            compiler.quote("excluded");
            compiler.push(".");
            compiler.wrap(column);
            Ok(())
        })
    }

    pub(super) fn insert_using(&mut self, select: &Select, columns: &[String], source: &Select) -> Result<()> {
        self.push("insert into ");
        self.wrap(&select.table);
        if !columns.is_empty() {
            self.push(" (");
            self.list(columns, |compiler, column| {
                compiler.wrap(column);
                Ok(())
            })?;
            self.push(")");
        }
        self.push(" ");
        self.select(source)
    }

    pub(super) fn update(&mut self, select: &Select, assignments: &[(String, Expr)]) -> Result<()> {
        if self.driver == Driver::MySql
            && !select.joins.is_empty()
            && (select.limit.is_some() || !select.orders.is_empty())
        {
            return Err(self.unsupported("sorted or limited updates with joins"));
        }

        self.push("update ");
        self.wrap(&select.table);
        if self.driver == Driver::MySql {
            self.joins(select)?;
        }
        self.push(" set ");
        self.list(assignments, |compiler, (column, value)| {
            // PostgreSQL and SQLite can't qualify the columns they set...
            if compiler.driver == Driver::MySql {
                compiler.wrap(column);
            } else {
                compiler.quote(column.rsplit('.').next().unwrap_or(column));
            }
            compiler.push(" = ");
            compiler.expr(value)
        })?;

        self.restrict_write(select)
    }

    pub(super) fn delete(&mut self, select: &Select) -> Result<()> {
        if self.driver == Driver::MySql && !select.joins.is_empty() {
            if select.limit.is_some() || !select.orders.is_empty() {
                return Err(self.unsupported("sorted or limited deletes with joins"));
            }
            self.push("delete ");
            self.wrap(table_alias(&select.table));
            self.push(" from ");
            self.wrap(&select.table);
            self.joins(select)?;
            return self.filters(select);
        }

        self.push("delete from ");
        self.wrap(&select.table);
        self.restrict_write(select)
    }

    /// The rows an update or delete changes. PostgreSQL and SQLite can't join, sort or limit writes,
    /// so they select the physical row IDs to change instead.
    fn restrict_write(&mut self, select: &Select) -> Result<()> {
        let row_id = match self.driver {
            Driver::MySql => {
                self.filters(select)?;
                return self.orders_and_limit(select);
            }
            _ if select.joins.is_empty() && select.limit.is_none() => return self.filters(select),
            Driver::Postgres => "ctid",
            Driver::Sqlite => "rowid",
        };

        let mut rows = select.clone();
        rows.columns = vec![col(format!("{}.{row_id}", table_alias(&select.table)))];
        self.push(" where ");
        self.quote(row_id);
        self.push(" in (");
        self.select(&rows)?;
        self.push(")");
        Ok(())
    }

    fn expr(&mut self, expr: &Expr) -> Result<()> {
        match &expr.0 {
            Node::Column(name) => self.wrap(name),
            Node::Value(value) => self.bind(value.clone()),
            Node::Values(values) => self.values(values),
            Node::Raw(fragments) => self.raw(fragments)?,
            Node::Random => self.push(if self.driver == Driver::MySql {
                "RAND()"
            } else {
                "RANDOM()"
            }),
            Node::Compare(left, comparison, right) => self.compare(left, *comparison, right)?,
            Node::And(conditions) => self.conjunction(conditions, " and ")?,
            Node::Or(conditions) => self.conjunction(conditions, " or ")?,
            Node::Not(condition) => {
                if let Node::Exists(query) = &condition.0 {
                    self.push("not exists (");
                    self.select(query)?;
                    self.push(")");
                } else {
                    self.push("not ");
                    self.grouped(condition)?;
                }
            }
            Node::In { expr, list, negated } => self.is_in(expr, list, *negated)?,
            Node::Null { expr, negated } => {
                self.operand(expr)?;
                self.push(if *negated { " is not null" } else { " is null" });
            }
            Node::Between { expr, low, high } => {
                self.operand(expr)?;
                self.push(" between ");
                self.operand(low)?;
                self.push(" and ");
                self.operand(high)?;
            }
            Node::Like {
                expr,
                pattern,
                matching,
            } => self.like(expr, pattern, *matching)?,
            Node::Exists(query) => {
                self.push("exists (");
                self.select(query)?;
                self.push(")");
            }
            Node::Subquery(query) => {
                self.push("(");
                self.select(query)?;
                self.push(")");
            }
            Node::Date(part, expr) => self.date(*part, expr)?,
            Node::Json { expr, path } => self.json(expr, path, true)?,
            Node::JsonContains { target, value } => self.json_contains(target, value)?,
            Node::FullText { expr, query } => self.full_text(expr, query)?,
            Node::Add(left, right) => {
                self.operand(left)?;
                self.push(" + ");
                self.operand(right)?;
            }
            Node::Subtract(left, right) => {
                self.operand(left)?;
                self.push(" - ");
                self.operand(right)?;
            }
            Node::Alias(expr, alias) => {
                self.expr(expr)?;
                self.push(" as ");
                self.quote(alias);
            }
        }

        Ok(())
    }

    fn raw(&mut self, fragments: &[Fragment]) -> Result<()> {
        for fragment in fragments {
            match fragment {
                Fragment::Sql(sql) => self.push(sql),
                Fragment::Value(value) => self.bind(value.clone()),
                Fragment::List(values) if values.is_empty() => {
                    return Err(Error::msg(500, "SQL expansion requires at least one value or row"));
                }
                Fragment::List(values) => self.values(values),
            }
        }

        Ok(())
    }

    /// Compile an operand of an operator, parenthesizing it when it's a compound expression.
    fn operand(&mut self, expr: &Expr) -> Result<()> {
        match &expr.0 {
            Node::And(_)
            | Node::Or(_)
            | Node::Not(_)
            | Node::Compare(..)
            | Node::In { .. }
            | Node::Null { .. }
            | Node::Between { .. }
            | Node::Like { .. }
            | Node::JsonContains { .. }
            | Node::FullText { .. }
            | Node::Add(..)
            | Node::Subtract(..)
            | Node::Raw(_) => self.grouped(expr),
            _ => self.expr(expr),
        }
    }

    fn grouped(&mut self, expr: &Expr) -> Result<()> {
        self.push("(");
        self.expr(expr)?;
        self.push(")");
        Ok(())
    }

    fn conjunction(&mut self, conditions: &[Expr], separator: &str) -> Result<()> {
        for (index, condition) in conditions.iter().enumerate() {
            if index > 0 {
                self.push(separator);
            }
            match &condition.0 {
                // A raw fragment's own `or` must not escape its condition...
                Node::Raw(_) if conditions.len() > 1 => self.grouped(condition)?,
                Node::Or(_) if separator == " and " => self.grouped(condition)?,
                Node::And(_) if separator == " or " => self.grouped(condition)?,
                _ => self.expr(condition)?,
            }
        }

        Ok(())
    }

    fn compare(&mut self, left: &Expr, comparison: Comparison, right: &Expr) -> Result<()> {
        self.operand(left)?;
        if let Node::Value(value) = &right.0
            && value.is_null()
            && matches!(comparison, Comparison::Equal | Comparison::NotEqual)
        {
            self.push(if comparison == Comparison::Equal {
                " is null"
            } else {
                " is not null"
            });
            return Ok(());
        }

        self.push(match comparison {
            Comparison::Equal => " = ",
            Comparison::NotEqual => " != ",
            Comparison::Less => " < ",
            Comparison::LessOrEqual => " <= ",
            Comparison::Greater => " > ",
            Comparison::GreaterOrEqual => " >= ",
        });
        self.operand(right)
    }

    fn is_in(&mut self, expr: &Expr, list: &Expr, negated: bool) -> Result<()> {
        // An empty list can't compile to valid SQL, so it matches nothing, or everything when negated...
        if let Node::Values(values) = &list.0
            && values.is_empty()
        {
            self.push(if negated { "1 = 1" } else { "0 = 1" });
            return Ok(());
        }

        self.operand(expr)?;
        self.push(if negated { " not in (" } else { " in (" });
        match &list.0 {
            Node::Subquery(query) => self.select(query)?,
            _ => self.expr(list)?,
        }
        self.push(")");
        Ok(())
    }

    fn like(&mut self, expr: &Expr, pattern: &str, matching: Matching) -> Result<()> {
        match self.driver {
            Driver::Postgres => {
                self.cast(expr, "text")?;
                self.push(if matching == Matching::CaseSensitive {
                    " like "
                } else {
                    " ilike "
                });
                self.bind(pattern.to_owned().into());
            }
            Driver::MySql => {
                self.operand(expr)?;
                self.push(if matching == Matching::CaseSensitive {
                    " like binary "
                } else {
                    " like "
                });
                self.bind(pattern.to_owned().into());
            }
            Driver::Sqlite if matching == Matching::CaseSensitive => {
                self.operand(expr)?;
                self.push(" glob ");
                self.bind(glob(pattern).into());
            }
            Driver::Sqlite => {
                self.operand(expr)?;
                self.push(" like ");
                self.bind(pattern.to_owned().into());
                // SQLite has no default escape character...
                if matching == Matching::Escaped {
                    self.push(" escape '\\'");
                }
            }
        }

        Ok(())
    }

    /// A PostgreSQL cast, parenthesizing anything but a column.
    fn cast(&mut self, expr: &Expr, kind: &str) -> Result<()> {
        if matches!(expr.0, Node::Column(_)) {
            self.expr(expr)?;
        } else {
            self.grouped(expr)?;
        }
        self.push("::");
        self.push(kind);
        Ok(())
    }

    fn call(&mut self, function: &str, expr: &Expr) -> Result<()> {
        self.push(function);
        self.push("(");
        self.expr(expr)?;
        self.push(")");
        Ok(())
    }

    fn date(&mut self, part: DatePart, expr: &Expr) -> Result<()> {
        match (self.driver, part) {
            (Driver::Postgres, DatePart::Date) => self.cast(expr, "date"),
            (Driver::Postgres, DatePart::Time) => self.cast(expr, "time"),
            (Driver::Postgres, _) => {
                self.push("extract(");
                self.push(match part {
                    DatePart::Year => "year",
                    DatePart::Month => "month",
                    _ => "day",
                });
                self.push(" from ");
                self.expr(expr)?;
                self.push(")");
                Ok(())
            }
            (Driver::MySql, _) => self.call(
                match part {
                    DatePart::Date => "date",
                    DatePart::Time => "time",
                    DatePart::Year => "year",
                    DatePart::Month => "month",
                    DatePart::Day => "day",
                },
                expr,
            ),
            (Driver::Sqlite, DatePart::Date) => self.call("date", expr),
            (Driver::Sqlite, DatePart::Time) => self.call("time", expr),
            // Cast to integers, since SQLite never considers text equal to a number...
            (Driver::Sqlite, _) => {
                self.push("cast(strftime('");
                self.push(match part {
                    DatePart::Year => "%Y",
                    DatePart::Month => "%m",
                    _ => "%d",
                });
                self.push("', ");
                self.expr(expr)?;
                self.push(") as integer)");
                Ok(())
            }
        }
    }

    /// Reject path segments that would need escaping inside a SQL string literal.
    fn check_json_path(&self, path: &[String]) -> Result<()> {
        match path
            .iter()
            .find(|segment| segment.is_empty() || segment.contains(['\'', '"', '\\']))
        {
            Some(segment) => Err(Error::msg(
                500,
                format!("The JSON path segment `{segment}` must be non-empty, without quotes or backslashes"),
            )),
            None => Ok(()),
        }
    }

    fn json(&mut self, expr: &Expr, path: &[String], as_text: bool) -> Result<()> {
        self.check_json_path(path)?;

        if self.driver == Driver::Postgres {
            self.operand(expr)?;
            for (index, segment) in path.iter().enumerate() {
                self.push(if as_text && index == path.len() - 1 {
                    "->>"
                } else {
                    "->"
                });
                if segment.parse::<u64>().is_ok() {
                    self.push(segment);
                } else {
                    write!(self.sql, "'{segment}'").expect("writing to a String cannot fail");
                }
            }
            return Ok(());
        }

        let unquote = as_text && self.driver == Driver::MySql;
        self.push(if unquote {
            "json_unquote(json_extract("
        } else {
            "json_extract("
        });
        self.expr(expr)?;
        self.push(", ");
        self.json_path(path);
        self.push(if unquote { "))" } else { ")" });
        Ok(())
    }

    /// A MySQL and SQLite path literal, such as `'$."address"."lines"[0]'`.
    fn json_path(&mut self, path: &[String]) {
        self.push("'$");
        for segment in path {
            if segment.parse::<u64>().is_ok() {
                write!(self.sql, "[{segment}]")
            } else {
                write!(self.sql, ".\"{segment}\"")
            }
            .expect("writing to a String cannot fail");
        }
        self.push("'");
    }

    fn json_contains(&mut self, target: &Expr, value: &serde_json::Value) -> Result<()> {
        let (document, path) = match &target.0 {
            Node::Json { expr, path } => (expr.as_ref(), path.as_slice()),
            _ => (target, [].as_slice()),
        };

        match self.driver {
            Driver::Postgres => {
                self.push("(");
                self.json(document, path, false)?;
                self.push(")::jsonb @> cast(");
                self.bind(value.to_string().into());
                self.push(" as jsonb)");
            }
            Driver::MySql => {
                self.push("json_contains(");
                self.expr(document)?;
                self.push(", ");
                self.bind(value.to_string().into());
                if !path.is_empty() {
                    self.check_json_path(path)?;
                    self.push(", ");
                    self.json_path(path);
                }
                self.push(")");
            }
            Driver::Sqlite => {
                let scalar = match value {
                    serde_json::Value::Null => Value::Text(None),
                    serde_json::Value::Bool(value) => i64::from(*value).into(),
                    serde_json::Value::Number(number) => match number.as_i64() {
                        Some(integer) => integer.into(),
                        None => number.as_f64().unwrap_or(f64::NAN).into(),
                    },
                    serde_json::Value::String(text) => text.clone().into(),
                    _ => return Err(self.unsupported("JSON containment of arrays or objects")),
                };
                self.check_json_path(path)?;
                self.push("exists (select 1 from json_each(");
                self.expr(document)?;
                if !path.is_empty() {
                    self.push(", ");
                    self.json_path(path);
                }
                self.push(") where ");
                self.wrap("json_each.value");
                self.push(" is ");
                self.bind(scalar);
                self.push(")");
            }
        }

        Ok(())
    }

    fn full_text(&mut self, expr: &Expr, query: &str) -> Result<()> {
        match self.driver {
            Driver::Postgres => {
                self.push("(to_tsvector('english', ");
                self.expr(expr)?;
                self.push(")) @@ plainto_tsquery('english', ");
                self.bind(query.to_owned().into());
                self.push(")");
            }
            Driver::MySql => {
                self.push("match (");
                self.expr(expr)?;
                self.push(") against (");
                self.bind(query.to_owned().into());
                self.push(" in natural language mode)");
            }
            Driver::Sqlite => return Err(self.unsupported("full-text search")),
        }

        Ok(())
    }
}

/// Split `name as alias`, ignoring the keyword's case.
fn split_alias(name: &str) -> Option<(&str, &str)> {
    let index = name.to_ascii_lowercase().find(" as ")?;
    Some((name[..index].trim(), name[index + 4..].trim()))
}

/// The name a table is referred to by: its alias, if it has one.
fn table_alias(table: &str) -> &str {
    split_alias(table).map_or(table, |(_, alias)| alias)
}

/// Translate a `like` pattern into a `glob` pattern, matching glob's own wildcards literally.
fn glob(pattern: &str) -> String {
    let mut glob = String::with_capacity(pattern.len());
    for c in pattern.chars() {
        match c {
            '*' => glob.push_str("[*]"),
            '?' => glob.push_str("[?]"),
            '[' => glob.push_str("[[]"),
            '%' => glob.push('*'),
            '_' => glob.push('?'),
            c => glob.push(c),
        }
    }

    glob
}

#[cfg(test)]
mod tests;
