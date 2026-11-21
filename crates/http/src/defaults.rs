//! What an application starts with: the middleware of the global, `web`, and `api` groups, and the renderers of
//! the errors the framework itself raises. They're assembled here because they draw on every subsystem.

use crate::cookie::EncryptCookies;
use crate::exceptions::Exceptions;
use crate::http::middleware::{
    ConvertEmptyStringsToNull, HandleCors, SpoofMethods, TrimStrings, TrustHosts, TrustProxies,
};
use crate::http::{MiddlewareConfig, MiddlewareGroup};
use crate::session::{PreventRequestForgery, StartSession};

impl Default for MiddlewareConfig {
    fn default() -> Self {
        Self {
            global: MiddlewareGroup::new()
                .with(TrustHosts::default())
                .with(HandleCors::default())
                .with(SpoofMethods)
                .with(TrimStrings::default())
                .with(ConvertEmptyStringsToNull::default()),
            web: MiddlewareGroup::new()
                .with(EncryptCookies::default())
                .with(StartSession)
                .with(PreventRequestForgery::default()),
            api: MiddlewareGroup::new(),
            proxies: TrustProxies::default(),
        }
    }
}

impl Default for Exceptions {
    fn default() -> Self {
        let mut exceptions = Self::bare();
        exceptions.render_any(crate::auth::redirect_guest);
        exceptions.render_any(crate::validation::invalid_input::render);
        exceptions
    }
}
