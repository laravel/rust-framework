//! What browser tests leave behind: screenshots, and traces of failed tests,
//! in `target/browser-tests/<test>/`, where CI can collect them.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::config::browser::Trace;

#[derive(Debug)]
pub(super) struct Artifacts {
    directory: PathBuf,
    trace: Trace,
    /// How many browser windows the test opened, to number their traces.
    windows: AtomicUsize,
    /// How many failure screenshots the test took, to number them.
    failures: AtomicUsize,
    /// The files the harness handed out, which a passing test doesn't keep.
    disposable: Mutex<Vec<(Kind, PathBuf)>>,
}

/// What the harness made a file for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A failure's screenshot, kept only when the test fails.
    Failure,
    /// A window's trace, kept as the `trace` setting says.
    Trace,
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
            failures: AtomicUsize::new(0),
            disposable: Mutex::new(Vec::new()),
        }
    }

    /// Where a new browser window's trace goes, unless traces are off.
    pub(super) fn trace(&self) -> Option<PathBuf> {
        if self.trace == Trace::Off {
            return None;
        }
        let window = self.windows.fetch_add(1, Ordering::Relaxed) + 1;
        let path = self.path(&format!("trace-{window}.zip"))?;
        self.handed_out(Kind::Trace, &path);
        Some(path)
    }

    /// Where a screenshot the test takes goes: `<name>.png`, kept whether
    /// the test passes or not.
    pub(super) fn screenshot(&self, name: &str) -> Option<PathBuf> {
        self.path(&format!("{name}.png"))
    }

    /// Where a failure's screenshot goes: `failure.png`, then numbered.
    pub(super) fn failure(&self) -> Option<PathBuf> {
        let file = match self.failures.fetch_add(1, Ordering::Relaxed) {
            0 => "failure.png".to_owned(),
            taken => format!("failure-{}.png", taken + 1),
        };
        let path = self.path(&file)?;
        self.handed_out(Kind::Failure, &path);
        Some(path)
    }

    fn handed_out(&self, kind: Kind, path: &Path) {
        let mut disposable = self.disposable.lock().unwrap_or_else(PoisonError::into_inner);
        disposable.push((kind, path.to_path_buf()));
    }

    /// A path in the test's directory, creating it.
    fn path(&self, file: &str) -> Option<PathBuf> {
        std::fs::create_dir_all(&self.directory).ok()?;
        Some(self.directory.join(file))
    }

    /// Keep failure screenshots and traces only as the test's outcome and
    /// the setting say, and point at what a failed test left, on its output
    /// and in a GitHub Actions job summary.
    pub(super) fn finish(&self, failed: bool) {
        let disposable = std::mem::take(&mut *self.disposable.lock().unwrap_or_else(PoisonError::into_inner));
        if !failed {
            for (kind, path) in &disposable {
                if *kind == Kind::Failure || self.trace == Trace::RetainOnFailure {
                    let _ = std::fs::remove_file(path);
                }
            }
        }

        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        let mut files: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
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
        if disposable
            .iter()
            .any(|(kind, path)| *kind == Kind::Trace && path.exists())
        {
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
