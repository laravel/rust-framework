//! Memoized results for a unit of work, such as a request.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, RandomState};
use std::panic::Location;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use tokio::sync::OnceCell;

use super::Context;

/// Compute a value once per [context](Context):
/// later calls from the same place get a clone of the first call's result.
/// A request is one context, and so is each
/// [`Application::scope`](crate::Application::scope).
///
/// ```no_run
/// # #[derive(Clone)] pub struct Plan;
/// # pub struct Billing;
/// # impl Billing { async fn plan(&self) -> Option<Plan> { None } }
/// /// The team's plan, fetched at most once per request.
/// pub async fn plan() -> laravel::Result<Option<Plan>> {
///     laravel::once(|| async { Ok(laravel::resolve::<Billing>().await?.plan().await) }).await
/// }
/// ```
///
/// Calls that run at the same time, such as Inertia props resolving
/// concurrently, share one computation. Return an `Arc` to avoid cloning
/// large values.
///
/// The closure can't capture variables, because they wouldn't be part of
/// what identifies the result: it reads the context through
/// helpers like [`resolve`](crate::resolve), and anything else goes in
/// the key of [`once_for`]. A closure that captures fails to build.
///
/// A value can't depend on itself: computing it again from inside its own
/// closure waits forever.
///
/// # Panics
///
/// Panics outside of the application, such as in a task spawned without its
/// [`Context`], where there's nothing to remember the value for.
#[track_caller]
pub fn once<F, Fut, T>(compute: F) -> impl Future<Output = T>
where
    F: FnOnce() -> Fut + 'static,
    Fut: Future<Output = T>,
    T: Clone + Send + Sync + 'static,
{
    const { assert_captures_nothing::<F>() };

    // Resolve on first poll so `app.scope(laravel::once(..))` works...
    let caller = Location::caller();
    async move {
        let context = Context::expect_for("laravel::once()", caller);
        memoize(&context, TypeId::of::<F>(), hash(&()), compute).await
    }
}

/// Compute a value once per [context](Context) and key: later calls from the same
/// place with an equal key get a clone of the first call's result.
///
/// ```no_run
/// # #[derive(Clone)] pub struct User;
/// # pub struct Users;
/// # impl Users { async fn find(&self, id: u64) -> Option<User> { None } }
/// pub async fn find_user(id: u64) -> laravel::Result<Option<User>> {
///     laravel::once_for(id, |id| async move { Ok(laravel::resolve::<Users>().await?.find(id).await) }).await
/// }
/// ```
///
/// The key is everything the value depends on, besides the context, so
/// like [`once`]'s, the closure can't capture variables:
///
/// ```compile_fail
/// # #[derive(Clone)] pub struct User;
/// # pub struct Users;
/// # impl Users { async fn find(&self, id: u64) -> Option<User> { None } }
/// pub async fn find_user(id: u64) -> laravel::Result<Option<User>> {
///     // Doesn't build: every `id` would get the first one's user...
///     laravel::once(move || async move { Ok(laravel::resolve::<Users>().await?.find(id).await) }).await
/// }
/// # fn main() { let _ = find_user(1); }
/// ```
///
/// # Panics
///
/// Panics outside of the application, as [`once`] does.
#[track_caller]
pub fn once_for<K, F, Fut, T>(key: K, compute: F) -> impl Future<Output = T>
where
    K: Hash,
    F: FnOnce(K) -> Fut + 'static,
    Fut: Future<Output = T>,
    T: Clone + Send + Sync + 'static,
{
    const { assert_captures_nothing::<F>() };

    let caller = Location::caller();
    async move {
        let context = Context::expect_for("laravel::once_for()", caller);
        memoize(&context, TypeId::of::<F>(), hash(&key), || compute(key)).await
    }
}

/// Fails the build when a closure captures variables: the closure types
/// that capture nothing are the ones without a size.
const fn assert_captures_nothing<F>() {
    assert!(
        size_of::<F>() == 0,
        "the closure given to `laravel::once` or `laravel::once_for` captures variables, which would be \
         ignored when looking up its result: pass them as `once_for`'s key"
    );
}

/// A result is identified by its closure's type, which is unique to the
/// place it's written (and to the generic parameters around it), and by
/// its key.
async fn memoize<Fut, T>(context: &Context, site: TypeId, key: u128, compute: impl FnOnce() -> Fut) -> T
where
    Fut: Future<Output = T>,
    T: Clone + Send + Sync + 'static,
{
    let cell = context.memos().cell::<T>(site, key);
    cell.get_or_init(compute).await.clone()
}

/// A context's memoized results, each computed by whichever call gets there
/// first while the others wait.
#[derive(Default)]
pub struct Memos(Mutex<HashMap<(TypeId, u128), Arc<dyn Any + Send + Sync>>>);

impl Memos {
    fn cell<T: Send + Sync + 'static>(&self, site: TypeId, key: u128) -> Arc<OnceCell<T>> {
        let mut cells = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let cell = cells
            .entry((site, key))
            .or_insert_with(|| Arc::new(OnceCell::<T>::new()));

        Arc::clone(cell)
            .downcast()
            .unwrap_or_else(|_| unreachable!("a closure type always returns the same type"))
    }
}

/// Keys are identified by a 128-bit hash, as in topcoat's `#[memoize]`,
/// rather than stored, so they needn't be `'static`, `Eq` or `Clone`. The
/// seeds are random, so request input can't be crafted to collide.
fn hash(key: &impl Hash) -> u128 {
    static SEEDS: LazyLock<(RandomState, RandomState)> = LazyLock::new(|| (RandomState::new(), RandomState::new()));

    (u128::from(SEEDS.0.hash_one(key)) << 64) | u128::from(SEEDS.1.hash_one(key))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::context::Shared;

    /// A context without a request: memoizing doesn't need one.
    fn context() -> Context {
        Context::new(Shared::empty(), None)
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    async fn counted(id: u64) -> u64 {
        once_for(id, |id| async move {
            CALLS.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            id * 10
        })
        .await
    }

    #[tokio::test]
    async fn memoizes_by_place_and_key() {
        let (results, again) = context()
            .scope(async {
                let results = futures_util::future::join_all([counted(1), counted(1), counted(2)]).await;
                (results, counted(1).await)
            })
            .await;

        assert_eq!(results, [10, 10, 20]);
        assert_eq!(again, 10);
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn places_are_memoized_separately() {
        let (first, second) = context()
            .scope(async { (once(|| async { 1 }).await, once(|| async { 2 }).await) })
            .await;

        assert_eq!((first, second), (1, 2));
    }

    #[tokio::test]
    async fn contexts_are_memoized_separately() {
        static REQUESTS: AtomicUsize = AtomicUsize::new(0);

        async fn request_number() -> usize {
            once(|| async { REQUESTS.fetch_add(1, Ordering::SeqCst) }).await
        }

        let first = context().scope(request_number()).await;
        let second = context().scope(request_number()).await;

        assert_ne!(first, second);
    }

    #[tokio::test]
    #[should_panic(expected = "`laravel::once()` can only be used inside the application")]
    async fn outside_of_a_context_it_panics() {
        once(|| async { 1 }).await;
    }

    #[tokio::test]
    #[should_panic(expected = "`laravel::task::spawn` (called at src/context/once.rs:")]
    async fn the_panic_names_where_it_was_called() {
        once_for(1, |id| async move { id }).await;
    }
}
