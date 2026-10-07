//! What steps look for on a page.

use std::fmt;

use serde_json::{Value, json};

/// An element to find: a name, guessed as [`Page`](super::Page) describes,
/// or an explicit [`css`], [`text`], [`role`], [`label`] or [`test_id`].
///
/// ```no_run
/// use laravel::testing::browser::{VisitsPages, css, role};
///
/// # async fn test(app: laravel::Application) {
/// let card = css("[data-slot=card]").has(role("heading", "Billing"));
///
/// app.visit("/settings").within(card).press("Save").assert_see("Saved");
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Target(Value);

impl Target {
    /// Only elements containing another: `css("li").has(text("Taylor"))`.
    /// Elements must contain each, when it's called more than once.
    #[must_use]
    pub fn has(mut self, inner: impl Into<Target>) -> Self {
        let inner = inner.into().0;
        match self.0.get_mut("has") {
            Some(Value::Array(all)) => all.push(inner),
            _ => self.0["has"] = Value::Array(vec![inner]),
        }
        self
    }

    /// The element at this position among the matches, counting from 0,
    /// where several match on purpose.
    #[must_use]
    pub fn nth(mut self, index: usize) -> Self {
        self.0["nth"] = index.into();
        self
    }

    pub(super) fn json(&self) -> &Value {
        &self.0
    }
}

impl From<&str> for Target {
    fn from(name: &str) -> Self {
        Self(json!({ "guess": name }))
    }
}

impl From<&String> for Target {
    fn from(name: &String) -> Self {
        Self::from(name.as_str())
    }
}

impl From<String> for Target {
    fn from(name: String) -> Self {
        Self::from(name.as_str())
    }
}

/// As the test wrote it, for failure messages.
impl fmt::Display for Target {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let string = |key: &str| self.0.get(key).and_then(Value::as_str);
        if let Some(name) = string("guess") {
            write!(formatter, "{name:?}")?;
        } else if let Some(role) = string("role") {
            write!(formatter, "role({role:?}, {:?})", string("name").unwrap_or_default())?;
        } else if let Some((kind, value)) = ["css", "text", "label", "testId"]
            .into_iter()
            .find_map(|kind| string(kind).map(|value| (kind, value)))
        {
            let function = if kind == "testId" { "test_id" } else { kind };
            write!(formatter, "{function}({value:?})")?;
        }
        for inner in self.0.get("has").and_then(Value::as_array).into_iter().flatten() {
            write!(formatter, ".has({})", Self(inner.clone()))?;
        }
        if let Some(index) = self.0.get("nth") {
            write!(formatter, ".nth({index})")?;
        }
        Ok(())
    }
}

/// The element matching a CSS selector.
pub fn css(selector: &str) -> Target {
    Target(json!({ "css": selector }))
}

/// The element whose text is exactly this, for text a name would read as CSS,
/// such as `text("Total: $12")`.
pub fn text(text: &str) -> Target {
    Target(json!({ "text": text }))
}

/// The element with this ARIA role and accessible name, such as
/// `role("heading", "Billing")` or `role("checkbox", "Remember me")`.
pub fn role(role: &str, name: &str) -> Target {
    Target(json!({ "role": role, "name": name }))
}

/// The field with this label.
pub fn label(label: &str) -> Target {
    Target(json!({ "label": label }))
}

/// The element with this `data-testid` (or `data-test`) attribute, as `@id`
/// finds it too.
pub fn test_id(id: &str) -> Target {
    Target(json!({ "testId": id }))
}
