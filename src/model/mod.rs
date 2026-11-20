//! Models: structs that are rows of a table, with typed columns and queries.
//!
//! Most of an application's work is reading and writing rows, such as users and their posts.
//! [`#[model]`](model) makes a struct the model of a table. The struct gets a typed [`Column`]
//! constant per field, queries that return the struct, creates and updates whose values the
//! compiler checks against the columns' types, and relations that load related models.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! use laravel::model::model;
//! use laravel::time::Timestamp;
//!
//! #[model]
//! pub struct User {
//!     pub id: i64,
//!     pub name: String,
//!     pub email: String,
//!     pub votes: i64,
//!     pub created_at: Timestamp,
//!     pub updated_at: Timestamp,
//! }
//!
//! let popular: Vec<User> = User::query()
//!     .filter(User::votes.gt(100) & User::email.ends_with("@laravel.com"))
//!     .order_by(User::name)
//!     .get()
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! The [models guide](https://github.com/laravel/rust-framework/blob/1.x/docs/models.md) covers
//! declaring, querying, and writing models, and the
//! [relationships guide](https://github.com/laravel/rust-framework/blob/1.x/docs/model-relationships.md)
//! covers relations.

mod aggregate;
mod column;
mod create;
pub(crate) mod embed;
mod factory;
mod faker;
mod join_row;
mod lifecycle;
mod loaded;
mod many_to_many;
mod morph;
mod query;
mod queued;
mod relation;
mod route;
mod update;
mod users;
mod write;

use std::any::{Any, TypeId};
use std::fmt;
use std::hash::Hash;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::db::{Decode, FromRow, IntoExpr, Value, Values};
use crate::time::{RoundMode, Timestamp, TimestampRound, Unit};

pub use self::aggregate::{Numeric, Ordered, RelationCount};
#[doc(hidden)]
pub use self::column::{__Text, QueryTable};
pub use self::column::{Column, ComparableTo};
#[doc(hidden)]
pub use self::create::{__Related, __create_many, __require_columns, CreateBuilder, Parent};
pub use self::create::{CreateMany, IntoCreate, IntoParent, IntoRow, Replica};
#[doc(hidden)]
pub use self::embed::{
    __Embed, __Embedded, __concat_fields, __prefixed_bytes, __prefixed_len, __prefixed_names, ColumnsOf,
};
pub(crate) use self::factory::Factories;
#[doc(hidden)]
pub use self::factory::{__for_morph, Children, MorphShared, ParentQuery, Scope, Shared};
pub use self::factory::{ChildrenQuery, Factory, ForMorph, ForParent, IntoChildren, IntoModels, Many};
pub use self::faker::{FakeInteger, Faker, Unique};
pub use self::join_row::{IntoJoinValue, JoinRow, JoinValues, Joined, JoinedQuery};
#[doc(hidden)]
pub use self::join_row::{JoinColumn, JoinItem};
#[doc(hidden)]
pub use self::lifecycle::Events as __Events;
pub use self::lifecycle::{Change, Changes, Created, Deleted, Draft, Hooks, Updated, without_events};
pub(crate) use self::lifecycle::{Creates, Entries};
pub use self::loaded::{
    BelongsTo, BelongsToMany, HasMany, HasManyThrough, HasOne, HasOneThrough, MorphMany, MorphOne, MorphToMany,
    MorphedByMany,
};
#[doc(hidden)]
pub use self::loaded::{RelationKeys, SerdeRename, Slot};
#[doc(hidden)]
pub use self::many_to_many::JoinRows;
pub use self::many_to_many::{IntoKeys, ManyToMany, SyncChanges};
#[doc(hidden)]
pub use self::morph::{
    __MorphVariant, __Variant, __distinct_morphs, __find, __key, __morph_pair, IsMorphQuery, JoinMorphField,
    JoinMorphPath, MorphField, MorphPair, MorphParent, MorphSlot, MorphToRelation, Variant,
};
pub use self::morph::{
    IntoMorph, IntoMorphParent, JoinMorphColumns, Morph, MorphEager, MorphKey, MorphOf, MorphQuery, MorphRelation,
    MorphTo, MorphType,
};
#[doc(hidden)]
pub use self::query::{__Connection, __is, __query};
#[doc(hidden)]
pub use self::queued::__RowIsGone;
#[doc(hidden)]
pub use self::relation::__Counts;
pub(crate) use self::relation::Loader;
#[doc(hidden)]
pub use self::relation::{
    __BelongsTo, __Has, __HasMany, __PicksOrOwns, __Reaches, __ReachesRows, __RelationMethod, __hop, __load,
    __method_id, AnyRelation, Definition, Hop, Inverse, JoinMorph, JoinTable, OfMany,
};
pub use self::relation::{
    Eager, ForeignKey, IntoAggregate, IntoCount, IntoEager, IntoHas, ModelList, Relation, RelationQuery,
};
#[doc(hidden)]
pub use self::route::{
    __RouteScope, __Side, __bind, __find_by_route_key, __find_in_route, __route_field, __scope_owned, __scope_through,
};
#[doc(hidden)]
pub use self::update::{__update_values, MassUpdateBuilder, UpdateBuilder, Updates};
pub use self::users::Users;
#[doc(hidden)]
pub use self::write::{
    __delete, __destroy, __first_or_create, __fresh, __insert, __refresh, __update_or_create, __upsert, Assignments,
    Decrement, Increment, Null,
};
pub use self::write::{Columns, Fill, FillValue, FindOrCreate, FoundOrCreated, UpdateValue};
#[doc(hidden)]
pub use self::write::{FillRef, FillTarget};
pub use crate::__model_joined as joined;
/// Fill a model's columns from a struct's fields of the same names, for a create's or an update's
/// `fill`, and `..input` in [`create!`] and [`update!`].
///
/// `#[fills(User)]` names the model. It may also name a [`JoinRow`], such as `#[fills(Membership)]`,
/// whose values `..input` fills in [`joined!`] and `fill` fills on its values builder. Each field fills the model's column of the same name, or the
/// one that `#[fill(column = "..")]` names. A field marked `#[fill(skip)]` fills no column. A
/// field with no such column, or with a type that can't fill the column, is a compile error. A
/// `String` or [`Password`](crate::hash::Password) field fills a
/// [`PasswordHash`](crate::hash::PasswordHash) column with its hash. A
/// [`Sometimes`](crate::validation::Sometimes) field fills its column only when the request sent the field.
///
/// A reference to the struct fills the same columns with clones of the fields, so the struct stays
/// usable, as in `..&input`. It implements `Fill` when the struct is `Sync` and every filled field is
/// `Clone`.
///
/// ```no_run
/// # use laravel::model::model;
/// # use laravel::hash::PasswordHash;
/// # #[model] pub struct User { pub id: i64, pub name: String, pub email: String, #[serde(skip)] pub password: PasswordHash }
/// #[laravel::form(fills = User)]
/// pub struct Register {
///     #[validate(required, max_length = 255)]
///     pub name: String,
///     #[validate(required, email)]
///     #[fill(column = "email")]
///     pub address: String,
///     #[validate(required, min_length = 8)]
///     pub password: String,
///     #[fill(skip)]
///     pub newsletter: bool,
/// }
/// ```
///
/// ```compile_fail
/// # use laravel::model::{Fill, model};
/// # #[model] pub struct User { pub id: i64, pub name: String }
/// #[derive(Fill)]
/// #[fills(User)]
/// pub struct Rename {
///     pub nickname: String,
/// }
/// ```
pub use laravel_rust_macros::Fill;
/// Create models with struct syntax. It returns the model's create builder, so `.quietly()`
/// chains, and awaiting it inserts the row and returns the model.
///
/// ```no_run
/// # use laravel::model::{BelongsTo, Fill, HasMany, model};
/// # #[model] pub struct User { pub id: i64, pub name: String, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub title: String, pub body: Option<String>, #[belongs_to] pub user: BelongsTo<User> }
/// # #[derive(Fill)] #[fills(Post)] pub struct NewPost { pub title: String }
/// # async fn example(user: User, input: NewPost, other: NewPost, body: String) -> laravel::Result<()> {
/// use laravel::model::create;
///
/// let post = create!(Post { title: "Hello", body, user: &user }).await?;
/// let post = create!(Post { user: &user, ..input }).await?;
/// let post = create!(user.posts() { ..other }).quietly().await?;
/// let posts = create!([user.posts() { title: "One" }, user.posts() { title: "Two" }]).await?;
/// let user = create!(User { name: "Taylor", posts: [Post { title: "One" }] }).await?;
/// let post = create!(Post { title: "Hi", user: User { name: "Abigail" } }).await?;
/// # Ok(()) }
/// ```
///
/// | Syntax | Builder call |
/// | --- | --- |
/// | `Post { .. }` | `Post::create()` |
/// | `user.posts() { .. }` | `user.posts().create()`, which sets the foreign key, or attaches through a join table |
/// | `title: "Hello"` | `.title("Hello")` |
/// | `body` | `.body(body)` |
/// | `user: &user` | `.user(&user)`, which sets `user_id` |
/// | `..input` | `.fill(input)`, before the other fields, so they replace its values |
/// | `..&input` | `.fill(&input)`, which clones the filled fields and leaves `input` usable |
/// | `title, ..`, with a bare `..` last | `.title(title)`, without the compile-time check for required columns |
/// | `posts: [Post { .. }, ..]` | `.posts([..])`, which creates the posts after the user |
/// | `user: User { .. }` | `.user(..)`, which creates the user before the post |
/// | `[Post { .. }, ..]` | [`CreateMany`], which returns a `Vec` |
///
/// A create with related models runs in one transaction, and so does a list. Inside a
/// transaction, it runs in a savepoint. To give a field the value of a struct literal, put the
/// value in parentheses.
///
/// Leaving out a required column is a compile error, such as
/// ``can't create a `Post` without `user` (or `user_id`) and `title` ``. If the model has `hooks`,
/// the create goes through a relationship, or the fields end with `..input` or a bare `..`, the
/// check runs when you await the create instead. The create then fails before it inserts the row.
///
/// ```compile_fail,E0080
/// # use laravel::model::{BelongsTo, create, model};
/// # #[model] pub struct User { pub id: i64 }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub title: String, pub body: Option<String>, #[belongs_to] pub user: BelongsTo<User> }
/// # async fn example() -> laravel::Result<()> {
/// let post = create!(Post { body: "No title" }).await?;
/// # Ok(()) }
/// ```
pub use laravel_rust_macros::create;

/// Make a unit struct the factory of a model: the model's default row, for tests and seeders.
///
/// The struct's `definition` returns the row, usually as a [`create!`] literal, and its other
/// methods are states. `#[factory(User)]` adds `User::factory()`, which returns the factory:
///
/// ```no_run
/// use laravel::model::{Faker, IntoCreate, create, factory, model};
/// use laravel::time::Timestamp;
///
/// #[model]
/// pub struct User {
///     pub id: i64,
///     pub name: String,
///     pub email: String,
///     pub email_verified_at: Option<Timestamp>,
/// }
///
/// #[factory(User)]
/// pub struct UserFactory;
///
/// impl UserFactory {
///     fn definition(fake: &mut Faker) -> impl IntoCreate<User> {
///         create!(User { name: fake.name(), email: fake.unique().email(), email_verified_at: laravel::now() })
///     }
///
///     pub fn unverified(self) -> Self {
///         self.state(|user, _| user.email_verified_at(None::<Timestamp>))
///     }
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// let user = User::factory().create().await?;
/// let users = User::factory().unverified().count(3).create().await?;
/// let taylor = create!(User::factory() { name: "Taylor" }).await?;
/// # Ok(()) }
/// ```
///
/// The macro gives the struct [`Factory`]'s methods: `state`, `has`, `for_`, `recycle`,
/// `after_creating`, `count`, and `create`. It implements [`IntoParent`], so a definition may give
/// a `#[belongs_to]` field another factory, as in `user: User::factory()`, [`ForParent`], so
/// `for_` takes it, and [`IntoChildren`], so `has` takes it.
///
/// The compiler checks a factory's relations. `has` takes only factories of the relation's model:
///
/// ```compile_fail
/// # use laravel::model::{Faker, HasMany, IntoCreate, create, factory, model};
/// # #[model] pub struct User { pub id: i64, pub name: String, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
/// # #[model] pub struct Tag { pub id: i64, pub name: String }
/// # #[factory(User)] pub struct UserFactory;
/// # impl UserFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<User> { create!(User { name: fake.name() }) } }
/// # #[factory(Tag)] pub struct TagFactory;
/// # impl TagFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<Tag> { create!(Tag { name: fake.word() }) } }
/// User::factory().has(User::posts, Tag::factory());
/// ```
///
/// `for_` takes only a `#[belongs_to]` relation:
///
/// ```compile_fail
/// # use laravel::model::{Faker, BelongsTo, HasMany, IntoCreate, create, factory, model};
/// # #[model] pub struct Post { pub id: i64, pub title: String, #[has_many] pub comments: HasMany<Comment> }
/// # #[model] pub struct Comment { pub id: i64, pub post_id: i64, #[belongs_to] pub post: BelongsTo<Post> }
/// # #[factory(Post)] pub struct PostFactory;
/// # impl PostFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<Post> { create!(Post { title: fake.sentence() }) } }
/// # #[factory(Comment)] pub struct CommentFactory;
/// # impl CommentFactory { fn definition(_: &mut Faker) -> impl IntoCreate<Comment> { create!(Comment { post: Post::factory() }) } }
/// Post::factory().for_(Post::comments, Comment::factory());
/// ```
///
/// It takes a model or a factory, not a create, which would make one model for every `create`:
///
/// ```compile_fail
/// # use laravel::model::{Faker, BelongsTo, IntoCreate, create, factory, model};
/// # #[model] pub struct User { pub id: i64, pub name: String }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, #[belongs_to] pub user: BelongsTo<User> }
/// # #[factory(User)] pub struct UserFactory;
/// # impl UserFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<User> { create!(User { name: fake.name() }) } }
/// # #[factory(Post)] pub struct PostFactory;
/// # impl PostFactory { fn definition(_: &mut Faker) -> impl IntoCreate<Post> { create!(Post { user: User::factory() }) } }
/// Post::factory().for_(Post::user, create!(User { name: "Taylor" }));
/// ```
///
/// Through a `#[has_one]` relation, `has` takes one factory, not `count` of one:
///
/// ```compile_fail
/// # use laravel::model::{Faker, BelongsTo, HasOne, IntoCreate, create, factory, model};
/// # #[model] pub struct User { pub id: i64, pub name: String, #[has_one] pub profile: HasOne<Option<Profile>> }
/// # #[model] pub struct Profile { pub id: i64, pub user_id: i64, pub bio: String }
/// # #[factory(User)] pub struct UserFactory;
/// # impl UserFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<User> { create!(User { name: fake.name() }) } }
/// # #[factory(Profile)] pub struct ProfileFactory;
/// # impl ProfileFactory { fn definition(fake: &mut Faker) -> impl IntoCreate<Profile> { create!(Profile { bio: fake.sentence(), user_id: 1 }) } }
/// User::factory().has(User::profile, Profile::factory().count(2));
/// ```
///
/// These checks read the related model's path as written. `#[model]` treats two paths as one
/// model when one ends with the other, so `User` and `crate::models::User` are the same. When a
/// model relates to two different models with one name, such as `Account` and
/// `billing::Account`, write both paths in full, as `auth::Account` and `billing::Account`.
/// Otherwise `for_` and `has` through the second relation fail to compile.
///
/// A definition sets every column without a default, as any [`create!`] does:
///
/// ```compile_fail
/// # use laravel::model::{Faker, IntoCreate, create, factory, model};
/// # #[model] pub struct User { pub id: i64, pub name: String, pub email: String }
/// #[factory(User)]
/// pub struct UserFactory;
///
/// impl UserFactory {
///     fn definition(fake: &mut Faker) -> impl IntoCreate<User> {
///         create!(User { name: fake.name() })
///     }
/// }
/// ```
///
/// A factory runs inside the application, which holds the values that [`Faker::unique`] gave out
/// and the hash of each password that the factory's definitions and states set. Every user that
/// sets `password: "password"` shares one hash.
pub use laravel_rust_macros::factory;
/// Make a struct of a join table's columns a [`JoinRow`]. Like [`#[model]`](model), it derives
/// `Clone`, `Debug`, and serde's `Serialize`.
pub use laravel_rust_macros::join_row;
/// Make a struct a model: a row of a table, with a typed column per field.
///
/// ```no_run
/// use laravel::model::model;
/// use laravel::time::Timestamp;
/// use uuid::Uuid;
///
/// #[model(table = "people", connection = "reporting", route_key = "slug")]
/// pub struct Person {
///     #[key]
///     pub uuid: Uuid,
///     pub slug: String,
///     #[column("is_admin")]
///     pub admin: bool,
///     #[default]
///     pub votes: i64,
///     pub created_at: Timestamp,
///     pub updated_at: Timestamp,
/// }
/// ```
///
/// | Option or attribute | Meaning |
/// | --- | --- |
/// | `table = ".."` | The table. By default, the plural of the struct's name in snake case, so `BlogPost` is `blog_posts` |
/// | `connection = ".."` | The connection queries run on, instead of the default connection |
/// | `route_key = ".."` | The field that route model binding finds the model by, instead of the key. A route's `{post:slug}` names another for that route |
/// | `hooks` | You implement [`Hooks`] for the model. Without it, the macro implements the defaults |
/// | `#[key]` | The key field, instead of `id` |
/// | `#[column("..")]` | The field's column, instead of the field's name |
/// | `#[default]` | The database supplies the column's value when an insert leaves it out |
/// | `#[embed]` | A [`db::Embed`](crate::db::Embed) field, a column per field of its struct, named after the field, as `total_amount` for `total`. Takes `prefix = ".."` |
/// | `#[belongs_to]` | A [`BelongsTo`] field. Takes `foreign_key` and `owner_key` |
/// | `#[has_one]`, `#[has_many]` | A [`HasOne`] or [`HasMany`] field. Takes `foreign_key` and `local_key`. `#[has_one]` also takes one of `latest_of_many`, `oldest_of_many`, and `of_many` |
/// | `#[belongs_to_many]` | A [`BelongsToMany`] field. Takes `table`, `parent_column`, and `related_column` |
/// | `#[has_one_through(A::first, B::second)]`, `#[has_many_through(..)]` | A [`HasOneThrough`] or [`HasManyThrough`] field, which reaches its rows through the model's relation `first` and the intermediate model's relation `second`. `#[has_one_through]` takes `latest_of_many`, `oldest_of_many`, and `of_many` |
///
/// `latest_of_many` and `oldest_of_many` make a relation that holds one model hold the related
/// row with the largest or smallest key, or the largest or smallest value of the column they
/// name, as in `latest_of_many = Order::placed_at`. `of_many(Order::price, max)` names the column
/// and `max` or `min`. Ties go to the larger or smaller key, and rows whose column is `NULL`
/// aren't picked. A condition on such a relation, in `has_where` or an eager load's `query`,
/// applies to the row it picked.
///
/// Every relation attribute but `#[morph_to]` takes `filter`, a condition that every related row
/// meets, as in `#[has_many(filter = !Post::published_at.is_null())]`. The relation's query,
/// `with`, `with_count`, `has`, `has_where`, `doesnt_have_where`, nested route bindings, and
/// through relations that name it read only the rows that meet it, and `latest_of_many` picks
/// among them. A `#[belongs_to_many]` filter may name its join row's columns. A create through
/// the relation sets the columns that the filter compares with `eq`, and a `#[belongs_to_many]`
/// relation's `attach`, `sync`, and `toggle` set them on the join rows they insert. Its
/// `detach`, `sync`, `toggle`, and `update_join_row` touch only the join rows of related models
/// that meet the filter.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::model::{HasMany, create, model};
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
///     #[has_many(filter = Comment::approved.eq(true))]
///     pub approved_comments: HasMany<Comment>,
/// }
///
/// #[model]
/// pub struct Comment {
///     pub id: i64,
///     pub post_id: i64,
///     pub body: String,
///     pub approved: bool,
/// }
///
/// let post = Post::query().with(Post::approved_comments).find_or_fail(1).await?;
/// assert!(post.approved_comments.iter().all(|comment| comment.approved));
///
/// let comment = create!(post.approved_comments() { body: "Thanks!" }).await?;
/// assert!(comment.approved);
/// # Ok(()) }
/// ```
///
/// A relation field isn't a column. Rows read from the database leave it unloaded, and `update`
/// doesn't write it. For each relation field, the macro adds a method of the same name that
/// starts a query of the related rows, such as `user.posts()`, and that names the relation as
/// a value, such as `User::posts` in `with`. A loaded relation serializes under the field's
/// name, such as `posts`, and a `with_count` count under the name with `_count` added, such as
/// `posts_count`. An unloaded relation is left out. When the struct derives `Deserialize`, it
/// reads both keys back, so the model has the same relations loaded and counted.
///
/// The macro derives `Clone`, `Debug`, and serde's `Serialize`, so the struct doesn't derive them
/// itself. Every column serializes, so mark the ones that must stay on the server
/// `#[serde(skip)]`. Derive `Deserialize` when you read the model back, such as from a cache.
///
/// The macro implements [`Model`], [`Hooks`] unless the model has `hooks`, [`FromRow`], and
/// [`RouteModel`](crate::routing::RouteModel), and a handler can take the model as an argument.
/// It adds a [`Column`] constant per field, such as `Person::slug`, and the methods `query`,
/// `all`, `find`, `find_or_fail`, `find_many`, `first_where`, `create`, `destroy`,
/// `first_or_create`, `update_or_create`, `upsert`, `update`, `increment`, `decrement`, `delete`,
/// `delete_quietly`, `fresh`, `refresh`, `is`, `is_not`, `without_relations`, `replicate`, and
/// `load`. A field can't take one of those names, or `fill` or `quietly`, which the builders below
/// have. Give it
/// another name, and keep the column's name with `#[column("..")]`.
///
/// `create` returns a create builder, such as `PersonCreate`, and `update` returns an update
/// builder, such as `PersonUpdate`. Each has a setter per column, named after the field, and a
/// setter per `#[belongs_to]` relation that takes the related model. A create builder also has a
/// setter per `#[has_one]`, `#[has_many]`, and `#[belongs_to_many]` relation that takes create
/// builders of the related model, which it creates after the row. [`create!`] and [`update!`]
/// build them from struct syntax.
///
/// `created_at` and `updated_at` fields of type `Timestamp` or `Option<Timestamp>` hold the times
/// that creates and updates set. The times come from [`laravel::now`](crate::now), so time travel in
/// a test moves them, and they're whole seconds, the precision of the columns that `timestamps()`
/// defines. A create or an update that sets a timestamp keeps that value. A model query's `update`,
/// `increment`, and `decrement` set `updated_at` unless the values set it, and its `upsert` sets
/// both timestamps on new rows and `updated_at` on updated rows. Its `insert` sets neither.
///
/// On MariaDB, a create needs version 10.5 or later.
///
/// Each write of one model dispatches [`Created`], [`Updated`], or [`Deleted`] after the write. A
/// listener's error reaches the code that wrote the model, after the write. `quietly` on a create
/// with related models mutes the events of every row it creates.
///
/// A [`Queueable`](derive@crate::queue::Queueable) job, queued listener's event, or callback may
/// hold a model, which the queue stores as its key. A queued listener may take [`Created`] and
/// [`Updated`], but not [`Deleted`], because its row is gone:
///
/// ```compile_fail
/// # use laravel::model::{Deleted, model};
/// # #[model] pub struct User { pub id: i64 }
/// use laravel::event::{Event, listener};
///
/// #[listener(queued)]
/// async fn archive(event: Event<Deleted<User>>) {}
/// ```
pub use laravel_rust_macros::model;
/// Declare the models that a `#[morph_to]` relation may hold, as an enum with one variant per
/// model, such as the posts and videos a comment belongs to.
///
/// ```no_run
/// use laravel::model::{MorphMany, MorphTo, MorphType, model, morph};
///
/// #[morph]
/// pub enum Commentable {
///     Post(Post),
///     Video(Video),
/// }
///
/// #[model]
/// pub struct Comment {
///     pub id: i64,
///     pub body: String,
///     pub commentable_type: MorphType<Commentable>,
///     pub commentable_id: i64,
///     #[morph_to]
///     pub commentable: MorphTo<Commentable>,
/// }
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     #[morph_many(Comment::commentable)]
///     pub comments: MorphMany<Comment>,
/// }
///
/// #[model]
/// pub struct Video {
///     pub id: i64,
///     #[morph_many(Comment::commentable)]
///     pub comments: MorphMany<Comment>,
/// }
/// ```
///
/// The enum is the relation's morph map. Its type column stores each model's morph name, such as
/// `post` for `Post`, which is the struct's name in snake case unless `#[model(morph = "..")]`
/// gives another. Every variant's model has the same key type, and two of them can't share a
/// morph name.
///
/// Like `#[model]`, the attribute derives `Clone`, `Debug`, and serde's `Serialize`. A value
/// serializes as the model it holds, with no tag, because the row's type column says which model
/// it is. A model that derives `Deserialize` needs its `#[morph_to]` enum to derive it too, which
/// reads each value as the first variant whose model it matches.
///
/// ```compile_fail
/// # use laravel::model::{model, morph};
/// # #[model] pub struct Post { pub id: i64 }
/// # #[model] pub struct Video { pub id: laravel::str::Uuid }
/// #[morph]
/// pub enum Commentable {
///     Post(Post),
///     Video(Video),
/// }
/// ```
pub use laravel_rust_macros::morph;
/// Write a row of a model for its `insert` and `upsert`, with the fields of [`create!`]: the
/// columns, `user: &user` for a `#[belongs_to]` parent that exists, and `..input` to fill from a
/// [`Fill`] struct. A list, `row!([Post { .. }, ..])`, returns an array of rows.
///
/// ```no_run
/// # use laravel::model::{BelongsTo, model};
/// # #[model] pub struct User { pub id: i64 }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub slug: String, pub title: String, #[belongs_to] pub user: BelongsTo<User> }
/// # async fn example(user: User) -> laravel::Result<()> {
/// use laravel::model::row;
///
/// Post::insert(row!([
///     Post { slug: "hello", title: "Hello", user: &user },
///     Post { slug: "again", title: "Again", user: &user },
/// ]))
/// .await?;
///
/// Post::upsert([row!(Post { slug: "hello", title: "Hello, world", user: &user })], [Post::slug], [Post::title]).await?;
/// # Ok(()) }
/// ```
///
/// `insert` and `upsert` run no hooks and create no related models, so they take no `create!`, and
/// a related model's struct literal in `row!` is a compile error. Leaving out a required column is
/// a compile error too, unless the fields end with `..input`. A fill struct's row is checked before
/// the statement runs.
///
/// ```compile_fail
/// # use laravel::model::{create, model};
/// # #[model] pub struct Post { pub id: i64, pub title: String }
/// # async fn example() -> laravel::Result<()> {
/// Post::insert([create!(Post { title: "Hello" })]).await?;
/// # Ok(()) }
/// ```
///
/// ```compile_fail,E0080
/// # use laravel::model::{model, row};
/// # #[model] pub struct Post { pub id: i64, pub title: String, pub body: Option<String> }
/// # async fn example() -> laravel::Result<()> {
/// Post::insert([row!(Post { body: "No title" })]).await?;
/// # Ok(()) }
/// ```
///
/// ```compile_fail
/// # use laravel::model::{BelongsTo, model, row};
/// # #[model] pub struct User { pub id: i64, pub name: String }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub title: String, #[belongs_to] pub user: BelongsTo<User> }
/// # async fn example() -> laravel::Result<()> {
/// Post::insert([row!(Post { title: "Hello", user: User { name: "Taylor" } })]).await?;
/// # Ok(()) }
/// ```
pub use laravel_rust_macros::row;
/// Update a model, or the rows of a model query, with struct syntax. For a model, it returns the
/// model's update builder, so `.quietly()` chains, and awaiting it writes the columns that changed.
///
/// ```no_run
/// # use laravel::model::{Fill, model};
/// # use laravel::time::Timestamp;
/// # #[model] pub struct Post { pub id: i64, pub title: String, pub views: i64, pub published_at: Option<Timestamp> }
/// # #[derive(Fill)] #[fills(Post)] pub struct EditPost { pub title: String }
/// # async fn example(mut post: Post, input: EditPost) -> laravel::Result<()> {
/// use laravel::model::update;
///
/// update!(post { title: "New title" }).await?;
/// update!(post { published_at: laravel::now(), ..input }).await?;
/// update!(post { views += 1 }).quietly().await?;
/// # Ok(()) }
/// ```
///
/// `title: "New title"` is `.title("New title")`, and `..input` is `.fill(input)`, before the
/// other fields. `..&input` is `.fill(&input)`, which leaves `input` usable. `views += 1` and
/// `views -= 1` add and subtract in the database, as `views = views + 1`, like `increment` and
/// `decrement`.
///
/// After the update, the model holds the new values. If the write fails, it keeps them, and
/// `refresh` reloads its row.
///
/// A model query in place of the model updates every row it matches, without loading the rows,
/// and returns how many changed. The fields work as they do for a model, and the update also sets
/// `updated_at`. It runs no hooks and dispatches no events:
///
/// ```no_run
/// # use laravel::model::{BelongsTo, HasMany, model};
/// # use laravel::time::Timestamp;
/// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub views: i64, pub published_at: Option<Timestamp>, #[belongs_to] pub user: BelongsTo<User> }
/// # async fn example(user: User, editor: User) -> laravel::Result<()> {
/// use laravel::model::update;
///
/// let published: u64 = update!(user.posts().filter(Post::published_at.is_null()) {
///     published_at: laravel::now(),
/// })
/// .await?;
/// update!(Post::query().filter(Post::views.gt(1000)) { views -= 1, user: &editor }).await?;
/// # Ok(()) }
/// ```
///
/// A misspelled column or a value of the wrong type fails to compile, as it does for a model:
///
/// ```compile_fail
/// # use laravel::model::{model, update};
/// # #[model] pub struct Post { pub id: i64, pub views: i64 }
/// # async fn example() -> laravel::Result<()> {
/// update!(Post::query() { views: "many" }).await?;
/// # Ok(()) }
/// ```
///
/// ```compile_fail
/// # use laravel::model::{model, update};
/// # #[model] pub struct Post { pub id: i64, pub views: i64 }
/// # async fn example() -> laravel::Result<()> {
/// update!(Post::query() { veiws: 1 }).await?;
/// # Ok(()) }
/// ```
pub use laravel_rust_macros::update;
#[doc(hidden)]
pub use serde as __serde;

/// A struct whose values are rows of a table. [`#[model]`](model) implements it.
pub trait Model:
    Hooks + FromRow + FillTarget<Values = Assignments<Self>> + Clone + Send + Sync + Sized + 'static
{
    /// The key's type.
    type Key: ModelKey;

    /// The table, key, and columns.
    const META: Meta<Self>;

    /// The builder that `create` returns, with a setter per column, such as `PostCreate`.
    type Create: From<CreateBuilder<Self>> + Into<CreateBuilder<Self>> + IntoFuture<Output = crate::Result<Self>> + Send;

    /// The builder that a model query's `update` returns, with a setter per column, such as
    /// `PostMassUpdate`.
    type MassUpdate: From<MassUpdateBuilder<Self>> + IntoFuture<Output = crate::Result<u64>> + Send;

    /// The relation whose method has the type `method`, as a `&'static dyn AnyRelation<Self, N>`.
    #[doc(hidden)]
    fn __relation(_method: TypeId) -> Option<&'static dyn Any> {
        None
    }

    /// The `#[belongs_to]` relation to the model whose type is `parent`, through the foreign key
    /// `column`, as a `&'static dyn AnyRelation<Self, P>`.
    #[doc(hidden)]
    fn __inverse(_parent: TypeId, _column: &str) -> Option<&'static dyn Any> {
        None
    }

    /// The connection the model was read from.
    #[doc(hidden)]
    fn __connection(&self) -> &__Connection;

    /// The model's `without_relations`, for code that holds only `M: Model`.
    #[doc(hidden)]
    #[must_use]
    fn __without_relations(&self) -> Self;

    /// Set each column but the key, the timestamps, and the columns that `except` names to a clone
    /// of the model's value, for [`Replica`].
    #[doc(hidden)]
    fn __replicate(&self, values: &mut Assignments<Self>, except: &[&str]);
}

/// What a query needs to know about a [`Model`].
pub struct Meta<M: Model> {
    /// The struct's name, for error messages.
    pub name: &'static str,
    /// The table.
    pub table: &'static str,
    /// The name that a polymorphic relation's type column stores for the model, such as `post`:
    /// the struct's name in snake case, or the one that `#[model(morph = "..")]` gives.
    pub morph: &'static str,
    /// The connection to run on, or `None` for the default connection.
    pub connection: Option<&'static str>,
    /// The key column.
    pub key: Column<M, M::Key>,
    /// The column that route model binding finds the model by.
    pub route_key: &'static str,
    /// Every column, in field order.
    pub columns: &'static [Field<M>],
    /// The column that holds when the row was created, if the model has one.
    pub created_at: Option<Stamp<M>>,
    /// The column that holds when the row last changed, if the model has one.
    pub updated_at: Option<Stamp<M>>,
    /// Give each [`Encrypted`](crate::crypt::Encrypted) column of a model the ciphertext it had
    /// before an update, when the update set the value it already encrypts.
    pub keep_ciphertexts: fn(&mut M, &M),
}

/// A column of a [`Meta`], with how to read its value from a model.
pub struct Field<M> {
    /// The column's name.
    pub name: &'static str,
    /// The name of the struct's field that holds the column.
    pub field: &'static str,
    /// The model's value for the column.
    pub value: for<'a> fn(&'a M) -> Value<'a>,
    /// Whether a create must give the column a value: it isn't an `Option`, a `#[default]` column,
    /// the key, or a timestamp.
    pub required: bool,
    /// The `#[belongs_to]` relations that set the column, which a missing column's error names.
    pub relations: &'static [&'static str],
}

/// A timestamp column of a [`Meta`], with how to set it on a model.
pub struct Stamp<M> {
    /// The column's name.
    pub name: &'static str,
    /// Set the model's field to a time.
    pub set: fn(&mut M, Timestamp),
}

/// The time that writes set timestamp columns to: now, truncated to whole seconds, the precision of
/// the columns that `timestamps()` defines.
pub(crate) fn now() -> Timestamp {
    let now = crate::now().timestamp();
    now.round(TimestampRound::new().smallest(Unit::Second).mode(RoundMode::Trunc))
        .expect("truncating a timestamp to seconds stays in range")
}

/// The timestamp columns of a model's table, which inserts and the model's query writes set.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Timestamps {
    created_at: Option<&'static str>,
    updated_at: Option<&'static str>,
}

impl Timestamps {
    pub(crate) fn of<M: Model>() -> Self {
        Self {
            created_at: M::META.created_at.map(|stamp| stamp.name),
            updated_at: M::META.updated_at.map(|stamp| stamp.name),
        }
    }

    /// Set each timestamp of each row to now, unless the row sets it.
    pub(crate) fn inserting(self, rows: &mut [Values]) {
        let columns = [self.created_at, self.updated_at];
        if columns.iter().all(Option::is_none) {
            return;
        }

        let now = now();
        for row in rows {
            for column in columns.into_iter().flatten() {
                if row.get(column).is_none() {
                    *row = std::mem::take(row).set(column, now);
                }
            }
        }
    }

    /// Set `updated_at` to now, unless `values` sets it.
    pub(crate) fn updating(self, values: &mut Values) {
        if let Some(column) = self.updated_at
            && values.get(column).is_none()
        {
            *values = std::mem::take(values).set(column, now());
        }
    }

    /// Set `updated_at` to the inserted row's value when an upsert updates a row, unless `updates`
    /// sets it.
    pub(crate) fn upserting(self, updates: &mut Values) {
        if let Some(column) = self.updated_at
            && updates.get(column).is_none()
        {
            *updates = std::mem::take(updates).set(column, crate::db::excluded(column));
        }
    }
}

impl<M: Model> fmt::Debug for Meta<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Meta")
            .field("name", &self.name)
            .field("table", &self.table)
            .field("connection", &self.connection)
            .field("key", &self.key)
            .field("route_key", &self.route_key)
            .field("columns", &self.columns)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl<M> fmt::Debug for Field<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("Field").field(&self.name).finish()
    }
}

impl<M> fmt::Debug for Stamp<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("Stamp").field(&self.name).finish()
    }
}

#[doc(hidden)]
pub fn __value<'a, T>(value: &'a T) -> Value<'a>
where
    &'a T: Into<Value<'a>>,
{
    value.into()
}

#[doc(hidden)]
pub fn __stamp<T: From<Timestamp>>(now: Timestamp) -> T {
    T::from(now)
}

/// A type that can be a model's key.
///
/// The database assigns integer keys. A create generates a version 7 [`Uuid`](uuid::Uuid) or a
/// [`Ulid`](ulid::Ulid) key when it doesn't set one. A create must set a `String` key. A
/// [`db::Newtype`](macro@crate::db::Newtype) over one of these is a key that comes from the same
/// place, when it also implements `Eq`, `Hash`, `Display`, and `Deserialize`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a model key",
    label = "expected an integer, `Uuid`, `Ulid`, or `String` key",
    note = "a `db::Newtype` over one of these is a key when it also implements `Eq`, `Hash`, `Display`, and `Deserialize`; implement `laravel::model::ModelKey` for another key type"
)]
pub trait ModelKey:
    Clone + Eq + Hash + fmt::Debug + fmt::Display + Decode + IntoExpr + Serialize + DeserializeOwned + Send + Sync + 'static
{
    /// Where `create` gets a new row's key, when the create doesn't set it.
    fn source() -> KeySource<Self>;
}

/// Where `create` gets a new row's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource<K> {
    /// The database assigns it, such as an auto-incrementing integer.
    Database,
    /// The application generates the key, such as a new UUID.
    Generated(K),
    /// The create must set it.
    Input,
}

macro_rules! database_keys {
    ($($key:ty),*) => { $(
        impl ModelKey for $key {
            fn source() -> KeySource<Self> {
                KeySource::Database
            }
        }
    )* };
}

database_keys!(i16, i32, i64, u16, u32, u64);

/// A version 7 UUID, which sorts by creation time.
impl ModelKey for uuid::Uuid {
    fn source() -> KeySource<Self> {
        KeySource::Generated(crate::str::uuid7())
    }
}

impl ModelKey for ulid::Ulid {
    fn source() -> KeySource<Self> {
        KeySource::Generated(crate::str::ulid())
    }
}

impl ModelKey for String {
    fn source() -> KeySource<Self> {
        KeySource::Input
    }
}

/// No row matched a lookup that needed one, such as `User::find_or_fail` or a query's
/// `first_or_fail`. It responds with a 404, whose JSON message names the model, and the key when
/// the lookup was by key. An error page says "Not Found".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, crate::exceptions::Status)]
#[status(404)]
pub struct ModelNotFound {
    /// The model's name, such as `User`.
    pub model: &'static str,
    /// The key that matched no row, or `None` when the lookup was a query's `first_or_fail`.
    pub key: Option<String>,
}

impl ModelNotFound {
    pub(crate) fn new<M: Model>(key: &M::Key) -> Self {
        Self {
            model: M::META.name,
            key: Some(key.to_string()),
        }
    }

    pub(crate) fn first<M: Model>() -> Self {
        Self {
            model: M::META.name,
            key: None,
        }
    }
}

impl fmt::Display for ModelNotFound {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.key {
            Some(key) => write!(
                formatter,
                "No query results for model `{}` with the key `{key}`.",
                self.model
            ),
            None => write!(formatter, "No query results for model `{}`.", self.model),
        }
    }
}
