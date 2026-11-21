//! Validation messages on the responses that show them: a redirect back to the form, or the form's view.

use std::borrow::Borrow;

use serde_json::Value;

use super::InvalidInput;
use crate::http::Redirect;
use crate::view::View;

impl Redirect {
    /// Flash validation messages for the next page, which views and Inertia pages read as
    /// `errors`. Requires a session, as [`with`](Self::with) does.
    ///
    /// The messages are kept by their [form](InvalidInput::for_form). Errors for
    /// different forms are flashed together, and errors for the same form replace
    /// the ones before them.
    pub fn with_errors(mut self, errors: impl Borrow<InvalidInput>) -> Self {
        let errors = errors.borrow();
        let messages = serde_json::json!(errors.errors());

        if let Some((_, Value::Object(forms))) = self.flash.0.iter_mut().find(|(key, _)| key == "errors") {
            forms.insert(errors.form().to_owned(), messages);
            return self;
        }
        self.with("errors", serde_json::json!({ errors.form(): messages }))
    }
}

impl View {
    /// Give the view a form's field messages as `errors`, in place of the ones the session
    /// flashed. Every view has an `errors` map, empty unless there are messages, so templates
    /// can always check a field's messages.
    ///
    /// Messages for a named [form](crate::validation::InvalidInput::for_form) go in
    /// `form_errors` instead, under the form's name, which templates read with
    /// `error("email", form="login")`.
    ///
    /// ```no_run
    /// # use laravel::http::StatusCode;
    /// # use laravel::validation::InvalidInput;
    /// # use laravel::view::{View, data, view};
    /// # fn check(_: &str) -> Result<(), InvalidInput> { Ok(()) }
    /// async fn store(email: String) -> (StatusCode, View) {
    ///     match check(&email) {
    ///         Ok(()) => (StatusCode::OK, view("signup.done", ())),
    ///         Err(errors) => (
    ///             StatusCode::UNPROCESSABLE_ENTITY,
    ///             view("signup.form", data! { email }).with_errors(errors).fragment("form"),
    ///         ),
    ///     }
    /// }
    /// ```
    pub fn with_errors(mut self, errors: impl Borrow<InvalidInput>) -> Self {
        let errors = errors.borrow();
        if errors.form() == "default" {
            self.data.insert("errors", errors.errors());
        }
        self.data
            .insert("form_errors", serde_json::json!({ errors.form(): errors.errors() }));
        self
    }
}
