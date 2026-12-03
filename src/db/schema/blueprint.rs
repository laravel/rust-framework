//! A table's definition or alteration, built by the closure that [`Schema::create`] and
//! [`Schema::alter`] pass a [`Blueprint`] to.

use crate::db::identifier::TableName;
#[cfg(doc)]
use crate::db::schema::Schema;
use crate::db::{Condition, Expr, IntoExpr};
use crate::str::Str as _;

/// The columns, indexes, and constraints of a table that [`Schema::create`] creates, or the changes
/// [`Schema::alter`] makes to one. Column methods return the new column, so modifiers chain onto it.
///
/// ```no_run
/// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
/// use laravel::db::col;
///
/// tx.schema().create("posts", |table| {
///     table.id();
///     table.foreign_id("user_id").constrained().cascade_on_delete();
///     table.string("title");
///     table.text("body").nullable();
///     table.integer("votes").unsigned().default(0);
///     table.timestamps();
///
///     table.index(["user_id", "created_at"]);
///     table.check("posts_votes_check", col("votes").ge(0));
/// }).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct Blueprint {
    pub(crate) table: TableName,
    pub(crate) columns: Vec<ColumnDefinition>,
    pub(crate) commands: Vec<Command>,
    pub(crate) options: TableOptions,
}

/// Options that apply to the table itself.
#[derive(Clone, Debug, Default)]
pub(crate) struct TableOptions {
    pub(crate) temporary: bool,
    pub(crate) engine: Option<String>,
    pub(crate) charset: Option<String>,
    pub(crate) collation: Option<String>,
    pub(crate) comment: Option<String>,
}

/// A change to the table other than adding or changing a column, in the order the closure made it.
#[derive(Clone, Debug)]
pub(crate) enum Command {
    Index(IndexDefinition),
    Foreign(ForeignKeyDefinition),
    Check { name: String, condition: Condition },
    DropColumns(DropColumns),
    RenameColumn { from: String, to: String },
    DropPrimary,
    DropIndex { kind: IndexKind, name: String },
    DropForeign(String),
    DropCheck(String),
    RenameIndex { from: String, to: String },
}

impl Blueprint {
    pub(crate) fn new(table: TableName) -> Self {
        Self {
            table,
            columns: Vec::new(),
            commands: Vec::new(),
            options: TableOptions::default(),
        }
    }

    /// This blueprint with the indexes and foreign keys its columns declare as commands, ahead of
    /// the other commands, so later commands such as `rename_index` find them.
    pub(crate) fn with_column_constraints(mut self) -> Self {
        let mut commands = Vec::new();
        for column in &mut self.columns {
            for kind in std::mem::take(&mut column.indexes) {
                commands.push(Command::Index(IndexDefinition::new(kind, vec![column.name.clone()])));
            }
            commands.extend(column.foreign.take().map(Command::Foreign));
        }
        commands.append(&mut self.commands);
        self.commands = commands;
        self
    }

    fn column(&mut self, name: impl Into<String>, kind: Type) -> &mut ColumnDefinition {
        self.columns.push_mut(ColumnDefinition::new(name.into(), kind))
    }

    fn integer_column(&mut self, name: impl Into<String>, size: IntegerSize) -> &mut ColumnDefinition {
        self.column(name, Type::integer(size))
    }

    fn increments_column(&mut self, name: impl Into<String>, size: IntegerSize) -> &mut ColumnDefinition {
        let column = self.integer_column(name, size).unsigned();
        column.auto_increment();
        column
    }

    /// An auto-incrementing `id` column that's the primary key: an unsigned big integer.
    pub fn id(&mut self) -> &mut ColumnDefinition {
        self.big_increments("id")
    }

    /// An auto-incrementing unsigned integer primary key.
    pub fn increments(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.increments_column(name, IntegerSize::Integer)
    }

    /// An auto-incrementing unsigned big integer primary key.
    pub fn big_increments(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.increments_column(name, IntegerSize::Big)
    }

    /// An auto-incrementing unsigned medium integer primary key.
    pub fn medium_increments(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.increments_column(name, IntegerSize::Medium)
    }

    /// An auto-incrementing unsigned small integer primary key.
    pub fn small_increments(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.increments_column(name, IntegerSize::Small)
    }

    /// An auto-incrementing unsigned tiny integer primary key.
    pub fn tiny_increments(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.increments_column(name, IntegerSize::Tiny)
    }

    /// A 32-bit integer.
    pub fn integer(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.integer_column(name, IntegerSize::Integer)
    }

    /// A 64-bit integer.
    pub fn big_integer(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.integer_column(name, IntegerSize::Big)
    }

    /// A 24-bit integer on MySQL and MariaDB, and a 32-bit one elsewhere.
    pub fn medium_integer(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.integer_column(name, IntegerSize::Medium)
    }

    /// A 16-bit integer.
    pub fn small_integer(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.integer_column(name, IntegerSize::Small)
    }

    /// An 8-bit integer on MySQL and MariaDB, a 16-bit one on PostgreSQL, and `integer` on SQLite.
    pub fn tiny_integer(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.integer_column(name, IntegerSize::Tiny)
    }

    /// A float with 53 bits of precision, which every database stores as a double. Set 24 bits or
    /// fewer with [`ColumnDefinition::precision`] for a single-precision float on PostgreSQL, MySQL, and
    /// MariaDB.
    pub fn float(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Float(53))
    }

    /// A double-precision float.
    pub fn double(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Double)
    }

    /// An exact decimal with `total` digits, `places` of them after the decimal point.
    pub fn decimal(&mut self, name: impl Into<String>, total: u8, places: u8) -> &mut ColumnDefinition {
        self.column(name, Type::Decimal { total, places })
    }

    /// A boolean. MySQL, MariaDB, and SQLite store it as `tinyint(1)`.
    pub fn boolean(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Boolean)
    }

    /// Fixed-length text of 255 characters. Set another length with [`ColumnDefinition::length`].
    pub fn char(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Char(255))
    }

    /// Text of up to 255 characters, as `varchar(255)`. Set another length with
    /// [`ColumnDefinition::length`].
    pub fn string(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::String(255))
    }

    /// Text of up to 255 bytes on MySQL and MariaDB, and `text` elsewhere.
    pub fn tiny_text(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Text(TextSize::Tiny))
    }

    /// Text of up to 64 KiB on MySQL and MariaDB, and unlimited text elsewhere.
    pub fn text(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Text(TextSize::Text))
    }

    /// Text of up to 16 MiB on MySQL and MariaDB, and unlimited text elsewhere.
    pub fn medium_text(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Text(TextSize::Medium))
    }

    /// Text of up to 4 GiB on MySQL and MariaDB, and unlimited text elsewhere.
    pub fn long_text(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Text(TextSize::Long))
    }

    /// Text that must be one of `values`: an `enum` on MySQL and MariaDB, and a `varchar` with a
    /// check constraint elsewhere.
    pub fn enumeration(&mut self, name: impl Into<String>, values: impl IntoColumns) -> &mut ColumnDefinition {
        self.column(name, Type::Enum(values.into_columns()))
    }

    /// A MySQL and MariaDB `set`, which holds any combination of `values`. Other databases fail.
    pub fn set(&mut self, name: impl Into<String>, values: impl IntoColumns) -> &mut ColumnDefinition {
        self.column(name, Type::Set(values.into_columns()))
    }

    /// A JSON document: `json` on PostgreSQL, MySQL, and MariaDB, and `text` on SQLite.
    pub fn json(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Json)
    }

    /// A binary JSON document: `jsonb` on PostgreSQL, and the same as [`Self::json`] elsewhere.
    pub fn jsonb(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Jsonb)
    }

    /// A calendar date.
    pub fn date(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Date)
    }

    /// A date and time without a time zone, to whole seconds. Keep fractions of a second with
    /// [`ColumnDefinition::precision`].
    pub fn date_time(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::DateTime {
                precision: 0,
                time_zone: false,
            },
        )
    }

    /// A date and time with a time zone on PostgreSQL. Elsewhere it's [`Self::date_time`].
    pub fn date_time_tz(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::DateTime {
                precision: 0,
                time_zone: true,
            },
        )
    }

    /// A time of day, to whole seconds.
    pub fn time(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::Time {
                precision: 0,
                time_zone: false,
            },
        )
    }

    /// A time of day with a time zone on PostgreSQL. Elsewhere it's [`Self::time`].
    pub fn time_tz(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::Time {
                precision: 0,
                time_zone: true,
            },
        )
    }

    /// A timestamp, to whole seconds: `timestamp` on PostgreSQL, MySQL, and MariaDB, and
    /// `datetime` on SQLite.
    pub fn timestamp(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::Timestamp {
                precision: 0,
                time_zone: false,
            },
        )
    }

    /// A timestamp with a time zone on PostgreSQL. Elsewhere it's [`Self::timestamp`].
    pub fn timestamp_tz(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::Timestamp {
                precision: 0,
                time_zone: true,
            },
        )
    }

    /// Nullable `created_at` and `updated_at` timestamps.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().create("events", |table| {
    ///     table.id();
    ///     table.timestamps().precision(6);
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn timestamps(&mut self) -> Timestamps<'_> {
        self.timestamp("created_at").nullable();
        self.timestamp("updated_at").nullable();
        self.last_two()
    }

    /// Nullable `created_at` and `updated_at` timestamps with time zones.
    pub fn timestamps_tz(&mut self) -> Timestamps<'_> {
        self.timestamp_tz("created_at").nullable();
        self.timestamp_tz("updated_at").nullable();
        self.last_two()
    }

    fn last_two(&mut self) -> Timestamps<'_> {
        let start = self.columns.len() - 2;
        Timestamps {
            columns: &mut self.columns[start..],
        }
    }

    /// A nullable `deleted_at` timestamp, for rows that are deleted by setting it.
    pub fn soft_deletes(&mut self) -> &mut ColumnDefinition {
        self.timestamp("deleted_at").nullable()
    }

    /// A nullable `deleted_at` timestamp with a time zone.
    pub fn soft_deletes_tz(&mut self) -> &mut ColumnDefinition {
        self.timestamp_tz("deleted_at").nullable()
    }

    /// A year: `year` on MySQL and MariaDB, and an integer elsewhere.
    pub fn year(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Year)
    }

    /// Binary data: `blob` on MySQL, MariaDB, and SQLite, and `bytea` on PostgreSQL. With
    /// [`ColumnDefinition::length`], MySQL and MariaDB store up to that many bytes as `varbinary`,
    /// or exactly that many as `binary` with [`ColumnDefinition::fixed`].
    pub fn binary(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(
            name,
            Type::Binary {
                length: None,
                fixed: false,
            },
        )
    }

    /// A UUID: `uuid` on PostgreSQL and MariaDB, `char(36)` on MySQL, and text on SQLite.
    pub fn uuid(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Uuid)
    }

    /// A ULID, as `char(26)`, or text on SQLite.
    pub fn ulid(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Ulid)
    }

    /// An unsigned big integer for a key of another table. Add the constraint with
    /// [`ColumnDefinition::constrained`] or [`ColumnDefinition::references`].
    pub fn foreign_id(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.big_integer(name).unsigned()
    }

    /// A UUID column for a key of another table.
    pub fn foreign_uuid(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.uuid(name)
    }

    /// A ULID column for a key of another table.
    pub fn foreign_ulid(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.ulid(name)
    }

    /// An IPv4 or IPv6 address, as `varchar(45)` text, which [`IpAddr`](std::net::IpAddr) reads and
    /// writes on every database.
    pub fn ip_address(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::IpAddress)
    }

    /// A MAC address, as `varchar(17)` text.
    pub fn mac_address(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::MacAddress)
    }

    /// A geometry. PostgreSQL needs the PostGIS extension.
    pub fn geometry(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Geometry)
    }

    /// A point, line, or shape on the earth, in WGS 84 coordinates. PostgreSQL needs the PostGIS
    /// extension.
    pub fn geography(&mut self, name: impl Into<String>) -> &mut ColumnDefinition {
        self.column(name, Type::Geography)
    }

    /// An embedding of `dimensions` floats. It runs on PostgreSQL with the pgvector extension and
    /// on MariaDB 11.7 or later. [`ColumnDefinition::index`] on it adds a vector index.
    pub fn vector(&mut self, name: impl Into<String>, dimensions: u32) -> &mut ColumnDefinition {
        self.column(name, Type::Vector(dimensions))
    }

    /// `{name}_type` and `{name}_id` columns, with an index on both, for a row of any of several tables.
    pub fn morphs(&mut self, name: &str) {
        self.morph_columns(name, Self::foreign_id, false);
    }

    /// [`Self::morphs`] with nullable columns.
    pub fn nullable_morphs(&mut self, name: &str) {
        self.morph_columns(name, Self::foreign_id, true);
    }

    /// [`Self::morphs`] with a UUID key.
    pub fn uuid_morphs(&mut self, name: &str) {
        self.morph_columns(name, Self::uuid, false);
    }

    /// [`Self::uuid_morphs`] with nullable columns.
    pub fn nullable_uuid_morphs(&mut self, name: &str) {
        self.morph_columns(name, Self::uuid, true);
    }

    /// [`Self::morphs`] with a ULID key.
    pub fn ulid_morphs(&mut self, name: &str) {
        self.morph_columns(name, Self::ulid, false);
    }

    /// [`Self::ulid_morphs`] with nullable columns.
    pub fn nullable_ulid_morphs(&mut self, name: &str) {
        self.morph_columns(name, Self::ulid, true);
    }

    fn morph_columns(&mut self, name: &str, key: fn(&mut Self, String) -> &mut ColumnDefinition, nullable: bool) {
        self.string(format!("{name}_type")).nullable = nullable;
        key(self, format!("{name}_id")).nullable = nullable;
        self.index([format!("{name}_type"), format!("{name}_id")]);
    }

    /// A nullable `remember_token` of 100 characters, for "remember me" logins.
    pub fn remember_token(&mut self) -> &mut ColumnDefinition {
        self.string("remember_token").length(100).nullable()
    }

    fn push_index(&mut self, kind: IndexKind, columns: Vec<String>) -> &mut IndexDefinition {
        self.commands.push(Command::Index(IndexDefinition::new(kind, columns)));
        match self.commands.last_mut() {
            Some(Command::Index(index)) => index,
            _ => unreachable!("an index was just added"),
        }
    }

    /// Make `columns` the primary key.
    pub fn primary(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.push_index(IndexKind::Primary, columns.into_columns())
    }

    /// A unique index on `columns`, named `{table}_{columns}_unique` unless you name it.
    pub fn unique(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.push_index(IndexKind::Unique, columns.into_columns())
    }

    /// An index on `columns`, named `{table}_{columns}_index` unless you name it.
    pub fn index(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.push_index(IndexKind::Index, columns.into_columns())
    }

    /// A full-text index for [`db::search`](crate::db::search) on `columns`, on PostgreSQL, MySQL,
    /// and MariaDB. PostgreSQL indexes the same expression the search compiles to.
    pub fn full_text(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.push_index(IndexKind::FullText, columns.into_columns())
    }

    /// A spatial index on a geometry or geography column, except on SQLite.
    pub fn spatial_index(&mut self, columns: impl IntoColumns) -> &mut IndexDefinition {
        self.push_index(IndexKind::Spatial, columns.into_columns())
    }

    /// A cosine-distance index on a vector column, for [`Expr::cosine_distance`]. It runs on
    /// PostgreSQL with pgvector, as an HNSW index, and on MariaDB 11.7 or later.
    pub fn vector_index(&mut self, column: impl Into<String>) -> &mut IndexDefinition {
        self.push_index(IndexKind::Vector, vec![column.into()])
    }

    /// A foreign key on `columns`. Name the table and columns it references with
    /// [`ForeignColumns::references`]. For a key column of a single column, use
    /// [`ColumnDefinition::constrained`] instead.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().create("line_items", |table| {
    ///     table.string("order_number");
    ///     table.integer("line");
    ///     table.foreign(["order_number"]).references("orders", ["number"]).cascade_on_delete();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn foreign(&mut self, columns: impl IntoColumns) -> ForeignColumns<'_> {
        ForeignColumns {
            blueprint: self,
            columns: columns.into_columns(),
        }
    }

    /// A check constraint named `name`, which every row must meet. The condition is an expression,
    /// such as `col("price").ge(0)`, and its values become SQL literals.
    pub fn check(&mut self, name: impl Into<String>, condition: impl Into<Condition>) {
        self.commands.push(Command::Check {
            name: name.into(),
            condition: condition.into(),
        });
    }

    /// Create the table as a temporary table, which only this database session sees and which the
    /// database drops when the session ends.
    pub const fn temporary(&mut self) {
        self.options.temporary = true;
    }

    /// The MySQL and MariaDB storage engine, such as `InnoDB`.
    pub fn engine(&mut self, engine: impl Into<String>) {
        self.options.engine = Some(engine.into());
    }

    /// The MySQL and MariaDB default character set for the table's text columns.
    pub fn charset(&mut self, charset: impl Into<String>) {
        self.options.charset = Some(charset.into());
    }

    /// The MySQL and MariaDB default collation for the table's text columns.
    pub fn collation(&mut self, collation: impl Into<String>) {
        self.options.collation = Some(collation.into());
    }

    /// A comment on the table, on PostgreSQL, MySQL, and MariaDB.
    pub fn comment(&mut self, comment: impl Into<String>) {
        self.options.comment = Some(comment.into());
    }

    /// Drop one or more columns, and the indexes on them.
    pub fn drop_column(&mut self, columns: impl IntoColumns) -> &mut DropColumns {
        self.commands.push(Command::DropColumns(DropColumns {
            columns: columns.into_columns(),
            instant: false,
            lock: None,
        }));
        match self.commands.last_mut() {
            Some(Command::DropColumns(drop)) => drop,
            _ => unreachable!("a drop was just added"),
        }
    }

    /// Rename a column.
    pub fn rename_column(&mut self, from: impl Into<String>, to: impl Into<String>) {
        self.commands.push(Command::RenameColumn {
            from: from.into(),
            to: to.into(),
        });
    }

    /// Drop the `created_at` and `updated_at` columns.
    pub fn drop_timestamps(&mut self) {
        self.drop_column(["created_at", "updated_at"]);
    }

    /// Drop the `deleted_at` column.
    pub fn drop_soft_deletes(&mut self) {
        self.drop_column("deleted_at");
    }

    /// Drop the `remember_token` column.
    pub fn drop_remember_token(&mut self) {
        self.drop_column("remember_token");
    }

    /// Drop the `{name}_type` and `{name}_id` columns of [`Self::morphs`] and their index.
    pub fn drop_morphs(&mut self, name: &str) {
        self.drop_index([format!("{name}_type"), format!("{name}_id")]);
        self.drop_column([format!("{name}_type"), format!("{name}_id")]);
    }

    /// On MySQL and MariaDB, place the columns that `columns` adds after `column`, in the order it
    /// adds them. A column that sets its own position keeps it.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("users", |table| {
    ///     table.after("password", |table| {
    ///         table.string("address_line1");
    ///         table.string("address_line2").nullable();
    ///         table.string("city");
    ///     });
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn after(&mut self, column: impl Into<String>, columns: impl FnOnce(&mut Self)) {
        let start = self.columns.len();
        columns(self);
        let mut previous = column.into();
        for column in &mut self.columns[start..] {
            let previous = std::mem::replace(&mut previous, column.name.clone());
            column.position.get_or_insert(Position::After(previous));
        }
    }

    /// Drop the primary key.
    pub fn drop_primary(&mut self) {
        self.commands.push(Command::DropPrimary);
    }

    fn drop_index_of(&mut self, kind: IndexKind, index: impl IntoIndexName) {
        let name = index.into_index().name(&self.table.to_string(), kind.suffix());
        self.commands.push(Command::DropIndex { kind, name });
    }

    /// Drop a unique index, by its name or by its columns, which name it by convention.
    pub fn drop_unique(&mut self, index: impl IntoIndexName) {
        self.drop_index_of(IndexKind::Unique, index);
    }

    /// Drop an index, by its name, such as `"posts_slug_index"`, or by its columns, such as `["slug"]`.
    pub fn drop_index(&mut self, index: impl IntoIndexName) {
        self.drop_index_of(IndexKind::Index, index);
    }

    /// Drop a full-text index, by its name or its columns.
    pub fn drop_full_text(&mut self, index: impl IntoIndexName) {
        self.drop_index_of(IndexKind::FullText, index);
    }

    /// Drop a spatial index, by its name or its columns.
    pub fn drop_spatial_index(&mut self, index: impl IntoIndexName) {
        self.drop_index_of(IndexKind::Spatial, index);
    }

    /// Drop a vector index, by its name or its column.
    pub fn drop_vector_index(&mut self, index: impl IntoIndexName) {
        self.drop_index_of(IndexKind::Vector, index);
    }

    /// Drop a foreign key, by its name or by its columns, which name it `{table}_{columns}_foreign`.
    pub fn drop_foreign(&mut self, index: impl IntoIndexName) {
        let name = index.into_index().name(&self.table.to_string(), "foreign");
        self.commands.push(Command::DropForeign(name));
    }

    /// Drop the foreign key on `column` that [`ColumnDefinition::constrained`] adds, by its
    /// conventional name, then drop the column.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("posts", |table| {
    ///     table.drop_constrained_foreign_id("user_id");
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn drop_constrained_foreign_id(&mut self, column: impl Into<String>) -> &mut DropColumns {
        let column = column.into();
        self.drop_foreign([column.as_str()]);
        self.drop_column(column)
    }

    /// Drop a check constraint by its name.
    pub fn drop_check(&mut self, name: impl Into<String>) {
        self.commands.push(Command::DropCheck(name.into()));
    }

    /// Rename an index.
    pub fn rename_index(&mut self, from: impl Into<String>, to: impl Into<String>) {
        self.commands.push(Command::RenameIndex {
            from: from.into(),
            to: to.into(),
        });
    }
}

/// The conventional name of an index on `columns`: `{table}_{columns}_{suffix}`, lowercase, with
/// `.` and `-` replaced by `_`.
pub(crate) fn index_name(table: &str, columns: &[String], suffix: &str) -> String {
    format!("{table}_{}_{suffix}", columns.join("_"))
        .to_lowercase()
        .replace(['-', '.'], "_")
}

/// The `created_at` and `updated_at` columns from [`Blueprint::timestamps`].
#[derive(Debug)]
pub struct Timestamps<'b> {
    columns: &'b mut [ColumnDefinition],
}

impl Timestamps<'_> {
    /// The fractional digits of seconds both columns keep, such as 6 for microseconds.
    pub fn precision(&mut self, precision: u8) -> &mut Self {
        for column in &mut *self.columns {
            column.precision(precision);
        }
        self
    }
}

/// One column that a blueprint adds, or changes with [`Self::change`]. Its modifiers return it, so
/// they chain.
#[derive(Clone, Debug)]
pub struct ColumnDefinition {
    pub(crate) name: String,
    pub(crate) kind: Type,
    pub(crate) nullable: bool,
    pub(crate) value: Option<ColumnValue>,
    pub(crate) on_update_current: bool,
    pub(crate) comment: Option<String>,
    pub(crate) charset: Option<String>,
    pub(crate) collation: Option<String>,
    pub(crate) position: Option<Position>,
    pub(crate) invisible: bool,
    pub(crate) starting_value: Option<u64>,
    pub(crate) change: bool,
    pub(crate) using: Option<Expr>,
    pub(crate) instant: bool,
    pub(crate) lock: Option<Lock>,
    pub(crate) indexes: Vec<IndexKind>,
    pub(crate) foreign: Option<ForeignKeyDefinition>,
    /// A modifier that doesn't apply to the column's type, reported when the change runs.
    pub(crate) misuse: Option<String>,
}

/// What a column holds when an insert doesn't set it, or the expression that computes it. A column
/// has at most one.
#[derive(Clone, Debug)]
pub(crate) enum ColumnValue {
    Default(Expr),
    CurrentTimestamp,
    Stored(Expr),
    Virtual(Expr),
}

#[derive(Clone, Debug)]
pub(crate) enum Position {
    First,
    After(String),
}

impl ColumnDefinition {
    const fn new(name: String, kind: Type) -> Self {
        Self {
            name,
            kind,
            nullable: false,
            value: None,
            on_update_current: false,
            comment: None,
            charset: None,
            collation: None,
            position: None,
            invisible: false,
            starting_value: None,
            change: false,
            using: None,
            instant: false,
            lock: None,
            indexes: Vec::new(),
            foreign: None,
            misuse: None,
        }
    }

    fn misused(&mut self, modifier: &str) -> &mut Self {
        if self.misuse.is_none() {
            self.misuse = Some(format!(
                "`{modifier}` doesn't apply to the {} column `{}`",
                self.kind.name(),
                self.name
            ));
        }
        self
    }

    /// Allow NULL in the column.
    pub const fn nullable(&mut self) -> &mut Self {
        self.nullable = true;
        self
    }

    /// The value the column takes when an insert doesn't set it. A value, such as `0` or `"draft"`,
    /// becomes a literal, and an expression, such as `db::raw!("lower('ABC')")`, becomes an
    /// expression default.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// use laravel::db;
    ///
    /// tx.schema().create("flights", |table| {
    ///     table.string("status").default("scheduled");
    ///     table.integer("seats").default(180);
    ///     table.json("movies").default("[]");
    ///     table.string("code").default(db::raw!("lower('ABC')"));
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn default(&mut self, value: impl IntoExpr) -> &mut Self {
        self.value = Some(ColumnValue::Default(value.into_expr()));
        self
    }

    /// Default a date or time column to the current time when an insert doesn't set it.
    pub fn use_current(&mut self) -> &mut Self {
        if !self.kind.is_temporal() {
            return self.misused("use_current");
        }
        self.value = Some(ColumnValue::CurrentTimestamp);
        self
    }

    /// On MySQL and MariaDB, set a timestamp column to the current time whenever its row changes.
    pub fn use_current_on_update(&mut self) -> &mut Self {
        if !self.kind.is_temporal() {
            return self.misused("use_current_on_update");
        }
        self.on_update_current = true;
        self
    }

    /// Compute the column from `expr` and store it, such as `col("price") * col("quantity")`.
    pub fn stored_as(&mut self, expr: impl IntoExpr) -> &mut Self {
        self.value = Some(ColumnValue::Stored(expr.into_expr()));
        self
    }

    /// Compute the column from `expr` when it's read. PostgreSQL supports this from version 18.
    pub fn virtual_as(&mut self, expr: impl IntoExpr) -> &mut Self {
        self.value = Some(ColumnValue::Virtual(expr.into_expr()));
        self
    }

    /// Make an integer column unsigned on MySQL and MariaDB. Other databases have no unsigned integers.
    pub fn unsigned(&mut self) -> &mut Self {
        match &mut self.kind {
            Type::Integer { unsigned, .. } => *unsigned = true,
            _ => return self.misused("unsigned"),
        }
        self
    }

    /// Make an integer column auto-incrementing, which also makes it the primary key.
    pub fn auto_increment(&mut self) -> &mut Self {
        match &mut self.kind {
            Type::Integer { auto_increment, .. } => *auto_increment = true,
            _ => return self.misused("auto_increment"),
        }
        self
    }

    /// The first value of an auto-incrementing column, on PostgreSQL, MySQL, and MariaDB.
    pub const fn starting_value(&mut self, value: u64) -> &mut Self {
        self.starting_value = Some(value);
        self
    }

    /// The length of a `string`, `char`, or `binary` column.
    pub fn length(&mut self, length: u32) -> &mut Self {
        match &mut self.kind {
            Type::String(current) | Type::Char(current) => *current = length,
            Type::Binary { length: current, .. } => *current = Some(length),
            _ => return self.misused("length"),
        }
        self
    }

    /// On MySQL and MariaDB, store a binary column's whole [`length`](Self::length) in every row,
    /// as `binary`, such as 16 bytes for a UUID.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().create("devices", |table| {
    ///     table.binary("uuid").length(16).fixed();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn fixed(&mut self) -> &mut Self {
        match &mut self.kind {
            Type::Binary { fixed, .. } => *fixed = true,
            _ => return self.misused("fixed"),
        }
        self
    }

    /// The fractional digits of seconds a date-time, time, or timestamp column keeps, up to 6, or the
    /// bits of a float column's mantissa.
    pub fn precision(&mut self, digits: u8) -> &mut Self {
        match &mut self.kind {
            Type::DateTime { precision, .. } | Type::Time { precision, .. } | Type::Timestamp { precision, .. } => {
                *precision = digits;
            }
            Type::Float(precision) => *precision = digits,
            _ => return self.misused("precision"),
        }
        self
    }

    /// A comment on the column, on PostgreSQL, MySQL, and MariaDB.
    pub fn comment(&mut self, comment: impl Into<String>) -> &mut Self {
        self.comment = Some(comment.into());
        self
    }

    /// The MySQL and MariaDB character set of a text column.
    pub fn charset(&mut self, charset: impl Into<String>) -> &mut Self {
        self.charset = Some(charset.into());
        self
    }

    /// The collation of a text column, such as `utf8mb4_bin` on MySQL or `C` on PostgreSQL.
    pub fn collation(&mut self, collation: impl Into<String>) -> &mut Self {
        self.collation = Some(collation.into());
        self
    }

    /// On MySQL and MariaDB, place the column after `column`.
    pub fn after(&mut self, column: impl Into<String>) -> &mut Self {
        self.position = Some(Position::After(column.into()));
        self
    }

    /// On MySQL and MariaDB, place the column first.
    pub fn first(&mut self) -> &mut Self {
        self.position = Some(Position::First);
        self
    }

    /// On MySQL and MariaDB, add or change the column with `algorithm=instant`, which changes only
    /// the table's metadata, so the statement doesn't copy the table. The statement fails when the
    /// change can't run instantly, instead of copying the table. Other databases ignore this.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("users", |table| {
    ///     table.string("nickname").nullable().instant();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub const fn instant(&mut self) -> &mut Self {
        self.instant = true;
        self
    }

    /// On MySQL and MariaDB, the lowest level of [`Lock`] the statement that adds or changes the
    /// column may take. Other databases ignore this.
    pub const fn lock(&mut self, lock: Lock) -> &mut Self {
        self.lock = Some(lock);
        self
    }

    /// On MySQL and MariaDB, leave the column out of `select *`.
    pub const fn invisible(&mut self) -> &mut Self {
        self.invisible = true;
        self
    }

    /// Make this column the primary key.
    pub fn primary(&mut self) -> &mut Self {
        self.indexes.push(IndexKind::Primary);
        self
    }

    /// Add a unique index on this column.
    pub fn unique(&mut self) -> &mut Self {
        self.indexes.push(IndexKind::Unique);
        self
    }

    /// Add an index on this column. On a vector column, it's a vector index.
    pub fn index(&mut self) -> &mut Self {
        let kind = match self.kind {
            Type::Vector(_) => IndexKind::Vector,
            _ => IndexKind::Index,
        };
        self.indexes.push(kind);
        self
    }

    /// Add a full-text index on this column.
    pub fn full_text(&mut self) -> &mut Self {
        self.indexes.push(IndexKind::FullText);
        self
    }

    /// Add a spatial index on this column.
    pub fn spatial_index(&mut self) -> &mut Self {
        self.indexes.push(IndexKind::Spatial);
        self
    }

    /// Replace the existing column of this name with this definition, in [`Schema::alter`]. List
    /// every modifier the column keeps, because the definition replaces the old one whole. Indexes
    /// on the column stay.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("users", |table| {
    ///     table.string("name").length(50).nullable().change();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub const fn change(&mut self) -> &mut Self {
        self.change = true;
        self
    }

    /// On PostgreSQL, convert existing values with `expr` when [`Self::change`] changes the column's
    /// type, such as `db::raw!("birthday::date")`.
    pub fn using(&mut self, expr: impl IntoExpr) -> &mut Self {
        self.using = Some(expr.into_expr());
        self
    }

    /// Reference the `id` column of the table this column's name points to: `user_id` references
    /// `users`, and `author_id` references `authors`.
    pub fn constrained(&mut self) -> &mut ForeignKeyDefinition {
        let base = self.name.strip_suffix("_id").unwrap_or(&self.name);
        let table = base.plural();
        self.references(table)
    }

    /// Reference the `id` column of `table`.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().create("posts", |table| {
    ///     table.foreign_id("author_id").nullable().references("users").null_on_delete();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn references(&mut self, table: impl Into<String>) -> &mut ForeignKeyDefinition {
        let foreign = ForeignKeyDefinition::new(
            vec![self.name.clone()],
            TableName::parse(&table.into()),
            vec!["id".into()],
        );
        self.foreign.insert(foreign)
    }
}

/// A column type. Sizes and precisions are part of the type, so a modifier that sets one can't
/// apply to a type without it.
#[derive(Clone, Debug)]
pub(crate) enum Type {
    Char(u32),
    String(u32),
    Text(TextSize),
    Integer {
        size: IntegerSize,
        unsigned: bool,
        auto_increment: bool,
    },
    Float(u8),
    Double,
    Decimal {
        total: u8,
        places: u8,
    },
    Boolean,
    Enum(Vec<String>),
    Set(Vec<String>),
    Json,
    Jsonb,
    Date,
    DateTime {
        precision: u8,
        time_zone: bool,
    },
    Time {
        precision: u8,
        time_zone: bool,
    },
    Timestamp {
        precision: u8,
        time_zone: bool,
    },
    Year,
    Binary {
        length: Option<u32>,
        fixed: bool,
    },
    Uuid,
    Ulid,
    IpAddress,
    MacAddress,
    Geometry,
    Geography,
    Vector(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TextSize {
    Tiny,
    Text,
    Medium,
    Long,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IntegerSize {
    Tiny,
    Small,
    Medium,
    Integer,
    Big,
}

impl Type {
    const fn integer(size: IntegerSize) -> Self {
        Self::Integer {
            size,
            unsigned: false,
            auto_increment: false,
        }
    }

    const fn is_temporal(&self) -> bool {
        matches!(
            self,
            Self::DateTime { .. } | Self::Timestamp { .. } | Self::Time { .. } | Self::Date
        )
    }

    /// The type's name in messages.
    pub(crate) const fn name(&self) -> &'static str {
        match self {
            Self::Char(_) => "char",
            Self::String(_) => "string",
            Self::Text(_) => "text",
            Self::Integer { .. } => "integer",
            Self::Float(_) => "float",
            Self::Double => "double",
            Self::Decimal { .. } => "decimal",
            Self::Boolean => "boolean",
            Self::Enum(_) => "enumeration",
            Self::Set(_) => "set",
            Self::Json => "json",
            Self::Jsonb => "jsonb",
            Self::Date => "date",
            Self::DateTime { .. } => "date_time",
            Self::Time { .. } => "time",
            Self::Timestamp { .. } => "timestamp",
            Self::Year => "year",
            Self::Binary { .. } => "binary",
            Self::Uuid => "uuid",
            Self::Ulid => "ulid",
            Self::IpAddress => "ip_address",
            Self::MacAddress => "mac_address",
            Self::Geometry => "geometry",
            Self::Geography => "geography",
            Self::Vector(_) => "vector",
        }
    }
}

/// An index or a primary key from [`Blueprint`]'s index methods.
#[derive(Clone, Debug)]
pub struct IndexDefinition {
    pub(crate) kind: IndexKind,
    pub(crate) columns: Vec<String>,
    pub(crate) name: Option<String>,
    pub(crate) language: Option<String>,
    pub(crate) algorithm: Option<String>,
    pub(crate) online: bool,
    pub(crate) lock: Option<Lock>,
    pub(crate) condition: Option<Condition>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IndexKind {
    Primary,
    Unique,
    Index,
    FullText,
    Spatial,
    Vector,
}

impl IndexKind {
    /// The last word of the conventional name of an index of this kind.
    pub(crate) const fn suffix(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Unique => "unique",
            Self::Index => "index",
            Self::FullText => "fulltext",
            Self::Spatial => "spatialindex",
            Self::Vector => "vectorindex",
        }
    }
}

impl IndexDefinition {
    pub(crate) const fn new(kind: IndexKind, columns: Vec<String>) -> Self {
        Self {
            kind,
            columns,
            name: None,
            language: None,
            algorithm: None,
            online: false,
            lock: None,
            condition: None,
        }
    }

    /// Name the index, instead of `{table}_{columns}_{kind}`.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = Some(name.into());
        self
    }

    /// Index only the rows that match `condition`, a partial index. A unique index then refuses a
    /// second matching row with the same value, and ignores the rest, such as soft-deleted ones.
    /// PostgreSQL and SQLite support partial indexes. MySQL and MariaDB don't.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// use laravel::db::col;
    ///
    /// tx.schema().alter("posts", |table| {
    ///     table.unique("slug").filter(col("deleted_at").is_null());
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn filter(&mut self, condition: impl Into<Condition>) -> &mut Self {
        self.condition = Some(condition.into());
        self
    }

    /// The PostgreSQL text search configuration of a full-text index, `english` unless you set
    /// one. Use the same one in [`Search::language`](crate::db::Search::language), so searches use
    /// the index.
    pub fn language(&mut self, language: impl Into<String>) -> &mut Self {
        self.language = Some(language.into());
        self
    }

    /// The index method of an [`index`](Blueprint::index), such as `gin` for a PostgreSQL `jsonb`
    /// column or `hash` on MySQL and MariaDB. SQLite has one method and ignores this.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("products", |table| {
    ///     table.index("attributes").algorithm("gin");
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn algorithm(&mut self, algorithm: impl Into<String>) -> &mut Self {
        self.algorithm = Some(algorithm.into());
        self
    }

    /// On PostgreSQL, build the index `concurrently`, so writes to the table continue while it
    /// builds. PostgreSQL can't build an index concurrently in a transaction, so run the change on a
    /// connection, such as in a migration that takes `&AnyConnection`. Other databases ignore this.
    ///
    /// ```no_run
    /// # async fn example(db: &laravel::db::AnyConnection) -> laravel::Result<()> {
    /// db.schema().alter("users", |table| {
    ///     table.index("email").online();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub const fn online(&mut self) -> &mut Self {
        self.online = true;
        self
    }

    /// On MySQL and MariaDB, the lowest level of [`Lock`] the statement that adds the index may
    /// take. Other databases ignore this.
    ///
    /// ```no_run
    /// # async fn example(db: &laravel::db::AnyConnection) -> laravel::Result<()> {
    /// use laravel::db::schema::Lock;
    ///
    /// db.schema().alter("users", |table| {
    ///     table.index("last_seen_at").lock(Lock::None);
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub const fn lock(&mut self, lock: Lock) -> &mut Self {
        self.lock = Some(lock);
        self
    }
}

/// The columns of a foreign key from [`Blueprint::foreign`], until
/// [`references`](Self::references) names what they reference.
#[derive(Debug)]
#[must_use = "a foreign key needs `references` to name the table it references"]
pub struct ForeignColumns<'b> {
    blueprint: &'b mut Blueprint,
    columns: Vec<String>,
}

impl<'b> ForeignColumns<'b> {
    /// Reference `columns` of `table`.
    pub fn references(self, table: impl Into<String>, columns: impl IntoColumns) -> &'b mut ForeignKeyDefinition {
        let foreign = ForeignKeyDefinition::new(self.columns, TableName::parse(&table.into()), columns.into_columns());
        self.blueprint.commands.push(Command::Foreign(foreign));
        match self.blueprint.commands.last_mut() {
            Some(Command::Foreign(foreign)) => foreign,
            _ => unreachable!("a foreign key was just added"),
        }
    }
}

/// A foreign key, named `{table}_{columns}_foreign` unless you name it. Its methods choose what
/// happens to a row when the row it references is deleted or its key changes.
#[derive(Clone, Debug)]
pub struct ForeignKeyDefinition {
    pub(crate) columns: Vec<String>,
    pub(crate) table: TableName,
    pub(crate) references: Vec<String>,
    pub(crate) name: Option<String>,
    pub(crate) on_delete: Option<ReferentialAction>,
    pub(crate) on_update: Option<ReferentialAction>,
    pub(crate) deferral: Option<Deferral>,
    pub(crate) lock: Option<Lock>,
}

/// The columns that [`Blueprint::drop_column`] drops.
#[derive(Clone, Debug)]
pub struct DropColumns {
    pub(crate) columns: Vec<String>,
    pub(crate) instant: bool,
    pub(crate) lock: Option<Lock>,
}

impl DropColumns {
    /// On MySQL and MariaDB, drop the columns with `algorithm=instant`, without copying the table.
    /// Other databases ignore this.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("users", |table| {
    ///     table.drop_column("legacy_flags").instant();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub const fn instant(&mut self) -> &mut Self {
        self.instant = true;
        self
    }

    /// On MySQL and MariaDB, the lowest level of [`Lock`] the statement that drops the columns may
    /// take. Other databases ignore this.
    pub const fn lock(&mut self, lock: Lock) -> &mut Self {
        self.lock = Some(lock);
        self
    }
}

/// How much of a table a MySQL or MariaDB schema change may lock while it runs. The database picks
/// the least locking it can unless you ask for one, and fails the statement when the change needs
/// more than you asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lock {
    /// Reads and writes continue: `lock=none`.
    None,
    /// Reads continue, and writes wait: `lock=shared`.
    Shared,
    /// Reads and writes wait: `lock=exclusive`.
    Exclusive,
}

impl Lock {
    pub(crate) const fn sql(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Shared => "shared",
            Self::Exclusive => "exclusive",
        }
    }
}

/// When a deferrable foreign key checks its references.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Deferral {
    /// On each statement, unless the transaction runs `set constraints all deferred`.
    Deferrable,
    /// When the transaction commits.
    InitiallyDeferred,
}

/// What a foreign key does to a row when the row it references is deleted or its key changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReferentialAction {
    /// Delete the row, or change its key to match.
    Cascade,
    /// Refuse the change.
    Restrict,
    /// Set the row's key to NULL.
    SetNull,
    /// Set the row's key to its default.
    SetDefault,
    /// Refuse the change when the statement ends, unless something restores the reference.
    NoAction,
}

impl ReferentialAction {
    pub(crate) const fn sql(self) -> &'static str {
        match self {
            Self::Cascade => "cascade",
            Self::Restrict => "restrict",
            Self::SetNull => "set null",
            Self::SetDefault => "set default",
            Self::NoAction => "no action",
        }
    }

    /// Parse the action as a database reports it: a name such as `SET NULL`, or one of
    /// PostgreSQL's single-letter codes.
    pub(crate) fn parse(action: &str) -> Option<Self> {
        Some(match action.to_ascii_lowercase().as_str() {
            "cascade" | "c" => Self::Cascade,
            "restrict" | "r" => Self::Restrict,
            "set null" | "n" => Self::SetNull,
            "set default" | "d" => Self::SetDefault,
            "no action" | "a" => Self::NoAction,
            _ => return None,
        })
    }
}

impl ForeignKeyDefinition {
    const fn new(columns: Vec<String>, table: TableName, references: Vec<String>) -> Self {
        Self {
            columns,
            table,
            references,
            name: None,
            on_delete: None,
            on_update: None,
            deferral: None,
            lock: None,
        }
    }

    /// Name the constraint.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = Some(name.into());
        self
    }

    /// Reference `column` instead of `id`.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().create("posts", |table| {
    ///     table.foreign_uuid("author_uuid").references("users").column("uuid");
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn column(&mut self, column: impl Into<String>) -> &mut Self {
        self.references = vec![column.into()];
        self
    }

    /// What happens to this row when the row it references is deleted, such as
    /// [`ReferentialAction::SetDefault`]. The methods below name the common actions.
    pub const fn on_delete(&mut self, action: ReferentialAction) -> &mut Self {
        self.on_delete = Some(action);
        self
    }

    /// What happens to this row when the key it references changes.
    pub const fn on_update(&mut self, action: ReferentialAction) -> &mut Self {
        self.on_update = Some(action);
        self
    }

    /// Delete this row when the row it references is deleted.
    pub const fn cascade_on_delete(&mut self) -> &mut Self {
        self.on_delete(ReferentialAction::Cascade)
    }

    /// Refuse to delete a row this row references.
    pub const fn restrict_on_delete(&mut self) -> &mut Self {
        self.on_delete(ReferentialAction::Restrict)
    }

    /// Set the key to NULL when the row it references is deleted.
    pub const fn null_on_delete(&mut self) -> &mut Self {
        self.on_delete(ReferentialAction::SetNull)
    }

    /// Refuse to delete a referenced row, checked at the end of the statement.
    pub const fn no_action_on_delete(&mut self) -> &mut Self {
        self.on_delete(ReferentialAction::NoAction)
    }

    /// Change the key when the key it references changes.
    pub const fn cascade_on_update(&mut self) -> &mut Self {
        self.on_update(ReferentialAction::Cascade)
    }

    /// Refuse to change a key this row references.
    pub const fn restrict_on_update(&mut self) -> &mut Self {
        self.on_update(ReferentialAction::Restrict)
    }

    /// Set the key to NULL when the key it references changes.
    pub const fn null_on_update(&mut self) -> &mut Self {
        self.on_update(ReferentialAction::SetNull)
    }

    /// Refuse to change a referenced key, checked at the end of the statement.
    pub const fn no_action_on_update(&mut self) -> &mut Self {
        self.on_update(ReferentialAction::NoAction)
    }

    /// Let a transaction defer this key's checks to its commit, as
    /// [`without_foreign_key_constraints`](super::Schema::without_foreign_key_constraints) does on
    /// PostgreSQL. PostgreSQL and SQLite support deferred checks. MySQL and MariaDB ignore this.
    pub const fn deferrable(&mut self) -> &mut Self {
        self.deferral = Some(Deferral::Deferrable);
        self
    }

    /// Check this key's references when the transaction commits, so a transaction can insert rows
    /// in any order. PostgreSQL and SQLite support deferred checks. MySQL and MariaDB ignore this.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::AnyTransaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("employees", |table| {
    ///     table.foreign_id("manager_id").references("employees").initially_deferred();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub const fn initially_deferred(&mut self) -> &mut Self {
        self.deferral = Some(Deferral::InitiallyDeferred);
        self
    }

    /// On MySQL and MariaDB, the lowest level of [`Lock`] the statement that adds the foreign key
    /// may take. Other databases ignore this.
    pub const fn lock(&mut self, lock: Lock) -> &mut Self {
        self.lock = Some(lock);
        self
    }
}

/// One column name or several: a string, or an array, slice, or `Vec` of them.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't name columns",
    label = "expected a column name or a list of them",
    note = "pass a name such as `\"email\"`, or a list such as `[\"user_id\", \"created_at\"]`"
)]
pub trait IntoColumns {
    /// Return the column names.
    fn into_columns(self) -> Vec<String>;
}

impl IntoColumns for &str {
    fn into_columns(self) -> Vec<String> {
        vec![self.to_owned()]
    }
}

impl IntoColumns for String {
    fn into_columns(self) -> Vec<String> {
        vec![self]
    }
}

impl<T: Into<String>, const N: usize> IntoColumns for [T; N] {
    fn into_columns(self) -> Vec<String> {
        self.into_iter().map(Into::into).collect()
    }
}

impl<T: Into<String>> IntoColumns for Vec<T> {
    fn into_columns(self) -> Vec<String> {
        self.into_iter().map(Into::into).collect()
    }
}

impl<T: AsRef<str>> IntoColumns for &[T] {
    fn into_columns(self) -> Vec<String> {
        self.iter().map(|name| name.as_ref().to_owned()).collect()
    }
}

impl<T: AsRef<str>, const N: usize> IntoColumns for &[T; N] {
    fn into_columns(self) -> Vec<String> {
        self.as_slice().into_columns()
    }
}

impl<T: AsRef<str>> IntoColumns for &Vec<T> {
    fn into_columns(self) -> Vec<String> {
        self.as_slice().into_columns()
    }
}

/// An index to drop or find: a string is its name, and an array or `Vec` lists its columns, which
/// name it by convention, as `{table}_{columns}_{kind}`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't name an index",
    label = "expected an index name or a list of its columns",
    note = "pass a name such as `\"users_email_unique\"`, or the columns such as `[\"email\"]`"
)]
pub trait IntoIndexName {
    #[doc(hidden)]
    fn into_index(self) -> IndexRef;
}

/// An index named directly or by its columns.
#[doc(hidden)]
#[derive(Debug)]
pub enum IndexRef {
    Name(String),
    Columns(Vec<String>),
}

impl IndexRef {
    /// The index's name, by convention `{table}_{columns}_{suffix}` when it's named by its columns.
    pub(crate) fn name(self, table: &str, suffix: &str) -> String {
        match self {
            Self::Name(name) => name,
            Self::Columns(columns) => index_name(table, &columns, suffix),
        }
    }
}

impl IntoIndexName for &str {
    fn into_index(self) -> IndexRef {
        IndexRef::Name(self.to_owned())
    }
}

impl IntoIndexName for String {
    fn into_index(self) -> IndexRef {
        IndexRef::Name(self)
    }
}

impl<T: Into<String>, const N: usize> IntoIndexName for [T; N] {
    fn into_index(self) -> IndexRef {
        IndexRef::Columns(self.into_columns())
    }
}

impl<T: Into<String>> IntoIndexName for Vec<T> {
    fn into_index(self) -> IndexRef {
        IndexRef::Columns(self.into_columns())
    }
}

impl<T: AsRef<str>> IntoIndexName for &[T] {
    fn into_index(self) -> IndexRef {
        IndexRef::Columns(self.into_columns())
    }
}

impl<T: AsRef<str>, const N: usize> IntoIndexName for &[T; N] {
    fn into_index(self) -> IndexRef {
        IndexRef::Columns(self.into_columns())
    }
}

impl<T: AsRef<str>> IntoIndexName for &Vec<T> {
    fn into_index(self) -> IndexRef {
        IndexRef::Columns(self.into_columns())
    }
}
