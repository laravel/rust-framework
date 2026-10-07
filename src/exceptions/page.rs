//! HTML error pages.

use std::fmt::Write;

use http::StatusCode;

use crate::error::Error;
use crate::html::escape;
use crate::http::Request;

/// Every rule is scoped to the page's wrapper, which covers the viewport: so
/// the page looks the same swapped into another, as htmx does after a boosted
/// link, and leaves that page's own styles alone.
const STYLE: &str = r#"
.laravel-error,.laravel-error *{box-sizing:border-box}
.laravel-error{position:fixed;inset:0;overflow:auto;z-index:2147483647;font:15px/1.6 ui-sans-serif,system-ui,-apple-system,sans-serif;background:#fafaf9;color:#1c1917;text-align:left}
.laravel-error main{max-width:56rem;margin:0 auto;padding:3rem 1.5rem}
.laravel-error .center{min-height:100%;display:flex;align-items:center;justify-content:center;gap:1rem;color:#78716c;font-size:1.1rem}
.laravel-error .center strong{color:#1c1917;padding-right:1rem;border-right:1px solid #d6d3d1}
.laravel-error .status{display:inline-block;padding:.15rem .6rem;border-radius:999px;background:#fee2e2;color:#b91c1c;font-weight:600;font-size:.8rem}
.laravel-error h1{font-size:1.6rem;line-height:1.3;margin:.75rem 0 .25rem;word-break:break-word}
.laravel-error .type{font-family:ui-monospace,monospace;color:#78716c;font-size:.85rem}
.laravel-error section{margin-top:2rem;background:#fff;border:1px solid #e7e5e4;border-radius:.75rem;overflow:hidden}
.laravel-error section h2{margin:0;padding:.6rem 1rem;font-size:.75rem;letter-spacing:.05em;text-transform:uppercase;color:#78716c;background:#f5f5f4;border-bottom:1px solid #e7e5e4}
.laravel-error table{width:100%;border-collapse:collapse;font-size:.85rem}
.laravel-error td{padding:.45rem 1rem;border-top:1px solid #f5f5f4;vertical-align:top;word-break:break-all}
.laravel-error td:first-child{width:12rem;color:#78716c;font-family:ui-monospace,monospace}
.laravel-error ol{margin:0;padding:.75rem 1rem .75rem 2.25rem}
.laravel-error li{padding:.15rem 0}
.laravel-error pre{margin:0;padding:.75rem 1rem;overflow-x:auto;font-size:.75rem;line-height:1.5}
@media (prefers-color-scheme:dark){
.laravel-error{background:#0c0a09;color:#e7e5e4}
.laravel-error .center strong,.laravel-error h1{color:#fafaf9}
.laravel-error section{background:#1c1917;border-color:#292524}
.laravel-error section h2{background:#292524;border-color:#292524}
.laravel-error td{border-color:#292524}
.laravel-error .status{background:#450a0a;color:#fca5a5}
}
"#;

/// The page shown in production: just the status.
pub(super) fn simple(status: StatusCode, message: &str) -> String {
    document(
        &format!("{} {}", status.as_u16(), escape(message)),
        &format!(
            r#"<div class="center"><strong>{}</strong><span>{}</span></div>"#,
            status.as_u16(),
            escape(message)
        ),
    )
}

/// The page shown with `APP_DEBUG` on: the error, its causes and the request.
pub(super) fn debug(error: &Error, status: StatusCode, request: &Request) -> String {
    let mut body = String::from("<main>");

    let _ = write!(
        body,
        r#"<span class="status">{} {}</span><h1>{}</h1><div class="type">{}{}</div>"#,
        status.as_u16(),
        status.canonical_reason().unwrap_or_default(),
        escape(&error.to_string()),
        escape(error.type_name()),
        error
            .location()
            .map(|location| format!(" at {}", escape(&location.to_string())))
            .unwrap_or_default(),
    );

    let mut causes = error.chain().skip(1).peekable();
    if causes.peek().is_some() {
        body.push_str("<section><h2>Caused by</h2><ol>");
        for cause in causes {
            let _ = write!(body, "<li>{}</li>", escape(&cause.to_string()));
        }
        body.push_str("</ol></section>");
    }

    if let Some(template) = error.downcast_ref::<crate::view::TemplateError>() {
        let _ = write!(
            body,
            "<section><h2>Template</h2><pre>{}</pre></section>",
            template_excerpt(template)
        );
    }

    if let Some(backtrace) = error.backtrace() {
        let _ = write!(
            body,
            "<section><h2>Backtrace</h2><pre>{}</pre></section>",
            escape(&backtrace.to_string())
        );
    }

    let mut rows = vec![("Method", request.method().to_string()), ("URL", request.full_url())];
    if let Some(route) = request.current_route() {
        rows.push(("Handler", route.handler().to_owned()));
        rows.push(("URI", route.uri().to_owned()));
        for (key, value) in route.params() {
            rows.push(("Parameter", format!("{key} = {value}")));
        }
    }
    let _ = write!(body, "<section><h2>Request</h2>{}</section>", table(&rows));

    let headers: Vec<(&str, String)> = request
        .headers()
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "cookie" | "authorization"))
        .map(|(name, value)| (name.as_str(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let _ = write!(body, "<section><h2>Headers</h2>{}</section>", table(&headers));

    body.push_str("</main>");

    document(&escape(&error.to_string()), &body)
}

/// The template's file and line, with the lines around it, escaped.
fn template_excerpt(template: &crate::view::TemplateError) -> String {
    let mut excerpt = escape(&template.path().display().to_string());
    let Some(line) = template.line_number() else {
        return excerpt;
    };
    let _ = write!(excerpt, ":{line}\n\n");

    let Ok(source) = std::fs::read_to_string(template.path()) else {
        return excerpt;
    };
    let first = line.saturating_sub(3).max(1);
    for (number, text) in source.lines().enumerate().map(|(index, text)| (index + 1, text)) {
        if number < first || number > line + 2 {
            continue;
        }
        let marker = if number == line { "&gt;" } else { " " };
        let _ = writeln!(excerpt, "{marker} {number:>4} | {}", escape(text));
    }
    excerpt
}

fn table(rows: &[(&str, String)]) -> String {
    let mut table = String::from("<table>");
    for (key, value) in rows {
        let _ = write!(table, "<tr><td>{}</td><td>{}</td></tr>", escape(key), escape(value));
    }
    table.push_str("</table>");
    table
}

/// The page's style is in its body, so a page htmx swaps into another keeps
/// it. Only the body's margin is in the head, which htmx leaves behind.
fn document(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title><style>body{{margin:0}}</style></head><body><div class=\"laravel-error\"><style>{STYLE}</style>{body}</div></body></html>"
    )
}
