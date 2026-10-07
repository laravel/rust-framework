//! What failed browser tests leave behind: screenshots and traces, in
//! `target/browser-tests/<test>/`.
//!
//! These run tests through the attribute's runner directly, to see what's
//! left once a test has failed or passed.

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::time::Duration;

use laravel::Application;
use laravel::config::browser::Trace;
use laravel::testing::browser::{__run, VisitsPages};

use super::{app, configure, failure};

/// Where a test run as `name` leaves its files.
fn artifacts(name: &str) -> PathBuf {
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("..");
    target.join("browser-tests").join(name.replace("::", "__"))
}

/// Run a browser test, returning its panic's message, or `None` when it
/// passed or was skipped without Playwright.
fn run<F: Future<Output = ()>>(
    name: &'static str,
    create: fn() -> Application,
    test: impl FnOnce(Application) -> F,
) -> Option<String> {
    let panic = std::panic::catch_unwind(AssertUnwindSafe(|| __run(name, create, test))).err()?;
    Some(panic.downcast_ref::<String>().cloned().unwrap_or_default())
}

/// Whether browser tests run here: they skip without Playwright.
fn browsers_run() -> bool {
    run("diagnostics::probe", app, |app| async move {
        let _ = app.visit("/elements.html").url();
        panic!("probed");
    })
    .is_some()
}

fn impatient() -> Application {
    configure()
        .with_config(|config, _| config.browser.timeout = Duration::from_millis(300))
        .create()
}

#[test]
fn failed_steps_keep_a_screenshot_and_trace() {
    if !browsers_run() {
        return;
    }

    let message = run("diagnostics::failed_step", impatient, |app| async move {
        app.visit("/broken.html").assert_see("Something else");
    })
    .expect("the test should fail");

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
    if !browsers_run() {
        return;
    }

    let message = run("diagnostics::other_failure", app, |app| async move {
        let page = app.visit("/elements.html");
        page.assert_see("Apples");
        assert_eq!(page.text("@total"), "$13");
    })
    .expect("the test should fail");

    assert!(message.contains("left: \"$12\""), "{message}");
    assert!(artifacts("diagnostics::other_failure").join("failure.png").is_file());
    assert!(artifacts("diagnostics::other_failure").join("trace-1.zip").is_file());
}

#[test]
fn passing_tests_keep_only_their_own_screenshots() {
    if !browsers_run() {
        return;
    }

    let passed = run("diagnostics::passing", impatient, |app| async move {
        let page = app.visit("/elements.html");
        page.screenshot("elements");
        let _ = failure(|| {
            page.assert_see("Nothing like this");
        });
    });

    assert_eq!(passed, None);
    let directory = artifacts("diagnostics::passing");
    let mut files: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["elements.png"]);
}

#[test]
fn traces_can_be_kept_or_not_recorded() {
    if !browsers_run() {
        return;
    }

    let traced = || {
        configure()
            .with_config(|config, _| config.browser.trace = Trace::On)
            .create()
    };
    run("diagnostics::traced", traced, |app| async move {
        app.visit("/elements.html").assert_see("Apples");
    });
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
    });
    assert!(!artifacts("diagnostics::untraced").join("trace-1.zip").exists());
    assert!(artifacts("diagnostics::untraced").join("failure.png").is_file());
}

#[test]
fn popups_the_page_opens_close_with_its_window() {
    if !browsers_run() {
        return;
    }

    let traced = || {
        configure()
            .with_config(|config, _| config.browser.trace = Trace::On)
            .create()
    };
    run("diagnostics::popup", traced, |app| async move {
        let page = app.visit("/popup.html");
        page.click("Open elements");
        // Time for the popup to open before the window closes.
        page.script::<()>("new Promise((resolve) => setTimeout(resolve, 500))");
    });

    // The window closed, so its trace was saved, though a popup was open.
    assert!(artifacts("diagnostics::popup").join("trace-1.zip").is_file());
}

#[laravel::test(browser, app = app)]
async fn pausing_needs_the_browsers_window(app: Application) {
    let message = failure(|| {
        app.visit("/elements.html").pause();
    });

    assert!(message.contains("`pause` needs the browser's window"), "{message}");
}
