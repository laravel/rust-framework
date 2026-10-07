//! Bounded user formatting shared by the human and Cloud formats.

use std::cell::Cell;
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
