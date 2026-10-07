//! What failed browser tests leave behind: screenshots and traces, in
//! `target/browser-tests/<test>/`.
//!
//! These run tests through the attribute's runner directly, to see what's
//! left once a test has failed or passed. They return early where browser
//! tests skip, without Playwright.

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::time::Duration;

use laravel::Application;
use laravel::config::browser::Trace;
use laravel::testing::browser::{__run, VisitsPages};

use super::{app, configure, failure, impatient, order, panic_message};

/// Where a test run as `name` leaves its files.
fn artifacts(name: &str) -> PathBuf {
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("..");
    target.join("browser-tests").join(name.replace("::", "__"))
}

/// How a browser test run directly went.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// Playwright or its browser isn't installed.
    Skipped,
    Passed,
    Failed(String),
}

impl Outcome {
    /// The failure's message, or `None` when browser tests skip here.
    fn failure(self) -> Option<String> {
        match self {
            Self::Failed(message) => Some(message),
            Self::Skipped => None,
            Self::Passed => panic!("the test should fail"),
        }
    }

    /// Whether the test passed, `false` when browser tests skip here.
    fn passed(self) -> bool {
        match self {
            Self::Passed => true,
            Self::Skipped => false,
            Self::Failed(message) => panic!("the test should pass, but failed: {message}"),
        }
    }
}

/// Run a browser test through the attribute's runner. The runner only calls
/// the test once the browser has launched, so a test that never ran was
/// skipped.
fn run<F: Future<Output = ()>>(
    name: &'static str,
    create: fn() -> Application,
    test: impl FnOnce(Application) -> F,
) -> Outcome {
    let ran = Cell::new(false);
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        __run(name, create, |app| {
            ran.set(true);
            test(app)
        });
    }));
    match result {
        Err(panic) => Outcome::Failed(panic_message(&*panic)),
        Ok(()) if ran.get() => Outcome::Passed,
        Ok(()) => Outcome::Skipped,
    }
}

#[test]
fn failed_steps_keep_a_screenshot_and_trace() {
    let Some(message) = run("diagnostics::failed_step", impatient, |app| async move {
        app.visit("/broken.html").assert_see("Something else");
    })
    .failure() else {
        return;
    };

    let directory = "target/browser-tests/diagnostics__failed_step";
    assert!(
        message.contains("\n  console:\n    console.log: Booted (/broken.html:"),
        "{message}"
    );
    assert!(
        message.contains(&format!("\n  screenshot: {directory}/failure.png")),
        "{message}"
    );
    assert!(
        message.contains(&format!("\n  trace: {directory}/trace-1.zip")),
        "{message}"
    );
    assert!(artifacts("diagnostics::failed_step").join("failure.png").is_file());
    assert!(artifacts("diagnostics::failed_step").join("trace-1.zip").is_file());
}

#[test]
fn other_failures_keep_each_open_pages_screenshot() {
    let Some(message) = run("diagnostics::other_failure", app, |app| async move {
        let page = app.visit("/elements.html");
        page.assert_see("Apples");
        assert_eq!(page.text("@total"), "$13");
    })
    .failure() else {
        return;
    };

    assert!(message.contains("left: \"$12\""), "{message}");
    assert!(artifacts("diagnostics::other_failure").join("failure.png").is_file());
    assert!(artifacts("diagnostics::other_failure").join("trace-1.zip").is_file());
}

#[test]
fn passing_tests_keep_only_their_own_screenshots() {
    let passed = run("diagnostics::passing", impatient, |app| async move {
        let page = app.visit("/elements.html");
        // Named like the harness's own files, which a passing test discards.
        page.screenshot("elements")
            .screenshot("failure-modal")
            .screenshot("trace-view");
        let _ = failure(|| {
            page.assert_see("Nothing like this");
        });
    });
    if !passed.passed() {
        return;
    }

    let directory = artifacts("diagnostics::passing");
    let mut files: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["elements.png", "failure-modal.png", "trace-view.png"]);
}

#[test]
fn traces_can_be_kept_or_not_recorded() {
    let traced = || {
        configure()
            .with_config(|config, _| config.browser.trace = Trace::On)
            .create()
    };
    let passed = run("diagnostics::traced", traced, |app| async move {
        app.visit("/elements.html").assert_see("Apples");
    });
    if !passed.passed() {
        return;
    }
    assert!(artifacts("diagnostics::traced").join("trace-1.zip").is_file());

    let untraced = || {
        configure()
            .with_config(|config, _| {
                config.browser.trace = Trace::Off;
                config.browser.timeout = Duration::from_millis(300);
            })
            .create()
    };
    run("diagnostics::untraced", untraced, |app| async move {
        app.visit("/elements.html").assert_see("Something else");
    })
    .failure()
    .expect("browser tests ran");
    assert!(!artifacts("diagnostics::untraced").join("trace-1.zip").exists());
    assert!(artifacts("diagnostics::untraced").join("failure.png").is_file());
}

#[test]
fn popups_the_page_opens_close_with_its_window() {
    let traced = || {
        configure()
            .with_config(|config, _| config.browser.trace = Trace::On)
            .create()
    };
    let passed = run("diagnostics::popup", traced, |app| async move {
        let page = app.visit("/popup.html");
        page.click("Open elements");
        // Time for the popup to open before the window closes.
        page.script::<()>("new Promise((resolve) => setTimeout(resolve, 500))");
    });
    if !passed.passed() {
        return;
    }

    // The window closed, so its trace was saved, though a popup was open.
    assert!(artifacts("diagnostics::popup").join("trace-1.zip").is_file());
}

#[test]
fn tests_run_in_the_applications_scope() {
    // `url::route` needs the application's context, as in a request.
    let outcome = run("diagnostics::scoped", app, |_app| async move {
        assert!(laravel::url::route(order, 7).unwrap().ends_with("/orders/7"));
    });

    assert!(outcome == Outcome::Passed || outcome == Outcome::Skipped, "{outcome:?}");
}

#[test]
fn tests_failing_with_an_error_keep_their_trace() {
    let returned = __run("diagnostics::err_result", app, |app| async move {
        app.visit("/elements.html").assert_see("Apples");
        Err::<(), _>("the order wasn't saved")
    });
    // Skipped without Playwright, as `Ok`.
    if returned.is_ok() {
        return;
    }

    assert!(artifacts("diagnostics::err_result").join("trace-1.zip").is_file());
}

#[laravel::test(browser, app = app)]
async fn pausing_needs_the_browsers_window(app: Application) {
    let message = failure(|| {
        app.visit("/elements.html").pause();
    });

    assert!(message.contains("`pause` needs the browser's window"), "{message}");
}
