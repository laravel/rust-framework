//! Bounded user formatting shared by the human and Cloud formats.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::cell::Cell;
use std::error::Error;
use std::fmt::{self, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(super) const LIMIT: usize = 262_144;

thread_local! {
    static FORMATTING: Cell<bool> = const { Cell::new(false) };
}

/// A panic caught by the formatter belongs to its fallback, not the panic hook.
pub(super) fn is_formatting() -> bool {
    FORMATTING.try_with(Cell::get).unwrap_or(false)
}

pub(super) struct FormattingGuard(bool);

impl FormattingGuard {
    pub(super) fn enter() -> Self {
        let previous = is_formatting();
        // During thread teardown there is no live flag to update.
        let _ = FORMATTING.try_with(|flag| flag.set(true));
        Self(previous)
    }
}

impl Drop for FormattingGuard {
    fn drop(&mut self) {
        // During thread teardown there is no live flag to restore.
        let _ = FORMATTING.try_with(|flag| flag.set(self.0));
    }
}

pub(super) fn chars(value: &str, limit: usize) -> &str {
    let end = value.char_indices().nth(limit).map_or(value.len(), |(index, _)| index);
    &value[..end]
}

struct Bounded {
    output: String,
    left: usize,
    full: bool,
}

impl Bounded {
    fn new(limit: usize) -> Self {
        Self {
            output: String::new(),
            left: limit,
            full: false,
        }
    }
}

impl fmt::Write for Bounded {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let prefix = chars(value, self.left);
        self.output.push_str(prefix);
        self.left -= prefix.chars().count();
        if prefix.len() != value.len() {
            self.full = true;
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

pub(super) fn render(value: &impl fmt::Debug, limit: usize) -> String {
    let name = std::any::type_name_of_val(value);
    let unprintable = || format!("[unprintable {name}]");
    if std::thread::panicking() {
        return unprintable();
    }
    let _formatting = FormattingGuard::enter();
    let mut writer = Bounded::new(limit);
    match catch_unwind(AssertUnwindSafe(|| write!(&mut writer, "{value:?}"))) {
        Ok(Ok(())) => writer.output,
        Ok(Err(_)) if writer.full => writer.output,
        _ => unprintable(),
    }
}

pub(super) fn json(value: &serde_json::Value, limit: usize) -> String {
    let mut writer = Bounded::new(limit);
    // Owned JSON invokes no user callbacks; a full buffer keeps its prefix.
    let _ = write!(&mut writer, "{value}");
    writer.output
}

/// Display only captured traces, including inside a panic hook where user
/// formatting is forbidden. Backtrace's formatter is owned by the standard library.
pub(crate) fn backtrace(value: &Backtrace) -> Option<String> {
    if value.status() != BacktraceStatus::Captured {
        return None;
    }
    let mut writer = Bounded::new(32 * 1024);
    // A full buffer retains its prefix, as it does for JSON.
    let _ = write!(&mut writer, "{value}");
    Some(writer.output)
}

/// The first IO error owns the OS code, even if it has no raw code.
pub(crate) fn error_code<'a>(chain: impl Iterator<Item = &'a (dyn Error + 'static)>) -> Option<i32> {
    // Bound source traversal too: user error chains can contain cycles.
    chain
        .take(1000)
        .find_map(|error| error.downcast_ref::<std::io::Error>())
        .and_then(std::io::Error::raw_os_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backtrace_display_is_bounded_and_disabled_traces_are_omitted() {
        assert!(backtrace(&Backtrace::disabled()).is_none());
        let trace = backtrace(&Backtrace::force_capture()).unwrap();
        assert!(!trace.is_empty());
        assert!(trace.chars().count() <= 32 * 1024);
        let mut writer = Bounded::new(3);
        assert!(writer.write_str("é雪😀x").is_err());
        assert_eq!(writer.output, "é雪😀");
    }

    #[test]
    fn os_codes_come_from_the_first_io_error() {
        let first = std::io::Error::other("no raw code");
        let second = std::io::Error::from_raw_os_error(2);
        let errors: [&(dyn Error + 'static); 2] = [&first, &second];
        assert_eq!(error_code(errors.into_iter()), None);
        assert_eq!(error_code(std::iter::once(&second as &(dyn Error + 'static))), Some(2));
    }
}
