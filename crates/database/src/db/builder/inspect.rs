//! A read-only view of conditions, orders, and model queries, for the framework crates that
//! translate them into something other than SQL, such as a search engine's filters.
//!
//! `laravel` doesn't export these traits, so applications build conditions and can't take them
//! apart.

use super::expr::{ColumnName, Comparison, ConditionKind, ExprKind, List};
use super::{Builder, Condition, Direction, Expr, Order};
use crate::Result;
use crate::db::{Driver, Value};

/// What a [`Condition`] tests, one level deep.
#[derive(Debug, Clone, Copy)]
pub enum ConditionView<'a> {
    /// Every condition holds. An empty list always holds.
    All(&'a [Condition]),
    /// At least one condition holds. An empty list never holds.
    Any(&'a [Condition]),
    /// The condition doesn't hold.
    Not(&'a Condition),
    /// `left operator right`.
    Compare(ExprView<'a>, Operator, ExprView<'a>),
    /// The expression is one of the list's values.
    In(ExprView<'a>, ListView<'a>),
    /// The expression is NULL.
    Null(ExprView<'a>),
    /// The expression lies between the two bounds, inclusive.
    Between(ExprView<'a>, ExprView<'a>, ExprView<'a>),
    /// A condition that only SQL can run, named as an application writes it, such as `db::raw!`.
    Sql(&'static str),
}

/// What an [`Expr`] is, when it's a column or a value.
#[derive(Debug, Clone, Copy)]
pub enum ExprView<'a> {
    /// A named column, such as `"posts"."title"`.
    Column(ColumnView<'a>),
    /// A value the query binds, such as `42` or `"draft"`.
    Value(&'a Value<'static>),
    /// An expression that only SQL can compute, named as an application writes it, such as
    /// arithmetic or a subquery.
    Sql(&'static str),
}

/// A named column with the qualifiers before it, such as the table in `"posts"."title"`.
#[derive(Debug, Clone, Copy)]
pub struct ColumnView<'a> {
    /// The schema and table before the name, if any.
    pub qualifiers: &'a [String],
    /// The column's name.
    pub name: &'a str,
}

/// The list of an `is_in` condition.
#[derive(Debug, Clone, Copy)]
pub enum ListView<'a> {
    /// A list of expressions, usually values.
    Items(&'a [Expr]),
    /// The rows of a subquery.
    Subquery,
}

/// The operator of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    /// `=`
    Eq,
    /// `<>`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Reads a [`Condition`] without building SQL from it.
pub trait ConditionInternals {
    /// What the condition tests, one level deep. A condition that a typed model column built
    /// reads as the comparison it wraps.
    fn view(&self) -> ConditionView<'_>;
}

/// Reads and extends an [`Expr`] without building SQL from it.
pub trait ExprInternals: Sized {
    /// What the expression is, when it's a column or a value.
    fn view(&self) -> ExprView<'_>;

    /// A `like` match of `prefix`, `text`, and `suffix`, where `%` and `_` in `text` match only
    /// themselves, as a text column's `contains` and `starts_with` build.
    fn like_text(self, prefix: &str, text: &str, suffix: &str) -> Condition;
}

/// Reads an [`Order`] without building SQL from it.
pub trait OrderInternals {
    /// The expression the order sorts by, and its direction.
    fn view(&self) -> (ExprView<'_>, Direction);
}

/// Reads a query's clauses without building SQL from it.
pub trait BuilderInternals {
    /// The conditions of the query's `where` clause, which it ANDs together.
    fn filters(&self) -> &[Condition];

    /// The driver of the connection the query would run on now.
    ///
    /// # Errors
    ///
    /// Fails when the connection isn't configured.
    fn driver(&self) -> Result<Driver>;
}

impl ConditionInternals for Condition {
    fn view(&self) -> ConditionView<'_> {
        match &self.0 {
            ConditionKind::All(conditions) => ConditionView::All(conditions),
            ConditionKind::Any(conditions) => ConditionView::Any(conditions),
            ConditionKind::Not(condition) => ConditionView::Not(condition),
            ConditionKind::Typed(condition, _) => condition.view(),
            ConditionKind::Compare(left, comparison, right) => {
                ConditionView::Compare(left.view(), operator(*comparison), right.view())
            }
            ConditionKind::In(expr, List::Items(items)) => ConditionView::In(expr.view(), ListView::Items(items)),
            ConditionKind::In(expr, List::Subquery(_)) => ConditionView::In(expr.view(), ListView::Subquery),
            ConditionKind::Null(expr) => ConditionView::Null(expr.view()),
            ConditionKind::Between(expr, low, high) => ConditionView::Between(expr.view(), low.view(), high.view()),
            ConditionKind::Like(..) => ConditionView::Sql("`like`, `starts_with`, `ends_with`, or `contains`"),
            ConditionKind::Distinct(..) => ConditionView::Sql("`is_distinct_from`"),
            ConditionKind::Exists(_) => ConditionView::Sql("a relation's `has`, or `db::exists`"),
            ConditionKind::JsonContains(..) | ConditionKind::JsonHasKey(_) => {
                ConditionView::Sql("`json_contains` or `json_has_key`")
            }
            ConditionKind::Search(_) => ConditionView::Sql("`db::search`"),
            ConditionKind::Expr(Expr(ExprKind::Raw(_))) => ConditionView::Sql("`db::raw!`"),
            ConditionKind::Expr(_) => ConditionView::Sql("an expression used as a condition"),
        }
    }
}

impl ExprInternals for Expr {
    fn view(&self) -> ExprView<'_> {
        match &self.0 {
            ExprKind::Column(column) => match &column.name {
                ColumnName::Named(name) => ExprView::Column(ColumnView {
                    qualifiers: &column.qualifiers,
                    name,
                }),
                ColumnName::Star => ExprView::Sql("`*`"),
            },
            ExprKind::Value(value) => ExprView::Value(value),
            ExprKind::Json(_) | ExprKind::JsonLength(_) => ExprView::Sql("a JSON path"),
            ExprKind::Excluded(_) => ExprView::Sql("`db::excluded`"),
            ExprKind::Binary(..) => ExprView::Sql("arithmetic"),
            ExprKind::Function(..) => ExprView::Sql("a date function, such as `date` or `year`"),
            ExprKind::Aggregate(..) => ExprView::Sql("an aggregate, such as `count` or `max`"),
            ExprKind::Subquery(_) => ExprView::Sql("a subquery"),
            ExprKind::Condition(_) => ExprView::Sql("a condition used as a value"),
            ExprKind::Relevance(_) => ExprView::Sql("a full-text search's relevance"),
            ExprKind::Null => ExprView::Sql("an untyped NULL"),
            ExprKind::Vector(_) | ExprKind::CosineDistance(..) => ExprView::Sql("a vector"),
            ExprKind::Random => ExprView::Sql("`db::random`"),
            ExprKind::Sequence(_) => ExprView::Sql("`in_order_of`"),
            ExprKind::RowNumber(..) => ExprView::Sql("a window function"),
            ExprKind::Raw(_) => ExprView::Sql("`db::raw!`"),
        }
    }

    fn like_text(self, prefix: &str, text: &str, suffix: &str) -> Condition {
        Self::like_text(self, prefix, text, suffix)
    }
}

impl OrderInternals for Order {
    fn view(&self) -> (ExprView<'_>, Direction) {
        (self.expr.view(), self.direction)
    }
}

impl<M> BuilderInternals for Builder<M> {
    fn filters(&self) -> &[Condition] {
        &self.select.filter
    }

    fn driver(&self) -> Result<Driver> {
        Ok(self.on.connection()?.driver())
    }
}

const fn operator(comparison: Comparison) -> Operator {
    match comparison {
        Comparison::Eq => Operator::Eq,
        Comparison::Ne => Operator::Ne,
        Comparison::Lt => Operator::Lt,
        Comparison::Le => Operator::Le,
        Comparison::Gt => Operator::Gt,
        Comparison::Ge => Operator::Ge,
    }
}
