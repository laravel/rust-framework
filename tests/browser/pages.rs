//! The steps pages take: navigation, interaction and assertions.

use std::time::{Duration, Instant};

use laravel::Application;
use laravel::testing::browser::{VisitsPages, css, label, role, test_id, text};

use super::{app, configure, failure, impatient, order};

#[laravel::test(browser, app = app)]
async fn forms_are_filled_and_submitted(app: Application) {
    app.visit("/form.html")
        .assert_title("Sign up")
        .assert_value("Name", "Taylor")
        .clear("Name")
        .fill("Name", "Abigail")
        .select("Plan", "Pro")
        .uncheck("Subscribe")
        .check("I agree to the terms")
        .radio("size", "large")
        .fill("Search…", "mugs")
        .assert_disabled("Archive")
        .assert_enabled("Sign up")
        .press("Sign up")
        .assert_path_is("/summary.html")
        .assert_title("Summary")
        .assert_query_string_has("plan", "pro")
        .assert_query_string_missing("subscribe")
        .assert_see("name=Abigail, plan=pro, terms=on, size=large, query=mugs");
}

#[laravel::test(browser, app = app)]
async fn fields_are_read_and_checked(app: Application) {
    let page = app.visit("/form.html");

    page.assert_checked("Subscribe")
        .assert_not_checked("I agree to the terms")
        .assert_checked("Small")
        .radio("size", "Large")
        .assert_checked("Large")
        .assert_not_checked("Small");

    assert_eq!(page.value("Name"), "Taylor");
}

#[laravel::test(browser, app = app)]
async fn content_is_asserted_and_read(app: Application) {
    let page = app.visit("/elements.html");

    page.assert_visible("Apples")
        .assert_visible(role("heading", "Billing"))
        .assert_missing("Hidden text")
        .assert_missing("#secret")
        .assert_count(css("li"), 3)
        .hover("Plans")
        .assert_visible("More about plans")
        .fill("Search", "mugs")
        .keys("Search", "Enter")
        .assert_see("Searched for mugs");

    assert_eq!(page.text(test_id("total")), "$12");
    assert_eq!(page.text("@total"), "$12");
    assert_eq!(page.script::<String>("document.title"), "Elements");
    assert_eq!(page.script::<u32>("Promise.resolve(6 * 7)"), 42);
}

#[laravel::test(browser, app = impatient)]
async fn steps_are_scoped_within_an_element(app: Application) {
    let page = app.visit("/elements.html");
    let message = failure(|| {
        page.fill("Name", "Taylor");
    });
    assert!(
        message.contains(r#"2 elements match the field labelled "Name""#),
        "{message}"
    );

    let billing = css("[data-slot=card]").has(role("heading", "Billing"));
    page.within(billing.clone())
        .fill("Name", "Taylor")
        .press("Save")
        .assert_see("Saved");
    page.within(css("section").nth(0)).assert_dont_see("Saved");
    page.assert_value(label("Name").nth(1), "Taylor");

    let message = failure(|| {
        page.within(billing).assert_see("Profile");
    });
    assert!(
        message.contains(r#"expected to see "Profile" within css("[data-slot=card]").has(role("heading", "Billing")), but it didn't appear within 300ms."#),
        "{message}"
    );
}

#[laravel::test(browser, app = app)]
async fn pages_navigate(app: Application) {
    app.visit("/elements.html")
        .click("Sign up")
        .assert_url_is("/form.html")
        .back()
        .assert_path_is("/elements.html")
        .forward()
        .assert_title("Sign up")
        .navigate("/orders/7")
        .assert_route(order, 7)
        .assert_see("Order 7")
        .navigate("/elements.html")
        .click("Click me")
        .assert_see("Clicked")
        .refresh()
        .assert_dont_see("Clicked");
}

#[laravel::test(browser, app = app)]
async fn javascript_errors_fail_the_step(app: Application) {
    let page = app.visit("/broken.html");

    let message = failure(|| {
        page.click("Break");
    });
    assert!(
        message
            .contains("The page had JavaScript errors:\n    Uncaught ReferenceError: missingFunction is not defined"),
        "{message}"
    );

    let message = failure(|| {
        page.click("Warn");
    });
    assert!(
        message.contains("console.error: Deprecated: use the new API (/broken.html"),
        "{message}"
    );
}

#[laravel::test(browser, app = app)]
async fn javascript_errors_can_be_allowed(app: Application) {
    app.visit("/broken.html")
        .allow_javascript_errors()
        .click("Break")
        .assert_see("Ready");

    app.visit("/broken.html")
        .allow_console("Deprecated")
        .click("Warn")
        .assert_see("Ready");
}

#[laravel::test(browser, app = app)]
async fn javascript_errors_after_the_last_step_fail_the_test(app: Application) {
    let message = failure(|| {
        let page = app.visit("/broken.html");
        // Reading doesn't check for errors, so only closing the page finds this one.
        page.script::<()>(
            "setTimeout(() => { throw new Error('too late') }); new Promise((resolve) => setTimeout(resolve, 100))",
        );
    });

    assert!(message.contains("Uncaught Error: too late"), "{message}");
    assert!(
        message.contains("They happened after the page's last step."),
        "{message}"
    );
    // With the diagnostics of any other failure.
    assert!(message.contains("\n  page: http://127.0.0.1:"), "{message}");
    assert!(message.contains("\n  screenshot: "), "{message}");
}

#[laravel::test(browser, app = app)]
async fn other_sites_are_blocked_unless_faked(app: Application) {
    app.visit("/network.html").assert_see("Offline");

    app.visit("/network.html")
        .fake_url(
            "https://api.example.com/**",
            r#"{ "text": "Simplicity is sophistication." }"#,
        )
        .assert_see("Simplicity is sophistication.");
}

#[laravel::test(browser, app = app)]
async fn tabs_share_storage_but_visits_dont(app: Application) {
    let page = app.visit("/storage.html");
    page.press("Use dark").assert_see("Theme: dark");

    page.open_tab("/storage.html").assert_see("Theme: dark");
    page.assert_see("Theme: dark");
    app.visit("/storage.html").assert_see("Theme: none");
}

/// An application whose steps wait two seconds, to time a failure: one
/// deadline takes about two seconds, and two would take nearly four.
fn patient() -> Application {
    configure()
        .with_config(|config, _| config.browser.timeout = Duration::from_secs(2))
        .create()
}

#[laravel::test(browser, app = patient)]
async fn scoped_assertions_wait_once(app: Application) {
    let page = app.visit("/late.html");
    page.assert_see("Waiting");

    // The scope appears after 1.9s; the text never does.
    let started = Instant::now();
    let message = failure(|| {
        page.within(css("#late")).assert_see("Never");
    });

    assert!(
        message.contains(r##"expected to see "Never" within css("#late"), but it didn't appear within 2s."##),
        "{message}"
    );
    // Finding the scope and the assertion share one deadline.
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[laravel::test(browser, app = impatient)]
async fn hints_follow_how_elements_are_found(app: Application) {
    let page = app.visit("/form.html");

    // Radio groups are found by their name as a value, not read as CSS.
    let message = failure(|| {
        page.radio("options[size]", "huge");
    });
    assert!(
        message.contains(r#"the radio button "options[size]" with the value "huge""#),
        "{message}"
    );
    assert!(!message.contains("read as CSS"), "{message}");

    // A name inside `has` that reads as CSS still gets the hint.
    let message = failure(|| {
        page.click(css("label").has("Plan *"));
    });
    assert!(message.contains(r#"use `text("Plan *")`"#), "{message}");
}

#[laravel::test(browser, app = impatient)]
async fn names_that_arent_valid_css_are_names(app: Application) {
    app.visit("/form.html")
        .fill("Notes (optional)", "Leave at the door")
        .assert_value("Notes (optional)", "Leave at the door")
        .press("Save (draft)")
        .assert_see("Draft saved")
        .within(css("form"))
        .click(css("button").has("Draft saved"));
}

#[laravel::test(browser, app = app)]
async fn scoped_pages_assert_on_the_page_once_their_scope_is_gone(app: Application) {
    app.visit("/elements.html")
        .within(css("ul"))
        .assert_see("Apples")
        .navigate("/form.html")
        .assert_path_is("/form.html")
        .assert_title("Sign up")
        .assert_dont_see("Apples")
        .assert_missing("Pears")
        .assert_count(css("li"), 0);
}

#[laravel::test(browser, app = app)]
async fn nth_counts_only_visible_elements(app: Application) {
    // A hidden "Docs" link comes first, as in a collapsed mobile menu.
    app.visit("/elements.html")
        .assert_count(text("Docs"), 2)
        .click(text("Docs").nth(1))
        .assert_see("Second docs");
}

#[laravel::test(browser, app = app)]
async fn files_attach_to_inputs_found_as_fields(app: Application) {
    let page = app.visit("/form.html");
    page.attach("Photo", "notes.txt");

    let name: String = page.script("document.querySelector('[aria-label=Photo]').files[0].name");
    assert_eq!(name, "notes.txt");
}

#[laravel::test(browser, app = app)]
async fn targets_can_require_several_contents(app: Application) {
    // Both cards have a "Name" field: only one has both it and the Billing heading.
    let billing = css("section").has(role("heading", "Billing")).has(text("Name"));
    let page = app.visit("/elements.html");
    page.within(billing.clone()).fill("Name", "Taylor");
    page.assert_value(css("#billing-name"), "Taylor");

    assert_eq!(
        billing.to_string(),
        r#"css("section").has(role("heading", "Billing")).has(text("Name"))"#
    );
}

#[laravel::test(browser, app = patient)]
async fn steps_share_one_deadline(app: Application) {
    let page = app.visit("/late.html");
    page.assert_see("Waiting");

    // The scope appears late; the button never does.
    let started = Instant::now();
    let message = failure(|| {
        page.within(css("#late")).click("Missing");
    });

    assert!(
        message.contains(r#"No visible element matches a button or link named "Missing""#),
        "{message}"
    );
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[laravel::test(browser, app = impatient)]
async fn radio_labels_count_within_their_group(app: Application) {
    // Shipping and billing both have a "Standard" option.
    app.visit("/form.html")
        .radio("billing", "Standard")
        .assert_checked(css("input[name=billing]"))
        .assert_not_checked(css("input[name=shipping]"));
}

#[laravel::test(browser, app = impatient)]
async fn buttons_and_fields_are_enabled_or_not(app: Application) {
    app.visit("/elements.html").assert_enabled("Search");
    app.visit("/form.html")
        .assert_enabled("Sign up")
        .assert_disabled("Archive");
}

#[laravel::test(browser, app = impatient)]
async fn press_only_presses_buttons(app: Application) {
    let page = app.visit("/form.html");

    let message = failure(|| {
        page.press("query");
    });

    assert!(message.contains(r#"the button with the name "query""#), "{message}");
}

#[laravel::test(browser, app = impatient)]
async fn urls_and_origins_are_checked_against_the_application(app: Application) {
    // Relative to the application, not the page's own URL.
    app.visit("/orders/7").assert_url_is("orders/7");

    let message = failure(|| {
        let _ = app.visit("/network.html").allow_network("js.stripe.com");
    });
    assert!(
        message.contains(r#"`allow_network` takes an origin, such as "https://js.stripe.com", not "js.stripe.com""#),
        "{message}"
    );
}

#[laravel::test(browser, app = impatient)]
async fn element_messages_say_where_they_looked(app: Application) {
    let page = app.visit("/elements.html");

    let message = failure(|| {
        page.within(css("section").nth(1)).assert_value("Name", "Taylor");
    });
    assert!(
        message.contains(r#"expected "Name" within css("section").nth(1) to have the value "Taylor""#),
        "{message}"
    );
}

#[laravel::test(browser, app = impatient)]
async fn missing_elements_list_partial_matches(app: Application) {
    let page = app.visit("/elements.html");

    // The name inside `has` is the part that's off, as for a heading with a badge.
    let message = failure(|| {
        page.within(css("[data-slot=card]").has(role("heading", "Bill")))
            .press("Save");
    });
    assert!(
        message.contains("These contain the name, but don't match it exactly:\n    <h2>Billing"),
        "{message}"
    );

    let message = failure(|| {
        page.click("Sign");
    });
    assert!(message.contains("\n    <a href=\"/form.html\">Sign up"), "{message}");

    let message = failure(|| {
        page.click("Nothing like this");
    });
    assert!(!message.contains("These contain the name"), "{message}");
}
