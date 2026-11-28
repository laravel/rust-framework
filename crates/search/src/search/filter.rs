//! The filters and orders of a search, as every engine receives them, and the rules that turn a
//! model query's conditions and orders into them.

use std::marker::PhantomData;

use serde_json::Value as Json;

use super::Searchable;
use super::index::{Index, json};
use crate::Result;
use crate::db::{
    Condition, ConditionInternals as _, ConditionView, Direction, ExprInternals as _, ExprView, ListView, Order,
    OrderInternals as _,
};

/// A search's filter on the fields of its index, which an engine translates into its own syntax.
///
/// The field is a column name, such as `published`, or the model's key column. Each value is
/// JSON as the index stores it: times are Unix seconds, and UUIDs and ULIDs are text.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Filter {
    /// Every filter holds. Laravel never sends an empty list.
    All(Vec<Filter>),
    /// At least one filter holds. Laravel never sends an empty list.
    Any(Vec<Filter>),
    /// The filter doesn't hold.
    Not(Box<Filter>),
    /// `field operator value`.
    Compare(String, Operator, Json),
    /// The field's value is one of the values.
    In(String, Vec<Json>),
    /// The field has no value.
    Null(String),
    /// The field's value lies between the two bounds, inclusive.
    Between(String, Json, Json),
}

impl Filter {
    /// The same filter with each `Not` pushed down to the comparisons it covers, for an engine
    /// whose syntax has no `not`. `Null` and `In` can't be negated this way, so
    /// `!field.is_null()` stays `Not(Null(field))`, and `field.is_not_in(..)` `Not(In(..))`.
    ///
    /// A filter follows SQL, so a comparison with a field that has no value doesn't hold, even
    /// negated: `!rating.ge(4)` doesn't match a row without a rating. Once no `Not` is left but
    /// on `In` and `Null`, an engine keeps that rule by also requiring a value for each `Ne` and
    /// negated `In` of an optional field.
    #[must_use]
    pub fn without_not(self) -> Self {
        match self {
            Self::All(filters) => Self::All(filters.into_iter().map(Self::without_not).collect()),
            Self::Any(filters) => Self::Any(filters.into_iter().map(Self::without_not).collect()),
            Self::Not(filter) => filter.negated(),
            filter => filter,
        }
    }

    fn negated(self) -> Self {
        match self {
            Self::All(filters) => Self::Any(filters.into_iter().map(Self::negated).collect()),
            Self::Any(filters) => Self::All(filters.into_iter().map(Self::negated).collect()),
            Self::Not(filter) => filter.without_not(),
            Self::Compare(field, operator, value) => Self::Compare(field, operator.negated(), value),
            Self::Between(field, low, high) => Self::Any(vec![
                Self::Compare(field.clone(), Operator::Lt, low),
                Self::Compare(field, Operator::Gt, high),
            ]),
            filter @ (Self::In(..) | Self::Null(_)) => Self::Not(Box::new(filter)),
        }
    }
}

/// The operator of a [`Filter::Compare`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operator {
    /// `=`
    Eq,
    /// `!=`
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

impl Operator {
    const fn negated(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }
}

/// A search's order by a field marked `#[search(sort)]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    /// The field's column name.
    pub field: String,
    /// Whether the largest values come first.
    pub descending: bool,
}

/// The filters and orders that every engine can run: comparisons of marked fields with values,
/// and orders by fields marked `sort`.
pub(crate) struct Rules<'a, M> {
    index: &'a Index,
    model: PhantomData<M>,
}

impl<'a, M: Searchable> Rules<'a, M> {
    pub(crate) const fn new(index: &'a Index) -> Self {
        Self {
            index,
            model: PhantomData,
        }
    }

    /// Check `condition` and translate it.
    pub(crate) fn filter(&self, condition: &Condition) -> Result<Filter> {
        Ok(match condition.view() {
            ConditionView::All(conditions) => Filter::All(self.filters(conditions)?),
            ConditionView::Any(conditions) => Filter::Any(self.filters(conditions)?),
            ConditionView::Not(condition) => Filter::Not(Box::new(self.filter(condition)?)),
            ConditionView::Compare(left, operator, right) => match (left, right) {
                (ExprView::Column(_), ExprView::Value(value)) => {
                    self.compare(self.filtered(left)?, operator.into(), json(value))
                }
                (ExprView::Value(value), ExprView::Column(_)) => {
                    self.compare(self.filtered(right)?, Operator::from(operator).flipped(), json(value))
                }
                (left, right) => return Err(self.compare_values(&left, &right)),
            },
            ConditionView::In(column, ListView::Items(items)) => {
                let field = self.filtered(column)?;
                let values = items
                    .iter()
                    .map(|item| match item.view() {
                        ExprView::Value(value) => Ok(json(value)),
                        other => Err(sql(&describe(&other))),
                    })
                    .collect::<Result<_>>()?;
                Filter::In(field, values)
            }
            ConditionView::In(_, ListView::Subquery) => return Err(sql("`is_in` with a subquery")),
            ConditionView::Null(column) => Filter::Null(self.filtered(column)?),
            ConditionView::Between(column, low, high) => {
                let [ExprView::Value(low), ExprView::Value(high)] = [low, high] else {
                    let bound = if matches!(low, ExprView::Value(_)) { high } else { low };
                    return Err(sql(&describe(&bound)));
                };
                Filter::Between(self.filtered(column)?, json(low), json(high))
            }
            ConditionView::Sql(name) => return Err(sql(name)),
        })
    }

    fn filters(&self, conditions: &[Condition]) -> Result<Vec<Filter>> {
        conditions.iter().map(|condition| self.filter(condition)).collect()
    }

    /// A comparison with NULL, such as `eq(None)`, filters on whether the field has a value.
    fn compare(&self, field: String, operator: Operator, value: Json) -> Filter {
        match (operator, value) {
            (Operator::Eq, Json::Null) => Filter::Null(field),
            (Operator::Ne, Json::Null) => Filter::Not(Box::new(Filter::Null(field))),
            (operator, value) => Filter::Compare(field, operator, value),
        }
    }

    /// Check `order` and translate it.
    pub(crate) fn order(&self, order: &Order) -> Result<Sort> {
        let (expr, direction) = order.view();
        let ExprView::Column(column) = expr else {
            return Err(crate::error::fail(format!(
                "a search of `{}` can't order by {}; order by a field marked `#[search(sort)]`",
                M::META.name,
                describe(&expr)
            )));
        };
        // The database engine, the fake, and Meilisearch order by the key without a mark; Typesense
        // refuses it, and Turbopuffer refuses every order...
        let name = self.own(column.qualifiers, column.name)?;
        if name != self.index.key && !self.index.field(name).is_some_and(|field| field.sort) {
            return Err(self.unmarked(name, "order by", "sort"));
        }

        Ok(Sort {
            field: name.to_owned(),
            descending: direction == Direction::Desc,
        })
    }

    /// Check that `expr` names the key or a field marked `filter`, and return its name.
    fn filtered(&self, expr: ExprView<'_>) -> Result<String> {
        let ExprView::Column(column) = expr else {
            return Err(sql(&describe(&expr)));
        };
        let name = self.own(column.qualifiers, column.name)?;
        if name == self.index.key || self.index.field(name).is_some_and(|field| field.filter) {
            return Ok(name.to_owned());
        }

        Err(self.unmarked(name, "filter on", "filter"))
    }

    /// The error of a search that does `what` with the field `name`, which lacks the `mark`. A
    /// model with a search document takes the marks on the document's fields.
    fn unmarked(&self, name: &str, what: &str, mark: &str) -> crate::Error {
        let model = M::META.name;
        let fix = if M::__DOCUMENT {
            format!(
                "add `{mark}` to the `#[search(..)]` of the `{name}` field of `{model}`'s search document, the \
                 struct that `#[model(searchable(document = ..))]` names, adding the field when it's missing"
            )
        } else {
            format!("add `{mark}` to the `#[search(..)]` of `{model}`'s `{name}` field")
        };

        crate::error::fail(format!(
            "a search of `{model}` can't {what} `{name}`, which isn't marked `#[search({mark})]`; {fix}"
        ))
    }

    /// The name of a column of the model's own table.
    fn own<'n>(&self, qualifiers: &[String], name: &'n str) -> Result<&'n str> {
        match qualifiers {
            [] => Ok(name),
            [table] if table == M::META.table => Ok(name),
            _ => Err(crate::error::fail(format!(
                "a search of `{}` can only use the columns of `{}`, not `{}.{name}`",
                M::META.name,
                M::META.table,
                qualifiers.join(".")
            ))),
        }
    }

    fn compare_values(&self, left: &ExprView<'_>, right: &ExprView<'_>) -> crate::Error {
        match (left, right) {
            (ExprView::Sql(name), _) | (_, ExprView::Sql(name)) => sql(name),
            _ => crate::error::fail(format!(
                "a search of `{}` compares a field with a value, not two fields or two values",
                M::META.name
            )),
        }
    }
}

impl From<crate::db::Operator> for Operator {
    fn from(operator: crate::db::Operator) -> Self {
        match operator {
            crate::db::Operator::Eq => Self::Eq,
            crate::db::Operator::Ne => Self::Ne,
            crate::db::Operator::Lt => Self::Lt,
            crate::db::Operator::Le => Self::Le,
            crate::db::Operator::Gt => Self::Gt,
            crate::db::Operator::Ge => Self::Ge,
        }
    }
}

impl Operator {
    /// The operator of the comparison with its sides swapped, as `5 < x` is `x > 5`.
    const fn flipped(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Gt => Self::Lt,
            Self::Ge => Self::Le,
            operator @ (Self::Eq | Self::Ne) => operator,
        }
    }
}

fn describe(expr: &ExprView<'_>) -> String {
    match expr {
        ExprView::Column(column) => format!("`{}`", column.name),
        ExprView::Value(_) => "a value".to_owned(),
        ExprView::Sql(name) => (*name).to_owned(),
    }
}

fn sql(name: &str) -> crate::Error {
    crate::error::fail(format!(
        "a search can't run {name}, which only a database can; filter on fields marked `#[search(filter)]` with \
         `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_in`, `is_not_in`, `between`, `is_null`, or `is_not_null`, or run \
         a model query instead"
    ))
}
