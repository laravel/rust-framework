//! HTML error pages with production and debug layouts.

use std::borrow::Cow;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use http::StatusCode;

use super::panic::Panic;
use crate::error::Error;
use crate::html::escape;
use crate::http::Request;

const STYLE: &str = include_str!("page.css");

/// The page shown in production: just the status.
pub(super) fn simple(status: StatusCode, message: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{code} {message}</title><style>body{{margin:0}}{STYLE}</style></head><body><div class="laravel-error"><div class="center"><strong>{code}</strong><span>{message}</span></div></div></body></html>"#,
        code = status.as_u16(),
        message = escape(message),
    )
}

/// The page shown with `APP_DEBUG` on: the error, its causes and the request.
pub(super) fn debug(error: &Error, status: StatusCode, request: &Request) -> String {
    let location = error.location().map(ToString::to_string).unwrap_or_default();

    format!(
        include_str!("renderer/page.html"),
        title = escape(&error.to_string()),
        upstream_style = include_str!("renderer/dist/styles.css"),
        style = STYLE,
        script = include_str!("renderer/dist/scripts.js"),
        status_title = status.canonical_reason().unwrap_or("Error"),
        error_type = escape(error.type_name()),
        location = escape(&location),
        message = escape(&error.to_string()),
        version = env!("CARGO_PKG_VERSION"),
        status = status.as_u16(),
        method = escape(request.method().as_str()),
        url = escape(&request.full_url()),
        diagnostics = diagnostics(error, &crate::config().app.base_path),
        context = request_context(request),
    )
}

/// Where the error came from, in source excerpts, and the errors that caused it.
fn diagnostics(error: &Error, base_path: &Path) -> String {
    let mut diagnostics = String::new();

    if let Some((path, line)) = application_frame(error, base_path) {
        diagnostics.push_str(&source_panel(
            "Application frame",
            read(&base_path.join(&path)).as_deref(),
            &path.display().to_string(),
            Some(line as usize),
            "rust",
        ));
    } else if let Some((file, line)) = super::origin(error) {
        let title = if error.is::<Panic>() {
            "Panic location"
        } else {
            "Caller location"
        };
        // Resolve relative tracked-caller paths against the configured base path, not the working directory...
        diagnostics.push_str(&source_panel(
            title,
            read(&base_path.join(file)).as_deref(),
            file,
            Some(line as usize),
            "rust",
        ));
    }

    if let Some(template) = error.downcast_ref::<crate::view::TemplateError>() {
        // An embedded view's source is in the binary, so its path may not exist on disk...
        let contents = template
            .file_contents()
            .map(Cow::Borrowed)
            .or_else(|| read(template.path()).map(Cow::Owned));
        diagnostics.push_str(&source_panel(
            "Template",
            contents.as_deref(),
            &template.path().display().to_string(),
            template.line_number(),
            "text",
        ));
    }

    let mut causes = error.chain().skip(1).peekable();
    if causes.peek().is_some() {
        diagnostics.push_str(r#"<div class="flex flex-col gap-3"><h2 class="text-lg font-semibold">Caused by</h2><ol class="causes font-mono text-sm">"#);
        for cause in causes {
            let _ = write!(diagnostics, "<li>{}</li>", escape(&cause.to_string()));
        }
        diagnostics.push_str("</ol></div>");
    }

    diagnostics
}

/// The request's headers, without its credentials, and its route.
fn request_context(request: &Request) -> String {
    let headers: Vec<(&str, String)> = request
        .headers()
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "cookie" | "authorization"))
        .map(|(name, value)| (name.as_str(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let mut context = rows("Headers", &headers);

    if let Some(route) = request.current_route() {
        context.push_str(&rows(
            "Routing",
            &[("Handler", route.handler().to_owned()), ("URI", route.uri().to_owned())],
        ));
        if !route.params().is_empty() {
            let params: Vec<_> = route
                .params()
                .iter()
                .map(|(key, value)| (key.as_str(), value.clone()))
                .collect();
            context.push_str(&rows("Routing parameters", &params));
        }
    }

    context
}

fn application_frame(error: &Error, base_path: &Path) -> Option<(PathBuf, u32)> {
    let base = base_path.canonicalize().ok()?;
    let framework = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").canonicalize().ok();
    let mut trace = error.trace.as_deref()?.clone();
    trace.resolve();

    for symbol in trace.frames().iter().flat_map(backtrace::BacktraceFrame::symbols) {
        let (Some(file), Some(line)) = (symbol.filename(), symbol.lineno()) else {
            continue;
        };
        let Ok(path) = base.join(file).canonicalize() else {
            continue;
        };
        let Ok(relative) = path.strip_prefix(&base) else {
            continue;
        };
        if relative.starts_with("vendor")
            || relative.starts_with("target")
            || framework.as_ref().is_some_and(|framework| path.starts_with(framework))
        {
            continue;
        }
        if std::fs::read_to_string(&path).is_ok_and(|source| line > 0 && line as usize <= source.lines().count()) {
            return Some((relative.to_path_buf(), line));
        }
    }

    None
}

/// A source file's contents, when it's on disk.
fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn source_panel(title: &str, source: Option<&str>, display_path: &str, line: Option<usize>, language: &str) -> String {
    let location = line.map_or_else(|| display_path.to_owned(), |line| format!("{display_path}:{line}"));
    let mut panel = format!(
        r#"<div class="flex flex-col gap-3"><h2 class="text-lg font-semibold">{}</h2><details open class="source-panel rounded-lg border border-neutral-200 dark:border-white/10 overflow-hidden shadow-xs"><summary class="flex items-center gap-3 bg-white dark:bg-white/3 font-mono text-xs"><span class="source-dot bg-rose-500" aria-hidden="true"></span><span>{}</span></summary>"#,
        escape(title),
        escape(&location),
    );
    let source = line.zip(source);
    if let Some((line, source)) = source.filter(|(line, source)| *line > 0 && *line <= source.lines().count()) {
        let first = line.saturating_sub(5).max(1);
        let _ = write!(
            panel,
            r#"<div data-language="{}" class="source-code text-sm bg-neutral-50 border-t border-neutral-100 dark:bg-neutral-900 dark:border-white/10"><pre><code>"#,
            escape(language)
        );
        for (number, text) in source.lines().enumerate().map(|(index, text)| (index + 1, text)) {
            if number < first || number > first + 16 {
                continue;
            }
            let current = if number == line { r#" aria-current="true""# } else { "" };
            let _ = write!(
                panel,
                "<span class=\"source-line\"{current}><span class=\"line-number\">{number}</span>{}</span>",
                escape(text),
            );
        }
        panel.push_str("</code></pre></div>");
    } else {
        panel.push_str(
            r#"<p class="source-unavailable text-sm text-neutral-500 dark:text-neutral-400">Source unavailable.</p>"#,
        );
    }
    panel.push_str("</details></div>");
    panel
}

fn rows(title: &str, rows: &[(&str, String)]) -> String {
    let mut section = format!(
        r#"<div class="flex flex-col gap-3"><h2 class="text-lg font-semibold text-neutral-900 dark:text-white">{}</h2><dl>"#,
        escape(title),
    );
    for (key, value) in rows {
        let _ = write!(
            section,
            r#"<div class="context-row flex items-baseline gap-2 text-sm font-mono"><dt class="uppercase text-neutral-500 dark:text-neutral-400">{}</dt><div class="context-rule grow border-b-2 border-dotted border-neutral-300 dark:border-white/20" aria-hidden="true"></div><dd class="text-neutral-900 dark:text-white">{}</dd></div>"#,
            escape(key),
            escape(value),
        );
    }
    section.push_str("</dl></div>");
    section
}
