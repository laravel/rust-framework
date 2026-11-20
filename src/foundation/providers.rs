//! The providers of the framework's lower crates, which bind one service each.

use serde_json::{Map, Value};

use super::ServiceProvider;
use crate::container::Registrar;
use crate::http::client::Client;
use crate::storage::StorageManager;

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
