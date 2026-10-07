//! Content swapped in out of band, beside a response's own.

use crate::error::Result;
use crate::html::escape;
use crate::view::{Html, View};

/// htmx's swap styles: what may come before the `:` in an `hx-swap-oob`.
const SWAP_STYLES: [&str; 8] = [
    "innerHTML",
    "outerHTML",
    "beforebegin",
    "afterbegin",
    "beforeend",
    "afterend",
    "delete",
    "none",
];

/// Content swapped in out of band, beside a response's own: what
/// [`View::with_oob`] takes. A view, such as another fragment, or `Html`.
#[derive(Debug, Clone)]
pub struct Oob(Content);

#[derive(Debug, Clone)]
enum Content {
    View(Box<View>),
    Html(Html),
}

impl Oob {
    /// Render the content, wrapped in an element with its `hx-swap-oob`,
    /// onto the end of the markup.
    pub(crate) fn render_onto(&self, swap: &str, markup: &mut String) -> Result<()> {
        let rendered;
        let content = match &self.0 {
            Content::View(view) => {
                rendered = view.render()?;
                &rendered
            }
            Content::Html(html) => html,
        };

        markup.push_str("<div");
        if swap.starts_with("outerHTML:") {
            // htmx retains outerHTML's wrapper; our config unwraps only these.
            markup.push_str(" data-laravel-oob");
        }
        markup.push_str(r#" hx-swap-oob=""#);
        markup.push_str(&escape(swap));
        markup.push_str(r#"">"#);
        markup.push_str(content.as_str());
        markup.push_str("</div>");
        Ok(())
    }
}

impl From<View> for Oob {
    fn from(view: View) -> Self {
        Self(Content::View(Box::new(view)))
    }
}

impl From<Html> for Oob {
    fn from(html: Html) -> Self {
        Self(Content::Html(html))
    }
}

/// The `hx-swap-oob` for a target: a selector, whose element's contents are
/// replaced, or already a swap style and a selector, such as `beforeend:#log`.
/// Selectors may have colons of their own, as in `li:first-child`, so only a
/// swap style before the first one makes it a swap.
pub(crate) fn swap(target: String) -> String {
    match target.split_once(':') {
        Some((style, _)) if SWAP_STYLES.contains(&style) => target,
        _ => format!("innerHTML:{target}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_selectors_unless_they_start_with_a_swap_style() {
        assert_eq!(swap("#count".into()), "innerHTML:#count");
        assert_eq!(swap("beforeend:#log".into()), "beforeend:#log");
        assert_eq!(swap("outerHTML:#row-1".into()), "outerHTML:#row-1");
        assert_eq!(swap("#list li:first-child".into()), "innerHTML:#list li:first-child");
        assert_eq!(swap("a:not(.active)".into()), "innerHTML:a:not(.active)");
    }
}
