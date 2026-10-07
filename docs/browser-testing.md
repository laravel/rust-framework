# Browser Testing

- [Introduction](#introduction)
- [Installation](#installation)
- [Writing Browser Tests](#writing-browser-tests)
- [Running Browser Tests](#running-browser-tests)
    - [Assets, Vite and SSR](#assets-vite-and-ssr)
    - [Continuous Integration](#continuous-integration)
- [Navigation](#navigation)
- [Interacting With Elements](#interacting-with-elements)
    - [Finding Elements](#finding-elements)
    - [Scoping Steps](#scoping-steps)
- [Available Assertions](#available-assertions)
- [Reading Values](#reading-values)
- [Devices and Browser Options](#devices-and-browser-options)
- [JavaScript Errors](#javascript-errors)
- [Other Sites](#other-sites)
- [Testing Inertia Pages](#testing-inertia-pages)
- [Configuring the Browser](#configuring-the-browser)
- [Debugging Failures](#debugging-failures)

<a name="introduction"></a>
## Introduction

[HTTP tests](testing.md) send requests straight through your application, which makes them fast, but they don't run your frontend. Browser tests drive your application in a real browser with [Playwright](https://playwright.dev), so they test what your users actually see: client-side rendering, forms, navigation and JavaScript.

```rust
use laravel::Application;
use laravel::testing::browser::VisitsPages;

#[laravel::test(browser)]
async fn guests_can_sign_up(app: Application) {
    app.visit("/register")
        .fill("Name", "Taylor Otwell")
        .fill("Email", "taylor@laravel.com")
        .press("Sign up")
        .assert_path_is("/dashboard")
        .assert_see("Welcome, Taylor");
}
```

Each step runs as it's called and waits for the page, such as for an element to appear, so there's no `.await` and no sleeping. When a step fails, the test fails at the step's line, with the page's URL, its recent console output and a screenshot.

<a name="installation"></a>
## Installation

Browser tests run Playwright with Node.js, which Vite already needs. Install Playwright in your application, then the browser it runs:

```shell
npm install --save-dev @playwright/test
npx playwright install chromium
```

Laravel Omega uses the Playwright in your `node_modules`, version 1.51 or later, so `package.json` pins it like any other dependency.

<a name="writing-browser-tests"></a>
## Writing Browser Tests

Mark a test `#[laravel::test(browser)]` and import `VisitsPages`. The test serves its application on a free port of `127.0.0.1` and sets the application's URL to it, so URLs the test builds work in the browser too, signed ones included:

```rust
#[laravel::test(browser)]
async fn invitations_open_from_their_signed_link(app: Application) {
    let url = laravel::url::signed_route(invitations::show, 1).unwrap();

    app.visit(&url).assert_see("Join the team");
}
```

The browser talks to the same application the test holds. Its requests see your [event fakes](testing.md#testing-events), [time travel](testing.md#time-travel) and services, so you can set the stage in the test, then check the result:

```rust
#[laravel::test(browser)]
async fn placing_an_order_sends_a_receipt(app: Application) {
    let events = laravel::event::fake();

    app.visit("/checkout")
        .fill("Email", "taylor@laravel.com")
        .press("Place order")
        .assert_see("Thanks for your order");

    events.assert_dispatched::<OrderPlaced>();
}
```

Like any application test, it uses the skeleton's `app::testing::create`, or the factory you name: `#[laravel::test(browser, app = in_firefox)]`.

Time travel reaches the page too: after `app.travel(..)`, `freeze_time()` or `travel_to(..)`, JavaScript's `Date` in the page returns your application's time, so frontend code and the server agree on what day it is. The page's timers keep running, as your server does, and `travel_back()` returns the page to the present:

```rust
app.travel_to("2030-12-24T18:00:00Z".parse::<Timestamp>()?);

app.visit("/advent").assert_see("Merry Christmas");
```

`visit` returns a `Page`, whose steps return the page again so they chain. Keep it in a variable to take more steps later. A page is a browser window of its own, with its own cookies and storage, and it closes when it's dropped. It opens at its first step, so [options](#devices-and-browser-options) can follow `visit`.

<a name="running-browser-tests"></a>
## Running Browser Tests

Browser tests are ordinary tests, so `cargo test` runs them with the rest. When Node.js, Playwright or the browser isn't installed, they're skipped with a note, and pass:

```text
Browser tests are skipped: Playwright isn't installed in /srv/app: run `npm install --save-dev @playwright/test`, then `npx playwright install chromium`.
Set `CI=true` to fail them instead.
```

When the `CI` environment variable is set, as CI services set it, they fail instead, so a misconfigured pipeline can't pass by skipping them.

Tests running at the same time share one browser, each in a window of its own. [cargo-nextest](https://nexte.st) runs each test in a process of its own; on Unix, its processes share one browser too, which exits with the run.

<a name="assets-vite-and-ssr"></a>
### Assets, Vite and SSR

Pages load your assets as they do in development: from Vite's development server while `npm run dev` is running, and from the build in `public/build` otherwise. Run `npm run build` before running browser tests without Vite. When there are no assets to load, or Vite crashed and left `public/hot` behind, the first visit says so, rather than showing a page without scripts or styles.

[Server-side rendering](inertia.md#server-side-rendering) is off in tests. A test that checks SSR needs a factory that turns it on, and the SSR server running.

<a name="continuous-integration"></a>
### Continuous Integration

In CI, build the assets, install the browser with its system dependencies, and keep what failed tests leave behind:

```yaml
- run: npm ci
- run: npx playwright install --with-deps chromium
- run: npm run build
- run: cargo test
- uses: actions/upload-artifact@v4
  if: failure()
  with:
    name: browser-tests
    path: target/browser-tests
```

On GitHub Actions, failed browser tests also list their files in the job's summary.

<a name="navigation"></a>
## Navigation

```rust
let page = app.visit("/");

page.click("Pricing")
    .assert_path_is("/pricing")
    .back()
    .forward()
    .refresh()
    .navigate("/contact");
```

`open_tab` opens a URL in a new tab of the same window, which shares its cookies and storage:

```rust
let page = app.visit("/cart");
page.press("Add to cart");

page.open_tab("/cart").assert_see("1 item");
```

<a name="interacting-with-elements"></a>
## Interacting With Elements

```rust
app.visit("/settings")
    .fill("Name", "Taylor")
    .clear("Bio")
    .select("Plan", "Pro")
    .check("Send me updates")
    .uncheck("Remember me")
    .radio("size", "large")
    .attach("Avatar", "tests/fixtures/avatar.png")
    .keys("Search", "Enter")
    .hover("Help")
    .click("Learn more")
    .press("Save");
```

`click` clicks anything; `press` only presses buttons. `select` chooses an option by its value or its text. `radio` chooses the radio button in a group with that value, or labelled with it. `attach`'s path is relative to your application's base path. `keys` takes Playwright's key names, such as `Enter`, `Tab` or `Control+A`.

<a name="finding-elements"></a>
### Finding Elements

Steps find elements by what a person would see:

- `click` looks for a button or link with that text, then any element with that text, then one with that `id` or `name`. `press` looks for a button with that text, then a button with that `id` or `name`.
- `fill` and the other field steps look for the field with that label, then that `id` or `name`, then that placeholder.
- Assertions such as `assert_visible` look for that text, then that `id` or `name`.

A name with characters such as `#`, `.`, `[`, `:` or `>` is read as CSS, and `@name` finds the element with `data-testid="name"`. When a name meant as text has one of those characters, say so with `text`; the step's failure suggests it:

```rust
use laravel::testing::browser::{css, label, role, test_id, text};

page.click(text("Total: $12"))
    .fill(label("Email"), "taylor@laravel.com")
    .click(role("tab", "Billing"))
    .click(css("form > button.primary"))
    .assert_visible(test_id("receipt"));
```

`has` narrows a target to elements containing another (each of them, when chained), and `nth` picks one of several on purpose:

```rust
let billing = css("[data-slot=card]").has(role("heading", "Billing"));

page.assert_visible(billing).click(css("li").nth(2));
```

Steps only consider visible elements, except for file inputs, which are often hidden behind a styled button. When several visible elements match, the step fails and lists them, rather than picking one.

<a name="scoping-steps"></a>
### Scoping Steps

When a name appears in several places, scope the steps to one element with `within`. It returns a page whose steps only look inside that element:

```rust
let page = app.visit("/settings");

page.within(css("#password-form"))
    .fill("Password", "secret")
    .press("Save");

page.assert_see("Password updated");
```

`within` takes any target, and a plain name finds the element with that `id` or `name`. Scopes nest.

<a name="available-assertions"></a>
## Available Assertions

Assertions wait for the page, until they hold or the [timeout](#configuring-the-browser) passes, so they work while the page is still changing:

| Assertion | Asserts |
| --- | --- |
| `assert_see(text)` / `assert_dont_see(text)` | The page shows this text, exactly. |
| `assert_visible(target)` / `assert_missing(target)` | An element is visible, or none is. |
| `assert_count(target, count)` | How many elements are visible. |
| `assert_value(field, value)` | A field's value. |
| `assert_checked(field)` / `assert_not_checked(field)` | A checkbox or radio button's state. |
| `assert_enabled(target)` / `assert_disabled(target)` | A button or field is enabled. |
| `assert_url_is(url)` | The page's URL, absolute or relative to the application's. |
| `assert_path_is(path)` | The page's path. |
| `assert_route(handler, parameters)` | The page is the route a handler handles. |
| `assert_query_string_has(name, value)` / `assert_query_string_missing(name)` | A query string value. |
| `assert_title(title)` | The page's title. |

A failed assertion says what it found: `expected the page's path to be "/dashboard", but it was "/login" within 5s.`

<a name="reading-values"></a>
## Reading Values

```rust
let total = page.text(test_id("total"));
let email = page.value("Email");
let url = page.url();
let theme: String = page.script("localStorage.getItem('theme')");
```

`script` evaluates a JavaScript expression in the page, awaits it if it's a promise, and deserializes its value into the type you ask for.

<a name="devices-and-browser-options"></a>
## Devices and Browser Options

Options follow `visit`, before the page's first step:

```rust
app.visit("/")
    .on_mobile()
    .in_dark_mode()
    .with_locale("fr-FR")
    .with_timezone("Europe/Paris")
    .assert_see("Bienvenue");
```

| Option | Opens the page |
| --- | --- |
| `on_mobile()` / `on_desktop()` | On a phone's small touch screen, or a laptop's large one. |
| `on_device(name)` | As on a device Playwright knows, such as `"iPhone 15"` or `"Pixel 7"`. |
| `with_viewport(width, height)` | In a window of this size. |
| `in_dark_mode()` / `in_light_mode()` | Preferring a color scheme. |
| `with_locale(locale)` / `with_timezone(timezone)` | With the browser in this locale or timezone. |
| `with_user_agent(agent)` | With this user agent. |

<a name="javascript-errors"></a>
## JavaScript Errors

A JavaScript error fails the test at the step it happens in: an uncaught exception, or a line logged with `console.error`. Requests that fail don't count: their responses are your application's answers, and the errors it reports are in the failure's message. An error after the last step fails the test as the page closes.

To expect errors, allow them:

```rust
app.visit("/legacy").allow_javascript_errors().assert_see("Still works");

app.visit("/").allow_console("Deprecated:").assert_see("Welcome");
```

<a name="other-sites"></a>
## Other Sites

Pages only reach your application and Vite. Requests to other sites fail, so tests don't depend on them being up and fast, and don't call real payment providers or analytics. Allow a site, or answer its requests with a fake:

```rust
app.visit("/checkout")
    .allow_network("https://js.stripe.com")
    .fake_url("https://api.example.com/rates/**", r#"{ "usd": 1.0 }"#)
    .assert_see("$12.00");
```

`fake_url` answers with HTML, or JSON when the body starts with `{` or `[`.

<a name="testing-inertia-pages"></a>
## Testing Inertia Pages

For [Inertia](inertia.md) applications, `inertia` returns the page the client shows, with the assertions of [HTTP tests](testing.md#testing-inertia-pages). It waits until Inertia has started and no visit is in progress:

```rust
let page = app.visit("/users");
page.click("Next page");

page.inertia().component("Users/Index").equals("users.current_page", 2);
```

`inertia_visit` returns the request the last action made, and the server's answer to it. Actions are steps that do something, such as `click`, `fill` and `navigate`; assertions and reads don't count. A visit the page started earlier, such as a deferred prop still loading, isn't the action's, even when it's answered later:

```rust
page.press("Refresh stats");

page.inertia_visit()
    .assert_status(200)
    .assert_partial(&["stats"])
    .page()
    .has("stats")
    .missing("users");
```

After a partial reload, `inertia_visit().page()` is the server's answer, with only the props it reloaded, while `inertia()` is the client's page with them merged in. A visit's assertions are `assert_status`, `assert_partial`, `assert_partial_except`, `assert_reset`, `assert_error_bag` and `assert_location`, for a `409` that sends the browser to another URL with a full page load. When an action makes several requests, such as a form post and a partial reload its page starts, `inertia_visits` returns them all. A request the server redirected is one visit: its `method()` is the request the page made, such as `POST`, and its `url()` and `page()` are the server's final answer.

<a name="configuring-the-browser"></a>
## Configuring the Browser

The `browser` [config section](configuration.md#the-built-in-sections) sets the browser, whether it shows its window, how long steps wait and when traces are kept. Tests don't read the environment, so set it in a [test factory](testing.md#configuring-your-tests):

```rust
use laravel::config::browser::Engine;

fn in_firefox() -> Application {
    app::testing::configure()
        .with_config(|config, _| {
            config.browser.engine = Engine::Firefox;
            config.browser.headed = true;
        })
        .create()
}
```

Firefox and WebKit need installing too: `npx playwright install firefox webkit`.

<a name="debugging-failures"></a>
## Debugging Failures

A failed step explains itself:

```text
expected to see "Thanks for your order", but it didn't appear within 5s.
  page: http://127.0.0.1:52341/checkout
  console:
    console.log: Checkout mounted
  the application reported:
    POST /orders: the payment gateway timed out (anyhow::Error)
      caused by: connection refused
  screenshot: target/browser-tests/checkout__customers_can_place_orders/failure.png
  trace: target/browser-tests/checkout__customers_can_place_orders/trace-1.zip
```

A failed test keeps a screenshot of each page it had open and a [Playwright trace](https://playwright.dev/docs/trace-viewer) of each browser window in `target/browser-tests/<test>/`. Open a trace to step through the test, with snapshots of the page, its network and its console beside each step's line in your test:

```shell
npx playwright show-trace target/browser-tests/checkout__customers_can_place_orders/trace-1.zip
```

To look at a page yourself, save a screenshot, or set `config.browser.headed` and pause the test in Playwright's inspector:

```rust
page.screenshot("checkout");
page.pause();
```
