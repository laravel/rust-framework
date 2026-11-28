//! The input the application never flashes to the session.

use serde_json::{Map, Value};

use super::ErrorHandler;
use crate::context::{Context, Internals};
use crate::http::Redirect;
use crate::http::input::{PASSWORD_FIELDS, forget};

impl Redirect {
    /// Flash the request's input as old input, which the next page reads with
    /// [`old`](crate::http::Request::old). Laravel leaves out the top-level `password`,
    /// `password_confirmation`, and `current_password` fields, the fields given to
    /// [`Errors::dont_flash`](super::Errors::dont_flash), and, once the request has been
    /// validated, every [`Password`](crate::hash::Password) field at any depth, with its
    /// confirmation.
    ///
    /// ```no_run
    /// use laravel::http::{Redirect, Request};
    ///
    /// async fn store(request: Request) -> Redirect {
    ///     // A check of your own fails...
    ///
    ///     Redirect::back().with_input(&request)
    /// }
    /// ```
    pub fn with_input(self, request: &crate::http::Request) -> Self {
        self.with_input_map(&request.form_input())
    }

    pub(crate) fn with_input_map(self, input: &Map<String, Value>) -> Self {
        let mut input = input.clone();
        for name in PASSWORD_FIELDS {
            input.remove(name);
        }
        if let Some(context) = Context::current() {
            for path in context.part::<ErrorHandler>().dont_flash() {
                forget(&mut input, path);
            }
        }
        self.with("_old_input", input)
    }
}
