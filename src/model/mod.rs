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

mod route;
mod users;

pub(crate) use laravel_database::model::*;
#[doc(hidden)]
pub use laravel_database::model::{
    __BelongsTo, __Connection, __Counts, __Embed, __Embedded, __Has, __HasMany, __MorphVariant, __PicksOrOwns,
    __Reaches, __ReachesRows, __Related, __RelationMethod, __Text, __Variant, __concat_fields, __create_many, __delete,
    __destroy, __distinct_morphs, __find, __first_or_create, __for_morph, __fresh, __hop, __insert, __is, __key,
    __load, __method_id, __morph_pair, __prefixed_bytes, __prefixed_len, __prefixed_names, __query, __refresh,
    __require_columns, __serde, __stamp, __update_or_create, __update_values, __upsert, __value, AnyRelation,
    Assignments, Children, ColumnsOf, CreateBuilder, Decrement, Definition, FillRef, FillTarget, Hop, Increment,
    Inverse, IsMorphQuery, JoinColumn, JoinItem, JoinMorph, JoinMorphField, JoinMorphPath, JoinRows, JoinTable,
    MassUpdateBuilder, MorphField, MorphPair, MorphParent, MorphShared, MorphSlot, MorphToRelation, Null, OfMany,
    Parent, ParentQuery, QueryTable, RelationKeys, Scope, SerdeRename, Shared, Slot, UpdateBuilder, Updates, Variant,
    joined,
};
#[doc(inline)]
pub use laravel_database::model::{
    BelongsTo, BelongsToMany, Change, Changes, ChildrenQuery, Column, Columns, ComparableTo, CreateMany, Created,
    Deleted, Draft, Eager, Factory, FakeInteger, Faker, Field, Fill, FillValue, FindOrCreate, ForMorph, ForParent,
    ForeignKey, FoundOrCreated, HasMany, HasManyThrough, HasOne, HasOneThrough, Hooks, IntoAggregate, IntoChildren,
    IntoCount, IntoCreate, IntoEager, IntoHas, IntoJoinValue, IntoKeys, IntoModels, IntoMorph, IntoMorphParent,
    IntoParent, IntoRow, JoinMorphColumns, JoinRow, JoinValues, Joined, JoinedQuery, KeySource, Many, ManyToMany, Meta,
    Model, ModelKey, ModelList, ModelNotFound, Morph, MorphEager, MorphKey, MorphMany, MorphOf, MorphOne, MorphQuery,
    MorphRelation, MorphTo, MorphToMany, MorphType, MorphedByMany, Numeric, Ordered, Relation, RelationCount,
    RelationQuery, Replica, Stamp, SyncChanges, Unique, UpdateValue, Updated, create, factory, join_row, model, morph,
    row, update, without_events,
};

#[doc(hidden)]
pub use self::route::{
    __RouteScope, __Side, __bind, __find_by_route_key, __find_in_route, __route_field, __scope_owned, __scope_through,
};
pub use self::users::Users;
#[doc(hidden)]
pub use crate::queue::models::__RowIsGone;
