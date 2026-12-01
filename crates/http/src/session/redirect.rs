use url::Url;

use super::Session;
use super::SessionInternals as _;
use crate::context::{Context, Internals};
use crate::http::Redirect;

impl Redirect {
    /// Redirect back to the previous page. That's the request's `Referer` when it's a page of
    /// this application, or else the last page the session saw, or else the application's URL.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn back() -> Self {
        let context = Context::expect("Redirect::back()");
        Self::to(previous_page(&context))
    }
}

pub(crate) fn previous_page(context: &Context) -> String {
    context
        .request()
        .and_then(|request| request.referer())
        .filter(|referer| !referer.trim_ascii().is_empty())
        .and_then(|referer| page_of_this_app(referer, context))
        .or_else(|| Session::of(context)?.previous_url())
        .unwrap_or_else(|| format!("{}/", context.origin()))
}

/// Any site can send a browser here with its own URL as the `Referer`. Returning `page`, not the
/// header, means the browser parses the URL that was checked.
fn page_of_this_app(referer: &str, context: &Context) -> Option<String> {
    let origin = Url::parse(context.origin()).ok()?;
    let page = origin.join(referer).ok()?;
    let ours = page.origin() == origin.origin()
        || Url::parse(&context.config().app.url).is_ok_and(|app| page.origin() == app.origin());
    let plain = matches!(page.scheme(), "http" | "https") && page.username().is_empty() && page.password().is_none();

    (ours && plain).then(|| page.into())
}
