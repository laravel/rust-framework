//! What browser tests leave behind: screenshots, and traces of failed tests,
//! in `target/browser-tests/<test>/`, where CI can collect them.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::browser::Trace;

#[derive(Debug)]
pub(super) struct Artifacts {
    directory: PathBuf,
    trace: Trace,
    /// How many browser windows the test opened, to number their traces.
    windows: AtomicUsize,
}

impl Artifacts {
    /// A test's artifacts, without those a previous run of it left.
    pub(super) fn new(test: &str, trace: Trace) -> Self {
        let directory = root().join(test.replace("::", "__"));
        let _ = std::fs::remove_dir_all(&directory);
        Self {
            directory,
            trace,
            windows: AtomicUsize::new(0),
        }
    }

    /// Where a new browser window's trace goes, unless traces are off.
    pub(super) fn trace(&self) -> Option<PathBuf> {
        if self.trace == Trace::Off {
            return None;
        }
        let window = self.windows.fetch_add(1, Ordering::Relaxed) + 1;
        self.path(&format!("trace-{window}.zip"))
    }

    /// Where a screenshot goes: `<name>.png`, or numbered after it for a
    /// name that's taken, unless `replace` is set.
    pub(super) fn screenshot(&self, name: &str, replace: bool) -> Option<PathBuf> {
        let mut path = self.path(&format!("{name}.png"))?;
        let mut number = 1;
        while !replace && path.exists() {
            number += 1;
            path = self.directory.join(format!("{name}-{number}.png"));
        }
        Some(path)
    }

    /// A path in the test's directory, creating it.
    fn path(&self, file: &str) -> Option<PathBuf> {
        std::fs::create_dir_all(&self.directory).ok()?;
        Some(self.directory.join(file))
    }

    /// Keep traces only as the setting says, and point at what a failed
    /// test left, on its output and in a GitHub Actions job summary.
    pub(super) fn finish(&self, failed: bool) {
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        let mut files: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|file| {
                // A passing test keeps only the screenshots it took, and
                // traces when they're always kept.
                let discard = !failed
                    && (file.starts_with("failure")
                        || (self.trace == Trace::RetainOnFailure && file.starts_with("trace-")));
                !(discard && std::fs::remove_file(self.directory.join(file)).is_ok())
            })
            .collect();
        if files.is_empty() {
            let _ = std::fs::remove_dir(&self.directory);
            return;
        }
        if !failed {
            return;
        }

        files.sort();
        let directory = display(&self.directory);
        let mut note = format!("\nThe browser test left {directory}:");
        for file in &files {
            let _ = write!(note, "\n  {file}");
        }
        if files.iter().any(|file| file.starts_with("trace-")) {
            note.push_str("\nOpen a trace with `npx playwright show-trace <file>`.");
        }
        // Captured, so it's shown with the test's failure.
        eprintln!("{note}");

        if let Some(summary) = std::env::var_os("GITHUB_STEP_SUMMARY")
            && let Ok(mut summary) = std::fs::OpenOptions::new().append(true).open(summary)
        {
            let _ = writeln!(
                summary,
                "- Browser test artifacts: `{directory}` ({})",
                files.join(", ")
            );
        }
    }
}

/// Where the test binary's target directory keeps browser test files:
/// binaries are in `target/<profile>/deps`.
pub(super) fn root() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|executable| Some(executable.parent()?.parent()?.parent()?.join("browser-tests")))
        .unwrap_or_else(|| std::env::temp_dir().join("laravel-browser-tests"))
}

/// A path as a person would type it: relative to the working directory, as
/// `cargo test` runs in the package's.
pub(super) fn display(path: &Path) -> String {
    let relative = std::env::current_dir()
        .ok()
        .and_then(|current| path.strip_prefix(current).ok().map(Path::to_path_buf));
    relative.as_deref().unwrap_or(path).display().to_string()
}
