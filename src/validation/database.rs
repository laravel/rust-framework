use std::panic::Location;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::Field;
use super::messages::Message;
use crate::db::sqlx::AssertSqlSafe;
use crate::db::template::{is_identifier_path, quote};
use crate::db::{self, Condition, Driver, Expr, IntoCondition, IntoExpr, col};
use crate::http::Request;
use crate::model::Model;
use crate::routing::RouteModel;

/// A [`Rule::unique`](super::Rule::unique) or [`Rule::unique_in`](super::Rule::unique_in) rule, with the row it
/// skips and the rows it filters to. It converts into a [`Rule`](super::Rule).
///
/// ```
/// use laravel::db::col;
/// use laravel::validation::{Rule, Rules};
///
/// let rules = Rules::new().field(
///     "email",
///     [Rule::unique_in::<String>("users", "email").ignore_user().filter(col("deleted_at").is_null())],
/// );
/// ```
#[derive(Clone, Debug)]
pub struct Unique {
    lookup: Lookup,
    ignore: Option<Ignore>,
    /// The column that holds the skipped row's ID, when the rule names one.
    ignore_column: Option<String>,
}

/// A [`Rule::exists`](super::Rule::exists) or [`Rule::exists_in`](super::Rule::exists_in) rule, with the rows it
/// filters to. It converts into a [`Rule`](super::Rule).
///
/// ```
/// use laravel::db::col;
/// use laravel::validation::{Rule, Rules};
///
/// let rules = Rules::new().field("category_id", [Rule::exists_in::<i64>("categories", "id").filter(col("active"))]);
/// ```
#[derive(Clone, Debug)]
pub struct Exists(Lookup);

#[derive(Clone, Debug)]
struct Lookup {
    table: String,
    column: String,
    /// The connection to look on, or `None` for the default connection.
    connection: Option<&'static str>,
    /// The conditions a row must also meet, each added by a `filter` call.
    filters: Vec<Condition>,
    /// The conditions that read route parameters, built for each request.
    route_filters: Vec<RouteCondition>,
    bind: fn(&Value) -> Option<db::Value<'static>>,
    /// Where the application declared the rule, which its errors point to.
    declared: &'static Location<'static>,
}

/// A `filter = ..` condition that reads the request's route models, as `#[validate]` writes it.
#[doc(hidden)]
pub type RouteCondition = for<'r> fn(&'r Request) -> BoxFuture<'r, crate::Result<Option<Condition>>>;

/// The key of the `P` that the route parameter `parameter` names, which `route::<P>("parameter")` in
/// a `filter = ..` condition reads. It keeps the key's type, so a typed column compares only with
/// a key of its own type. The request finds each record once, as route model binding does.
#[doc(hidden)]
pub async fn route_key<P: Model + RouteModel>(request: &Request, parameter: &str) -> crate::Result<<P as Model>::Key> {
    let model: P = request.model(parameter).await?;

    Ok(P::META.key.get(&model).clone())
}

/// The key column of the `P` that the route parameter names, and its key, for
/// [`Unique::ignore_route`].
type RouteModelKey = for<'r> fn(&'r Request, &'r str) -> BoxFuture<'r, crate::Result<(&'static str, Expr)>>;

fn route_model_key<'r, P: Model + RouteModel>(
    request: &'r Request,
    parameter: &'r str,
) -> BoxFuture<'r, crate::Result<(&'static str, Expr)>> {
    Box::pin(async move {
        Ok((
            P::META.key.name(),
            route_key::<P>(request, parameter).await?.into_expr(),
        ))
    })
}

/// Where a [`Unique`] rule finds the ID of the row it skips.
#[derive(Clone, Debug)]
enum Ignore {
    User,
    Route(String, RouteModelKey),
    Id(db::Value<'static>),
}

/// The ID of the row to skip. The rule compares text from the request with the column as text, so
/// it matches integer, UUID, and text keys. It compares a typed ID, and a route model's key, with the
/// column directly.
enum Ignored {
    Text(String),
    Value(db::Value<'static>),
    Key(Expr),
}

impl Unique {
    #[track_caller]
    pub(super) fn new<T: DeserializeOwned + Into<db::Value<'static>>>(
        table: String,
        column: String,
        connection: Option<&'static str>,
    ) -> Self {
        Self {
            lookup: Lookup::new::<T>(table, column, connection),
            ignore: None,
            ignore_column: None,
        }
    }

    /// Skip the row with this ID, such as the team a handler is updating. Borrowed IDs are copied
    /// into the rule. A null ID, such as `None::<i64>`, skips no row.
    ///
    /// ```
    /// use laravel::validation::Rule;
    ///
    /// # let team_id = 7_i64;
    /// let rule = Rule::unique_in::<String>("teams", "name").ignore(team_id);
    /// ```
    #[must_use]
    pub fn ignore<'a>(mut self, id: impl Into<db::Value<'a>>) -> Self {
        self.ignore = Some(Ignore::Id(id.into().into_owned()));
        self
    }

    /// Skip the logged-in user's row, so a user can keep their own email address. Guests skip no row.
    ///
    /// The rule finds the row by the user model's key column when the session guard finds users
    /// with [`model::Users`](crate::model::Users), and by `id` otherwise.
    #[must_use]
    pub fn ignore_user(mut self) -> Self {
        self.ignore = Some(Ignore::User);
        self
    }

    /// Skip the row of the `P` that this route parameter names, such as `team` in
    /// `/teams/{team}`, by `P`'s key column. The rule finds
    /// the model as route model binding does, once per request, so it works when the route names
    /// the model by another column, such as a slug.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model(route_key = "slug")] #[derive(Clone)] pub struct Team { pub id: i64, pub slug: String }
    /// use laravel::validation::Rule;
    ///
    /// let rule = Rule::unique_in::<String>("teams", "name").ignore_route::<Team>("team");
    /// ```
    #[must_use]
    pub fn ignore_route<P: Model + RouteModel>(mut self, parameter: impl Into<String>) -> Self {
        self.ignore = Some(Ignore::Route(parameter.into(), route_model_key::<P>));
        self
    }

    /// [`ignore_route`](Self::ignore_route) for the model that `column` belongs to, which
    /// `unique(Team::name, ignore = route("team"))` writes.
    #[doc(hidden)]
    #[must_use]
    pub fn __ignore_route_of<P: Model + RouteModel, C>(
        self,
        _column: crate::model::Column<P, C>,
        parameter: impl Into<String>,
    ) -> Self {
        self.ignore_route::<P>(parameter)
    }

    /// Find the skipped row by this column, such as `uuid` or `slug`, instead of `id` or the user
    /// model's key column. The rule compares the column with the ID as given.
    #[must_use]
    pub fn ignore_column(mut self, column: impl Into<String>) -> Self {
        self.ignore_column = Some(column.into());
        self
    }

    /// Check only the rows that meet `condition`, such as the rows of one team. Each call adds a
    /// condition that must also hold, as [`Builder::filter`](crate::db::Builder::filter) does. A
    /// `None` condition adds nothing.
    ///
    /// ```
    /// use laravel::db::col;
    /// use laravel::validation::Rule;
    ///
    /// # let team_id = 7_i64;
    /// let rule = Rule::unique_in::<String>("members", "email").filter(col("team_id").eq(team_id));
    /// ```
    #[must_use]
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.lookup.filters.extend(condition.into_condition());
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __filter_route(mut self, condition: RouteCondition) -> Self {
        self.lookup.route_filters.push(condition);
        self
    }

    pub(super) async fn check(&self, field: &Field<'_>) -> crate::Result<Option<Message>> {
        self.taken(field).await.map_err(|error| error.at(self.lookup.declared))
    }

    async fn taken(&self, field: &Field<'_>) -> crate::Result<Option<Message>> {
        let Some(value) = self.lookup.value(field) else {
            return Ok(None);
        };
        let named = self.ignore_column.as_deref();
        let ignored = match &self.ignore {
            None => None,
            Some(Ignore::Id(id)) => Some((named.unwrap_or("id"), Ignored::Value(id.clone()))),
            Some(Ignore::User) => crate::auth::user_id(field.request("unique")?)
                .await?
                .map(|(id, column)| id_text(&id).map(|id| (named.unwrap_or(column), Ignored::Text(id))))
                .transpose()?,
            Some(Ignore::Route(parameter, key)) => {
                let (column, key) = key(field.request("unique")?, parameter).await?;
                Some((named.unwrap_or(column), Ignored::Key(key)))
            }
        };

        let filters = self.lookup.route_filters(field, "unique").await?;
        let taken = self.lookup.find(value, filters, ignored).await?;

        Ok(taken.then(|| Message::rule("unique")))
    }
}

impl Exists {
    #[track_caller]
    pub(super) fn new<T: DeserializeOwned + Into<db::Value<'static>>>(
        table: String,
        column: String,
        connection: Option<&'static str>,
    ) -> Self {
        Self(Lookup::new::<T>(table, column, connection))
    }

    /// Accept only the rows that meet `condition`, such as categories that aren't archived. Each
    /// call adds a condition that must also hold, as [`Builder::filter`](crate::db::Builder::filter)
    /// does. A `None` condition adds nothing.
    ///
    /// ```
    /// use laravel::db::col;
    /// use laravel::validation::Rule;
    ///
    /// let rule = Rule::exists_in::<i64>("categories", "id").filter(col("archived_at").is_null());
    /// ```
    #[must_use]
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.0.filters.extend(condition.into_condition());
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __filter_route(mut self, condition: RouteCondition) -> Self {
        self.0.route_filters.push(condition);
        self
    }

    pub(super) async fn check(&self, field: &Field<'_>) -> crate::Result<Option<Message>> {
        self.missing(field).await.map_err(|error| error.at(self.0.declared))
    }

    async fn missing(&self, field: &Field<'_>) -> crate::Result<Option<Message>> {
        let Some(value) = self.0.value(field) else {
            return Ok(None);
        };

        let filters = self.0.route_filters(field, "exists").await?;
        let found = self.0.find(value, filters, None).await?;

        Ok((!found).then(|| Message::rule("exists")))
    }
}

impl Lookup {
    #[track_caller]
    fn new<T: DeserializeOwned + Into<db::Value<'static>>>(
        table: String,
        column: String,
        connection: Option<&'static str>,
    ) -> Self {
        Self {
            table,
            column,
            connection,
            filters: Vec::new(),
            route_filters: Vec::new(),
            bind: |value| crate::http::typed::deserialize::<T>(value, &[]).ok().map(Into::into),
            declared: Location::caller(),
        }
    }

    fn value(&self, field: &Field<'_>) -> Option<db::Value<'static>> {
        field.value.and_then(self.bind)
    }

    /// The conditions of the filters that read route parameters, for this request.
    async fn route_filters(&self, field: &Field<'_>, rule: &str) -> crate::Result<Vec<Condition>> {
        let mut conditions = Vec::new();
        for filter in &self.route_filters {
            conditions.extend(filter(field.request(rule)?).await?);
        }

        Ok(conditions)
    }

    /// Whether a row that meets the filters, and `route_filters`, has the value, other than the one
    /// whose `column` holds the ignored ID. The comparison is null-safe, so a null ID skips no row and
    /// rows with a null key still count.
    async fn find(
        &self,
        value: db::Value<'static>,
        route_filters: Vec<Condition>,
        ignored: Option<(&str, Ignored)>,
    ) -> crate::Result<bool> {
        let ignore_column = ignored.as_ref().map(|(column, _)| *column);
        for identifier in [self.table.as_str(), &self.column].into_iter().chain(ignore_column) {
            if !is_identifier_path(identifier) {
                return Err(crate::abort_with(
                    500,
                    format!("`{identifier}` isn't a table or column name for a database validation rule"),
                ));
            }
        }

        let connection = match self.connection {
            Some(name) => db::connection(name)?,
            None => db::default_connection()?,
        };
        let driver = connection.driver();
        if !holds(driver, &value) {
            return Ok(false);
        }
        let skipped = ignored.and_then(|(column, ignored)| match ignored {
            Ignored::Text(id) => {
                let id = db::Value::Text(Some(id.into()));
                holds(driver, &id).then(|| text(driver, column).is_distinct_from(id))
            }
            Ignored::Value(id) => holds(driver, &id).then(|| col(column).is_distinct_from(id)),
            Ignored::Key(key) => Some(col(column).is_distinct_from(key)),
        });

        let query = connection
            .table(self.table.as_str())
            .filter(col(&self.column).eq(value))
            .filter(skipped);

        self.filters
            .iter()
            .cloned()
            .chain(route_filters)
            .fold(query, db::Builder::filter)
            .exists()
            .await
    }
}

/// A column cast to text, so an ID from the request matches integer, UUID, and text keys...
fn text(driver: Driver, column: &str) -> Expr {
    let text = match driver {
        Driver::MySql | Driver::MariaDb => "char",
        _ => "text",
    };

    db::expr(db::raw!(AssertSqlSafe(format!(
        "cast({} as {text})",
        quote(driver, column)
    ))))
}

/// Whether the driver can bind the value. One it can't, such as an unsigned integer above
/// `i64::MAX` on PostgreSQL, isn't in any column, so the lookup skips the query instead of failing,
/// and an ignored ID it can't bind skips no row.
fn holds(driver: Driver, value: &db::Value<'_>) -> bool {
    match (value, driver) {
        (db::Value::UnsignedInteger(Some(value)), Driver::Postgres | Driver::Sqlite) => i64::try_from(*value).is_ok(),
        (db::Value::Text(Some(text)), Driver::Postgres) => !text.contains('\0'),
        _ => true,
    }
}

fn id_text(id: &Value) -> crate::Result<String> {
    match id {
        Value::String(id) => Ok(id.clone()),
        Value::Number(id) => Ok(id.to_string()),
        _ => Err(crate::abort_with(
            500,
            "the `unique` rule ignores the user's row by ID, so the ID must serialize as a number or string",
        )),
    }
}
