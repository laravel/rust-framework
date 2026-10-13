//! Booting the application: running its providers' boot hooks, then its
//! own, once.

use std::any::Any;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Weak;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};

use super::provider::Providers;
use crate::cache::CacheManager;
use crate::container::{Container, boot_error};
use crate::context::{self, Context};
use crate::error::Result;
use crate::exceptions::panic;

/// What a [`booted`](super::ApplicationBuilder::booted) callback may
/// return: nothing, or an [`laravel::Result`](crate::Result) when it can
/// fail, as `fn main` and tests may.
pub trait BootResult: sealed::Sealed {
    #[doc(hidden)]
    fn into_result(self) -> Result<()>;
}

impl BootResult for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

// Support one Result type so closures using `?` and `Ok(())` need no type annotations...
impl BootResult for Result<()> {
    fn into_result(self) -> Result<()> {
        self
    }
}

mod sealed {
    pub trait Sealed {}

    impl Sealed for () {}
    impl Sealed for crate::Result<()> {}
}

/// A [`booted`](super::ApplicationBuilder::booted) callback.
pub(crate) type Booted = Box<dyn FnOnce(Container) -> BoxFuture<'static, Result<()>> + Send>;

/// Booting the application, once, on first use.
pub(crate) struct Boot {
    /// The one boot, which every caller awaits. It's kept here rather than
    /// owned by the first caller, so a caller that stops waiting, such as
    /// on a timeout, doesn't take the boot with it: the next one resumes it.
    boot: Shared<BoxFuture<'static, Result<()>>>,
}

/// What's needed to boot.
struct Pending {
    /// The application, held weakly since it holds the boot.
    app: Weak<context::Shared>,
    providers: Providers,
    /// The application's own `booted` callbacks, which run last.
    booted: Vec<Booted>,
}

impl Boot {
    pub(crate) fn new(app: Weak<context::Shared>, providers: Providers, booted: Vec<Booted>) -> Self {
        let pending = Pending { app, providers, booted };

        // Convert boot panics to errors so later callers receive the same failure without panicking...
        let boot = AssertUnwindSafe(pending.boot())
            .catch_unwind()
            .map(|booted| match booted {
                Ok(booted) => booted,
                Err(panic) => Err(boot_error(format!("Booting panicked: {}", panic_message(&*panic)))),
            });

        Self {
            boot: boot.boxed().shared(),
        }
    }

    /// Whether the application has booted.
    pub(crate) fn is_booted(&self) -> bool {
        matches!(self.boot.peek(), Some(Ok(())))
    }

    /// Boot, if the application hasn't yet, or how booting went.
    pub(crate) async fn run(&self) -> Result<()> {
        self.boot.clone().await
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("the boot panicked")
}

impl Pending {
    async fn boot(self) -> Result<()> {
        let app = self
            .app
            .upgrade()
            .ok_or_else(|| boot_error("The application was dropped before it booted"))?;
        let container = Container::new(app.services.clone());

        // Hooks get a context without a request, whether a request, a health check or a test boots first...
        Context::new(app, None).scope(self.run_hooks(container)).await
    }

    /// Boot the providers, then the application.
    async fn run_hooks(self, container: Container) -> Result<()> {
        // Build the cache manager first, since cache helpers can't wait for it to be built...
        let cache = container
            .resolve::<CacheManager>()
            .await
            .map_err(|error| error.for_boot("Booting the application failed".to_owned()))?;

        for provider in self.providers.iter() {
            run_hook(|| provider.provider.boot(&container))
                .await
                .map_err(|error| error.for_boot(format!("Booting `{}` failed", provider.name)))?;
        }

        for booted in self.booted {
            run_hook(|| booted(container.clone()))
                .await
                .map_err(|error| error.for_boot("Booting the application failed".to_owned()))?;
        }

        // Boot hooks may add the default cache store, so it's checked once they've all run...
        cache
            .check_default_store()
            .map_err(|error| error.for_boot("Booting the application failed".to_owned()))
    }
}

/// Run a boot hook, its panic becoming an error that says where it happened, as a failure would.
async fn run_hook<'a>(hook: impl FnOnce() -> BoxFuture<'a, Result<()>>) -> Result<()> {
    let hook = match std::panic::catch_unwind(AssertUnwindSafe(hook)) {
        Ok(hook) => hook,
        Err(panic) => return Err(panic::into_error(&*panic)),
    };

    AssertUnwindSafe(hook)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(panic::into_error(&*panic)))
}

impl fmt::Debug for Boot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Boot")
            .field("booted", &self.is_booted())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::Application;
    use crate::config::Env;

    #[tokio::test]
    async fn the_boot_lets_go_of_the_application_once_its_done() {
        let app = Application::configure().with_env(Env::default()).create();
        app.boot().await.unwrap();
        let shared = Arc::downgrade(&app.shared);

        drop(app);

        assert!(shared.upgrade().is_none(), "the application is freed");
    }
}
