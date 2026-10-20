use std::ops::Not;

use super::{Builder, Select};
use crate::db::Value;

/// A SQL expression: a column, a bound value, a condition, or a raw fragment.
///
/// Build conditions from [`col`](crate::db::col) and combine them with [`Expr::and`],
/// [`Expr::or`] and `!`. Identifiers are always quoted and values are always bound, so
/// neither can inject SQL. Only [`raw!`](crate::db::raw) fragments contain SQL you write.
///
/// ```
/// use laravel::db::{self, col};
///
/// let active = col("status").eq("active").or(col("votes").gt(100));
/// let recent = col("created_at").year().ge(2026);
/// let condition = active.and(!recent);
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct Expr(pub(super) Node);

#[derive(Clone, Debug)]
pub(super) enum Node {
    Column(String),
    Value(Value<'static>),
    Raw(Vec<Fragment>),
    Random,
    Compare(Box<Expr>, Comparison, Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    In {
        expr: Box<Expr>,
        list: Box<Expr>,
        negated: bool,
    },
    Values(Vec<Value<'static>>),
    Null {
        expr: Box<Expr>,
        negated: bool,
    },
    Between {
        expr: Box<Expr>,
        low: Box<Expr>,
        high: Box<Expr>,
    },
    Like {
        expr: Box<Expr>,
        pattern: String,
        matching: Matching,
    },
    Exists(Box<Select>),
    Subquery(Box<Select>),
    Date(DatePart, Box<Expr>),
    Json {
        expr: Box<Expr>,
        path: Vec<String>,
    },
    JsonContains {
        target: Box<Expr>,
        value: serde_json::Value,
    },
    FullText {
        expr: Box<Expr>,
        query: String,
    },
    Add(Box<Expr>, Box<Expr>),
    Subtract(Box<Expr>, Box<Expr>),
    Alias(Box<Expr>, String),
}

#[derive(Clone, Debug)]
pub(super) enum Fragment {
    Sql(String),
    Value(Value<'static>),
    List(Vec<Value<'static>>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Matching {
    /// A pattern with `%` and `_` wildcards, ignoring case.
    Pattern,
    /// A pattern with `%` and `_` wildcards, respecting case.
    CaseSensitive,
    /// A pattern whose literal text was escaped by `starts_with`, `ends_with` or `contains`.
    Escaped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DatePart {
    Date,
    Time,
    Year,
    Month,
    Day,
}

/// A column by name. `"users.votes"` qualifies it with its table, and `"votes as v"` aliases
/// it in a select list. Each part is quoted for the connection's dialect.
///
/// ```
/// use laravel::db::col;
///
/// let condition = col("users.votes").gt(100);
/// ```
pub fn col(name: impl Into<String>) -> Expr {
    Expr(Node::Column(name.into()))
}

/// Whether a subquery returns any rows: `exists (select ...)`. Negate it with `!`.
///
/// ```
/// use laravel::db::{self, col};
///
/// let has_orders = db::exists(
///     db::table("orders").filter(col("orders.user_id").eq(col("users.id"))),
/// );
/// let users = db::table("users").filter(has_orders);
/// ```
pub fn exists(query: Builder<'_>) -> Expr {
    Expr(Node::Exists(Box::new(query.select)))
}

/// The right-hand side of a comparison: a bound value, or another expression such as a column.
///
/// Anything that converts into a [`Value`] binds as a parameter, and an [`Expr`] compiles in place,
/// so `col("updated_at").gt(col("created_at"))` compares two columns.
pub trait Operand {
    #[doc(hidden)]
    fn into_expr(self) -> Expr;
}

impl<'a, T: Into<Value<'a>>> Operand for T {
    fn into_expr(self) -> Expr {
        Expr(Node::Value(self.into().into_static()))
    }
}

impl Operand for Expr {
    fn into_expr(self) -> Expr {
        self
    }
}

/// The list for [`Expr::is_in`] and [`Expr::not_in`]: values to bind, or a subquery.
pub trait InList {
    #[doc(hidden)]
    fn into_list(self) -> Expr;
}

impl<'a, I> InList for I
where
    I: IntoIterator,
    I::Item: Into<Value<'a>>,
{
    fn into_list(self) -> Expr {
        Expr(Node::Values(
            self.into_iter().map(|value| value.into().into_static()).collect(),
        ))
    }
}

impl InList for Builder<'_> {
    fn into_list(self) -> Expr {
        Expr(Node::Subquery(Box::new(self.select)))
    }
}

impl From<&str> for Expr {
    fn from(name: &str) -> Self {
        col(name)
    }
}

impl From<String> for Expr {
    fn from(name: String) -> Self {
        col(name)
    }
}

impl From<&String> for Expr {
    fn from(name: &String) -> Self {
        col(name.as_str())
    }
}

impl Expr {
    fn compare(self, comparison: Comparison, other: impl Operand) -> Self {
        Self(Node::Compare(Box::new(self), comparison, Box::new(other.into_expr())))
    }

    /// `self = other`. Comparing with a SQL NULL value compiles to `is null`.
    pub fn eq(self, other: impl Operand) -> Self {
        self.compare(Comparison::Equal, other)
    }

    /// `self != other`. Comparing with a SQL NULL value compiles to `is not null`.
    pub fn ne(self, other: impl Operand) -> Self {
        self.compare(Comparison::NotEqual, other)
    }

    /// `self < other`.
    pub fn lt(self, other: impl Operand) -> Self {
        self.compare(Comparison::Less, other)
    }

    /// `self <= other`.
    pub fn le(self, other: impl Operand) -> Self {
        self.compare(Comparison::LessOrEqual, other)
    }

    /// `self > other`.
    pub fn gt(self, other: impl Operand) -> Self {
        self.compare(Comparison::Greater, other)
    }

    /// `self >= other`.
    pub fn ge(self, other: impl Operand) -> Self {
        self.compare(Comparison::GreaterOrEqual, other)
    }

    /// Both conditions. Chained `and` calls compile to one flat group.
    pub fn and(self, other: Self) -> Self {
        match self.0 {
            Node::And(mut conditions) => {
                conditions.push(other);
                Self(Node::And(conditions))
            }
            node => Self(Node::And(vec![Self(node), other])),
        }
    }

    /// Either condition. The group is parenthesized wherever it's combined with other conditions.
    pub fn or(self, other: Self) -> Self {
        match self.0 {
            Node::Or(mut conditions) => {
                conditions.push(other);
                Self(Node::Or(conditions))
            }
            node => Self(Node::Or(vec![Self(node), other])),
        }
    }

    /// Whether this is one of the values, or one of a subquery's results.
    /// An empty list matches nothing, compiling to `0 = 1`.
    ///
    /// ```
    /// use laravel::db::{self, col};
    ///
    /// let some = col("id").is_in([1, 2, 3]);
    /// let authors = col("id").is_in(db::table("posts").select(["user_id"]));
    /// ```
    pub fn is_in(self, list: impl InList) -> Self {
        Self(Node::In {
            expr: Box::new(self),
            list: Box::new(list.into_list()),
            negated: false,
        })
    }

    /// Whether this is none of the values or subquery results. An empty list matches everything, as `1 = 1`.
    pub fn not_in(self, list: impl InList) -> Self {
        Self(Node::In {
            expr: Box::new(self),
            list: Box::new(list.into_list()),
            negated: true,
        })
    }

    /// `self is null`.
    pub fn is_null(self) -> Self {
        Self(Node::Null {
            expr: Box::new(self),
            negated: false,
        })
    }

    /// `self is not null`.
    pub fn is_not_null(self) -> Self {
        Self(Node::Null {
            expr: Box::new(self),
            negated: true,
        })
    }

    /// `self between low and high`, inclusive at both ends.
    pub fn between(self, low: impl Operand, high: impl Operand) -> Self {
        Self(Node::Between {
            expr: Box::new(self),
            low: Box::new(low.into_expr()),
            high: Box::new(high.into_expr()),
        })
    }

    fn like_pattern(self, pattern: String, matching: Matching) -> Self {
        Self(Node::Like {
            expr: Box::new(self),
            pattern,
            matching,
        })
    }

    /// Match a pattern with `%` and `_` wildcards, ignoring case on every dialect.
    /// PostgreSQL uses `ilike`; MySQL follows the column's collation, which ignores case by default.
    pub fn like(self, pattern: impl Into<String>) -> Self {
        self.like_pattern(pattern.into(), Matching::Pattern)
    }

    /// Match a pattern with `%` and `_` wildcards, respecting case.
    /// SQLite uses `glob`, translating the wildcards.
    pub fn like_case_sensitive(self, pattern: impl Into<String>) -> Self {
        self.like_pattern(pattern.into(), Matching::CaseSensitive)
    }

    /// Text starting with `prefix`, ignoring case. `%` and `_` in `prefix` match themselves.
    pub fn starts_with(self, prefix: impl AsRef<str>) -> Self {
        self.like_pattern(format!("{}%", escape_like(prefix.as_ref())), Matching::Escaped)
    }

    /// Text ending with `suffix`, ignoring case. `%` and `_` in `suffix` match themselves.
    pub fn ends_with(self, suffix: impl AsRef<str>) -> Self {
        self.like_pattern(format!("%{}", escape_like(suffix.as_ref())), Matching::Escaped)
    }

    /// Text containing `text`, ignoring case. `%` and `_` in `text` match themselves.
    pub fn contains(self, text: impl AsRef<str>) -> Self {
        self.like_pattern(format!("%{}%", escape_like(text.as_ref())), Matching::Escaped)
    }

    /// The calendar date of a date-time or timestamp.
    pub fn date(self) -> Self {
        Self(Node::Date(DatePart::Date, Box::new(self)))
    }

    /// The time of day of a date-time or timestamp.
    pub fn time(self) -> Self {
        Self(Node::Date(DatePart::Time, Box::new(self)))
    }

    /// The year of a date, as a number.
    pub fn year(self) -> Self {
        Self(Node::Date(DatePart::Year, Box::new(self)))
    }

    /// The month of a date, from 1 to 12.
    pub fn month(self) -> Self {
        Self(Node::Date(DatePart::Month, Box::new(self)))
    }

    /// The day of the month of a date, from 1 to 31.
    pub fn day(self) -> Self {
        Self(Node::Date(DatePart::Day, Box::new(self)))
    }

    /// A value inside a JSON column, as text. `"theme"` reads a key, `"address->city"` nests,
    /// and a numeric segment such as `"tags->0"` indexes an array. Keys can't contain quotes or backslashes.
    ///
    /// ```
    /// use laravel::db::col;
    ///
    /// let dark = col("options").json("theme").eq("dark");
    /// ```
    pub fn json(self, path: &str) -> Self {
        let segments = path.split("->").map(str::to_owned);
        match self.0 {
            Node::Json { expr, mut path } => {
                path.extend(segments);
                Self(Node::Json { expr, path })
            }
            node => Self(Node::Json {
                expr: Box::new(Self(node)),
                path: segments.collect(),
            }),
        }
    }

    /// Whether a JSON array contains a value, or a JSON object contains another.
    /// SQLite compares scalar values only.
    ///
    /// ```
    /// use laravel::db::col;
    ///
    /// let speaks_english = col("options").json("languages").json_contains("en");
    /// ```
    pub fn json_contains(self, value: impl serde::Serialize) -> Self {
        let value = serde_json::to_value(value).map_err(std::sync::Arc::new);
        match value {
            Ok(value) => Self(Node::JsonContains {
                target: Box::new(self),
                value,
            }),
            Err(error) => Self(Node::Value(Value::EncodingError(error))),
        }
    }

    /// Full-text search: natural-language matching on MySQL and `plainto_tsquery` on PostgreSQL,
    /// which uses the `english` configuration. SQLite returns an error when the query compiles.
    pub fn matches_full_text(self, query: impl Into<String>) -> Self {
        Self(Node::FullText {
            expr: Box::new(self),
            query: query.into(),
        })
    }

    /// Sort by this expression, smallest first.
    pub fn asc(self) -> Order {
        Order {
            expr: self,
            direction: Direction::Ascending,
        }
    }

    /// Sort by this expression, largest first.
    pub fn desc(self) -> Order {
        Order {
            expr: self,
            direction: Direction::Descending,
        }
    }

    pub(super) fn add(self, other: Self) -> Self {
        Self(Node::Add(Box::new(self), Box::new(other)))
    }

    pub(super) fn subtract(self, other: Self) -> Self {
        Self(Node::Subtract(Box::new(self), Box::new(other)))
    }

    pub(super) fn alias(self, alias: impl Into<String>) -> Self {
        Self(Node::Alias(Box::new(self), alias.into()))
    }

    pub(super) const fn column_name(&self) -> Option<&String> {
        match &self.0 {
            Node::Column(name) => Some(name),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn __raw() -> Self {
        Self(Node::Raw(Vec::new()))
    }

    #[doc(hidden)]
    pub fn __sql(&mut self, sql: &str) {
        self.fragments().push(Fragment::Sql(sql.to_owned()));
    }

    #[doc(hidden)]
    pub fn __value<'a>(&mut self, value: impl Into<Value<'a>>) {
        self.fragments().push(Fragment::Value(value.into().into_static()));
    }

    #[doc(hidden)]
    pub fn __list<'a, I>(&mut self, values: I)
    where
        I: IntoIterator,
        I::Item: Into<Value<'a>>,
    {
        let values = values.into_iter().map(|value| value.into().into_static()).collect();
        self.fragments().push(Fragment::List(values));
    }

    fn fragments(&mut self) -> &mut Vec<Fragment> {
        match &mut self.0 {
            Node::Raw(fragments) => fragments,
            _ => unreachable!("db::raw! only appends to the fragment it creates"),
        }
    }
}

impl Not for Expr {
    type Output = Self;

    /// Negate a condition. `!is_in`, `!is_null` and `!exists` compile to `not in`, `is not null`
    /// and `not exists`.
    fn not(self) -> Self {
        match self.0 {
            Node::In { expr, list, negated } => Self(Node::In {
                expr,
                list,
                negated: !negated,
            }),
            Node::Null { expr, negated } => Self(Node::Null {
                expr,
                negated: !negated,
            }),
            Node::Not(expr) => *expr,
            node => Self(Node::Not(Box::new(Self(node)))),
        }
    }
}

/// Escape `%`, `_` and the escape character itself, so a pattern matches them literally.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(c);
    }

    escaped
}

/// A sort order for [`Builder::order_by`]: an expression and its direction.
/// A column name sorts ascending, and [`Expr::desc`] reverses it.
#[derive(Clone, Debug)]
#[must_use]
pub struct Order {
    pub(super) expr: Expr,
    pub(super) direction: Direction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Direction {
    Ascending,
    Descending,
    Unordered,
}

impl Order {
    pub(super) const fn random() -> Self {
        Self {
            expr: Expr(Node::Random),
            direction: Direction::Unordered,
        }
    }
}

impl From<Expr> for Order {
    fn from(expr: Expr) -> Self {
        expr.asc()
    }
}

impl From<&str> for Order {
    fn from(name: &str) -> Self {
        col(name).asc()
    }
}

impl From<String> for Order {
    fn from(name: String) -> Self {
        col(name).asc()
    }
}
