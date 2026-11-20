//! The service container, which builds the application's services and shares
//! them with the code that needs them.
//!
//! Your application holds long-lived values, such as API clients and connection
//! pools, that handlers shouldn't build on every request. Register each one once,
//! and the container builds it the first time something asks for it:
//!
//! - [`#[singleton]`](singleton) and [`#[bind]`](bind) go on an async function, which
//!   becomes the factory of the service it returns, or on a struct, which is built from
//!   its `#[inject]` fields. The application finds both without registration.
//! - [`Registrar`] registers services from a provider or `with_services`, with
//!   [`instance`](Registrar::instance), [`singleton`](Registrar::singleton) and
//!   [`bind`](Registrar::bind).
//! - Handlers take an [`Inject`] argument. Other code calls [`resolve`], and
//!   factories and boot hooks use their [`Container`].
//!
//! A singleton is built once and shared. A transient service is built on every
//! resolution. A missing service, a cycle or a failing factory fails that
//! resolution, and the next resolution builds a failed service again. A task that a factory
//! spawns with [`task::spawn`](crate::task::spawn) fails with the cycle error when it resolves
//! the factory's own service before the factory returns, since the factory may be waiting for
//! the task.
//!
//! ```
//! use laravel::config::Section;
//! use laravel::container::{Inject, singleton};
//!
//! #[derive(Clone, Section)]
//! pub struct StripeConfig {
//!     #[env("STRIPE_KEY", required)]
//!     pub key: String,
//! }
//!
//! pub struct Stripe {
//!     key: String,
//! }
//!
//! impl Stripe {
//!     pub async fn charge(&self, cents: u64) -> laravel::Result<()> {
//!         // ...
//!         Ok(())
//!     }
//! }
//!
//! #[singleton]
//! async fn stripe(config: Section<StripeConfig>) -> laravel::Result<Stripe> {
//!     Ok(Stripe { key: config.key.clone() })
//! }
//!
//! pub async fn store(stripe: Inject<Stripe>) -> laravel::Result<&'static str> {
//!     stripe.charge(2_000).await?;
//!
//!     Ok("Paid")
//! }
//! ```
//!
//! See the [service container guide](https://github.com/laravel/rust-framework/blob/1.x/docs/container.md).

mod registrar;

#[doc(inline)]
pub use laravel_core::container::*;

pub use self::registrar::Registrar;
#[doc(hidden)]
pub use self::registrar::{__Registration, __Service};
