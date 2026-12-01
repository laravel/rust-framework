//! Internal framework service providers that register built-in services, test fakes, and defaults.

use serde_json::{Map, Value};

use super::ServiceProvider;
use crate::container::Registrar;
use crate::http::client::Client;
use crate::storage::StorageManager;

#[cfg(feature = "redis")]
pub(crate) struct RedisServiceProvider;

#[cfg(feature = "redis")]
impl ServiceProvider for RedisServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(crate::redis::RedisManager::new(&app.config().redis));
    }
}

pub(crate) struct StorageServiceProvider;

impl ServiceProvider for StorageServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(StorageManager::new(
            &app.config().filesystems,
            &app.config().app.base_path,
        ));
    }
}

pub(crate) struct ClientServiceProvider;

impl ServiceProvider for ClientServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(Client::new());
        app.part(crate::http::client::Fakes::default());
    }
}

pub(crate) struct EventsServiceProvider;

impl ServiceProvider for EventsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.part(crate::broadcast::Fakes::default());
        app.part(laravel_core::event::Dispatch(crate::event::dispatch_erased_event));
    }
}

pub(crate) struct NotificationsServiceProvider;

impl ServiceProvider for NotificationsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.part(crate::sms::Fakes::default());
        app.part(crate::notification::Fakes::default());
    }
}

pub(crate) struct WorkflowServiceProvider;

impl ServiceProvider for WorkflowServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.part(crate::workflow::Fakes::default());
    }
}

pub(crate) struct ProcessServiceProvider;

impl ServiceProvider for ProcessServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.part(crate::process::Fakes::default());
    }
}

pub(crate) struct AuthServiceProvider;

impl ServiceProvider for AuthServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.part(crate::auth::social::Fakes::default());
        app.instance(crate::validation::PasswordRule::default());
    }
}

/// Framework view defaults, installed before package and application hooks.
pub(crate) struct ViewServiceProvider;

impl ServiceProvider for ViewServiceProvider {
    fn register(&self, app: &mut Registrar) {
        let views = app.views();
        #[cfg(feature = "minijinja")]
        views
            .engine("html", crate::view::MiniJinja::new())
            .namespace("laravel", crate::embed!("resources/views"));

        views.share("errors", Map::<String, Value>::new());
        views.share("form_errors", Map::<String, Value>::new());
    }
}
