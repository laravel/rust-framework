//! Booting the application: building its services, then booting its
//! providers and the application, once.

use std::any::Any;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Weak};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};

use super::provider::Providers;
use crate::cache::CacheManager;
use crate::config::Config;
use crate::container::{Binding, Container, Resolver, Services, boot_error};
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
pub(crate) type Booted = Box<dyn FnOnce(&Container) -> Result<()> + Send>;

/// How booting went: the services, or why it failed.
type Outcome = Result<Arc<Services>>;

/// The application's services, booted on first use.
pub(crate) struct Boot {
    /// The one boot, which every caller awaits. It's kept here rather than
    /// owned by the first caller, so a caller that stops waiting, such as
    /// on a timeout, doesn't take the boot with it: the next one resumes it.
    boot: Shared<BoxFuture<'static, Outcome>>,
}

/// What's needed to boot.
struct Pending {
    /// The application, held weakly since it holds the boot.
    app: Weak<context::Shared>,
    bindings: Vec<Binding>,
    providers: Providers,
    /// The application's own `booted` callbacks, which run last.
    booted: Vec<Booted>,
}

impl Boot {
    pub(crate) fn new(
        app: Weak<context::Shared>,
        bindings: Vec<Binding>,
        providers: Providers,
        booted: Vec<Booted>,
    ) -> Self {
        let pending = Pending {
            app,
            bindings,
            providers,
            booted,
        };

        // Convert boot panics to errors so later callers receive the same failure without panicking...
        let boot = AssertUnwindSafe(pending.boot())
            .catch_unwind()
            .map(|booted| match booted {
                Ok(booted) => booted.map(Arc::new),
                Err(panic) => Err(boot_error(format!("Booting panicked: {}", panic_message(&*panic)))),
            });

        Self {
            boot: boot.boxed().shared(),
        }
    }

    /// The services, if the application has booted.
    pub(crate) fn get(&self) -> Option<&Arc<Services>> {
        self.boot.peek()?.as_ref().ok()
    }

    /// The booted services, booting first if needed.
    pub(crate) async fn services(&self) -> Result<Arc<Services>> {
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
    async fn boot(self) -> Result<Services> {
        let app = self
            .app
            .upgrade()
            .ok_or_else(|| boot_error("The application was dropped before it booted"))?;
        let config = Arc::clone(&app.config);

        // Hooks get a context without a request, whether a request, a health check or a test boots first...
        Context::new(app, None).scope(self.build_and_boot(config)).await
    }

    /// Build every service, then boot the providers and the application.
    async fn build_and_boot(self, config: Arc<Config>) -> Result<Services> {
        let container = Resolver::new(config, self.bindings).build_all().await?;

        for provider in self.providers.iter() {
            run_hook(|| provider.provider.boot(&container))
                .map_err(|error| error.for_boot(format!("Booting `{}` failed", provider.name)))?;
        }

        for booted in self.booted {
            run_hook(|| booted(&container))
                .map_err(|error| error.for_boot("Booting the application failed".to_owned()))?;
        }

        // Boot hooks may add the default cache store, so it's checked once they've all run...
        container
            .resolve::<CacheManager>()
            .check_default_store()
            .map_err(|error| error.for_boot("Booting the application failed".to_owned()))?;

        Ok(container.services)
    }
}

/// Run a boot hook, its panic becoming an error that says where it happened, as a failure would.
fn run_hook(hook: impl FnOnce() -> Result<()>) -> Result<()> {
    std::panic::catch_unwind(AssertUnwindSafe(hook)).unwrap_or_else(|panic| Err(panic::into_error(&*panic)))
}

impl fmt::Debug for Boot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Boot")
            .field("services", &self.get())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
