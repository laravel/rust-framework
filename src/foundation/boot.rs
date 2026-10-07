//! Booting the application: building its services, then booting its
//! providers and the application, once.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};

use super::provider::Providers;
use crate::config::Config;
use crate::container::{Binding, Container, Resolver, Services, boot_error};
use crate::error::Result;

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

// Only `laravel::Result`, not any error type: with a single `Result` to
// choose from, `?` and `Ok(())` infer it, and a closure needs no annotations.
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
pub(crate) type Booted = Box<dyn FnOnce(&mut Container) -> Result<()> + Send>;

/// How booting went: the services, or why it failed.
type Outcome = std::result::Result<Arc<Services>, Arc<str>>;

/// The application's services, booted on first use.
pub(crate) struct Boot {
    /// The one boot, which every caller awaits. It's kept here rather than
    /// owned by the first caller, so a caller that stops waiting, such as
    /// on a timeout, doesn't take the boot with it: the next one resumes it.
    boot: Shared<BoxFuture<'static, Outcome>>,
}

/// What's needed to boot.
struct Pending {
    config: Arc<Config>,
    bindings: Vec<Binding>,
    providers: Providers,
    /// The application's own `booted` callbacks, which run last.
    booted: Vec<Booted>,
}

impl Boot {
    pub(crate) fn new(config: Arc<Config>, bindings: Vec<Binding>, providers: Providers, booted: Vec<Booted>) -> Self {
        let pending = Pending {
            config,
            bindings,
            providers,
            booted,
        };

        // A panic would make every later caller panic too, so it fails the
        // boot instead.
        let boot = crate::exceptions::panic::catch(pending.boot()).map(|booted| match booted {
            Ok(booted) => booted.map(Arc::new).map_err(|error| Arc::from(error.to_string())),
            Err(panic) => Err(Arc::from(format!("Booting panicked: {}", panic_message(&*panic)))),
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
        self.boot.clone().await.map_err(|failure| boot_error(&*failure))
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
        let mut container = Resolver::new(self.config, self.bindings).build_all().await?;

        for provider in self.providers.iter() {
            provider
                .provider
                .boot(&mut container)
                .map_err(|error| boot_error(format!("Booting `{}` failed: {error}", provider.name)))?;
        }

        for booted in self.booted {
            booted(&mut container).map_err(|error| boot_error(format!("Booting the application failed: {error}")))?;
        }

        Ok(container.freeze())
    }
}

impl fmt::Debug for Boot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Boot")
            .field("services", &self.get())
            .finish_non_exhaustive()
    }
}
