use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cliclack::Theme;

struct ProgressTheme;
impl Theme for ProgressTheme {}

/// Updates the presentation of an automatically advanced progress bar.
///
/// Passed by value to each `Console::progress_each` callback so it can move
/// into an async block. The helper controls advancing and finishing. Updates
/// have no effect after the bar finishes, fails or is cancelled.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// console.progress_each("Importing records", ["users", "orders"], |name, mut progress| async move {
///     progress.with_message(format!("Importing {name}")).with_hint("Please wait...");
///     tokio::task::yield_now().await;
///     Ok(())
/// }).await?;
/// # Ok(()) }
/// ```
pub struct ProgressUpdate {
    state: Arc<State>,
}

struct State {
    display: Option<cliclack::ProgressBar>,
    length: Option<u64>,
    position: AtomicU64,
    presentation: Mutex<Presentation>,
}

struct Presentation {
    message: String,
    hint: String,
    active: bool,
}

impl ProgressUpdate {
    pub(super) fn new(display: Option<cliclack::ProgressBar>, length: Option<u64>, message: String) -> Self {
        Self {
            state: Arc::new(State {
                display,
                length,
                position: AtomicU64::new(0),
                presentation: Mutex::new(Presentation {
                    message,
                    hint: String::new(),
                    active: true,
                }),
            }),
        }
    }

    pub(super) fn copy(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }

    /// Update the active label and return this updater for chaining.
    /// Captured and redirected output still writes only start and finish lines.
    pub fn with_message(&mut self, message: impl Into<String>) -> &mut Self {
        self.update(Some(message.into()), None);
        self
    }

    /// Display a subdued hint below the progress bar. An empty string clears it.
    /// See [`ProgressUpdate`] for a chaining example.
    pub fn with_hint(&mut self, hint: impl Into<String>) -> &mut Self {
        self.update(None, Some(hint.into()));
        self
    }

    /// The current completed count. At callback entry, this excludes the current item.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.state.position.load(Ordering::Relaxed)
    }

    /// The total number of items, or `None` for a spinner.
    #[must_use]
    pub fn length(&self) -> Option<u64> {
        self.state.length
    }

    fn update(&self, message: Option<String>, hint: Option<String>) {
        let (message, hint) = {
            let mut presentation = self
                .state
                .presentation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !presentation.active {
                return;
            }
            if let Some(message) = message {
                presentation.message = message;
            }
            if let Some(hint) = hint {
                presentation.hint = hint;
            }
            (presentation.message.clone(), presentation.hint.clone())
        };
        if let Some(display) = &self.state.display {
            // Hints are literal template text; braces must not become indicatif fields...
            let mut template = match self.state.length {
                Some(_) => ProgressTheme.default_progress_template(),
                None => ProgressTheme.default_spinner_template(),
            };
            if !hint.is_empty() {
                let hint = console::Style::new().dim().apply_to(hint).to_string();
                let hint = hint.replace('{', "{{").replace('}', "}}");
                let hint = hint
                    .lines()
                    .map(|line| format!("│  {line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                template.push('\n');
                template.push_str(&hint);
            }
            display.clone().with_template(&template).start(message);
        }
    }

    pub(super) fn advance(&self, amount: u64) {
        if let Some(length) = self.state.length {
            let position = self.position().saturating_add(amount).min(length);
            self.state.position.store(position, Ordering::Relaxed);
            if let Some(display) = &self.state.display {
                display.set_position(position);
            }
        }
    }

    pub(super) fn message(&self) -> String {
        self.state
            .presentation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .message
            .clone()
    }

    pub(super) fn close(&self) {
        self.state
            .presentation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active = false;
    }
}

impl std::fmt::Debug for ProgressUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (message, hint) = {
            let presentation = self
                .state
                .presentation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (presentation.message.clone(), presentation.hint.clone())
        };
        f.debug_struct("ProgressUpdate")
            .field("message", &message)
            .field("hint", &hint)
            .field("position", &self.position())
            .field("length", &self.length())
            .finish_non_exhaustive()
    }
}
