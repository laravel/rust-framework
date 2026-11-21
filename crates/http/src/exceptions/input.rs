//! The input the application never flashes to the session.

use serde_json::{Map, Value};

use super::ExceptionHandler;
use crate::context::{Context, Internals};
use crate::http::Redirect;
use crate::http::input::{PASSWORD_FIELDS, forget};

impl Redirect {
    /// Flash old form input for the next page's [`old`](crate::http::Request::old), without the
    /// top-level `password`, `password_confirmation`, and `current_password` fields or the fields
    /// given to [`Exceptions::dont_flash`](super::Exceptions::dont_flash).
    pub fn with_input(self, input: &Map<String, Value>) -> Self {
        let mut input = input.clone();
        for name in PASSWORD_FIELDS {
            input.remove(name);
        }
        if let Some(context) = Context::current() {
            for path in context.part::<ExceptionHandler>().dont_flash() {
                forget(&mut input, path);
            }
        }
        self.with("_old_input", input)
    }
}
