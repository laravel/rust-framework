# Leptos

- [Introduction](#introduction)
- [Installation](#installation)
- [Pages and hydration](#pages-and-hydration)
- [Server functions](#server-functions)
- [Laravel services and authentication](#laravel-services-and-authentication)
- [Development and production](#development-and-production)

## Introduction

[Leptos](https://leptos.dev) renders Rust components on the server and hydrates them in the browser with WebAssembly. Laravel's optional `leptos` feature adds page and typed server-function registration to its router. Requests pass through the same kernel, middleware, sessions, authentication, authorization, and CSRF protection as other Laravel routes.

Leptos can coexist with Inertia and MiniJinja. It needs neither Node.js nor an application JavaScript toolchain. Cargo Leptos generates the JavaScript loader needed to load WebAssembly.

## Installation

Keep Laravel on the server side of your application. A shared library contains components and server-function declarations; the binary starts Laravel. For an application named `my-app`, configure `Cargo.toml`:

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "my-app"
path = "src/main.rs"
required-features = ["ssr"]

[dependencies]
laravel = { package = "laravel-rust", version = "0.1", default-features = false, features = ["leptos"], optional = true }
leptos = "0.8.23"
leptos_router = "0.8.17"
wasm-bindgen = { version = "0.2", optional = true }

[features]
default = []
ssr = ["dep:laravel", "leptos/ssr", "leptos_router/ssr"]
hydrate = ["leptos/hydrate", "dep:wasm-bindgen"]

[package.metadata.leptos]
output-name = "my-app"
site-root = "public/leptos"
site-pkg-dir = "pkg"
site-addr = "127.0.0.1:8000"
reload-port = 3001
bin-features = ["ssr"]
bin-default-features = false
lib-features = ["hydrate"]
lib-default-features = false
```

Use a framework version containing this feature, or a Git/path dependency while evaluating it. Add your existing backend feature selections to the Laravel dependency as needed.

`public/leptos` is generated build output: ignore it in Git and keep source assets elsewhere. Cargo Leptos may clear its site root. Laravel serves these generated files through its existing public-file handling. The hydration script's `root` below matches their `/leptos` URL prefix.

## Pages and hydration

In `src/lib.rs`, define the shared application and hydration entry point:

```rust
use leptos::prelude::*;
use leptos_router::{components::{Route, Router, Routes}, path};

#[component]
pub fn App() -> impl IntoView {
    view! {
        <Router>
            <Routes fallback=|| "Not found">
                <Route path=path!("/") view=Home/>
            </Routes>
        </Router>
    }
}

#[component]
fn Home() -> impl IntoView {
    let (count, set_count) = signal(0);
    view! {
        <h1>"Laravel and Leptos"</h1>
        <button on:click=move |_| set_count.update(|value| *value += 1)>
            "Count: " {count}
        </button>
    }
}

#[cfg(feature = "ssr")]
pub fn shell(options: LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <AutoReload options=options.clone()/>
                <HydrationScripts options=options root="/leptos"/>
            </head>
            <body><App/></body>
        </html>
    }
}

#[cfg(feature = "hydrate")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn hydrate() {
    leptos::mount::hydrate_body(App);
}
```

Register the generated page routes in `src/main.rs`:

```rust
use std::process::ExitCode;
use my_app::{App, shell};

fn main() -> ExitCode {
    let options = leptos::config::get_configuration(None)
        .expect("valid Leptos configuration")
        .leptos_options;
    let paths = laravel::leptos::generate_route_list(App);
    laravel::Application::configure()
        .with_routing(move |routing, _| {
            routing.web(move |route| {
                let shell_options = options.clone();
                route.leptos_routes(&options, paths, move || shell(shell_options.clone()));
                route.leptos_server_functions();
            });
        })
        .run()
}
```

Page routes use Leptos's out-of-order, partially blocked, in-order, or async SSR mode. Static generation is outside this integration's scope; static-mode registrations fail during startup. Pass listings from `generate_route_list`, filtering the vector yourself to omit pages. Do not use Leptos's exclusion-list generator, whose private exclusion markers are intended for its own Axum router.

Declare application paths in Leptos itself, so the browser and Laravel agree about their URLs. Laravel middleware and domain groups can wrap registration normally. Avoid a catch-all page that would shadow `/leptos/pkg` assets.

## Server functions

Use Leptos's `#[server]` macro in the shared library. The macro produces the server implementation and the typed browser client:

```rust
use leptos::prelude::*;

#[server(prefix = "/server")]
pub async fn remember_name(name: String) -> Result<String, ServerFnError> {
    let session: laravel::session::Session = laravel::leptos::extract().await?;
    session.put("name", name.clone());
    Ok(name)
}
```

`leptos_server_functions()` registers all linked server functions at their declared paths and methods. Register it once, in `routing.web`, even when the prefix is `/api`. Laravel's `api` group does not start a session or provide web CSRF protection. Do not add a Laravel group prefix to server-function registration: the typed client's URL already includes the macro's prefix.

The normal `PreventRequestForgery` middleware runs before server-function dispatch. Same-origin browser requests carry `Sec-Fetch-Site: same-origin`. For clients without that header, send the session token in `X-CSRF-TOKEN` or the encrypted XSRF cookie through `X-XSRF-TOKEN`. A progressively enhanced `ActionForm` can include a hidden `_token` field. Use Laravel's existing session token; no second Leptos token is necessary. See [CSRF protection](csrf.md).

Keep mutations in non-GET server functions. GET is read-only and is not CSRF checked. Server-function argument decoding follows Leptos's codec; invoke Laravel validation and authorization explicitly where required.

## Laravel services and authentication

`laravel::leptos::extract()` uses Leptos's request parts and restores Laravel's request context while extracting. Use it for `Session`, `Auth<User>`, `Authenticated<User>`, configuration sections, and `Inject<T>` services. These are the same services and guards ordinary Laravel handlers use.

Laravel route middleware can protect the whole server-function group. When functions have different permissions, authorize within each function using Laravel's auth/policy APIs. Protect mutation endpoints themselves, not just the page that links to them.

Leptos resources can run in separately spawned tasks. For operations that use Laravel's task-local context, wrap their future with `laravel::leptos::scope`:

```rust
let name = laravel::leptos::scope(async {
    laravel::config().app.name.clone()
}).await;
```

The page and server-function helpers provide the originating Laravel context to Leptos's reactive owner. `scope` also covers later operations on an extracted service if those operations use Laravel's context. It does not create a new session or bypass middleware.

Use `leptos_routes_with_context(options, paths, context, shell)` and `leptos_server_functions_with_context(context)` to provide additional application-specific Leptos context. Supply the same values to both: server functions may run during SSR or via a separate browser request.

Session writes and login/logout belong in server functions or before the streaming response is returned. Laravel saves the session before streaming the response body. Late resource updates cannot change cookies or persist further session mutations. Leptos's `ResponseOptions` and `redirect` likewise must be used before response headers are sent.

## Development and production

Install the browser target and build tool:

```sh
rustup target add wasm32-unknown-unknown
cargo install cargo-leptos --locked
cargo leptos watch
```

Configure Laravel's normal `APP_KEY`, session driver, and development environment. Keep `SERVER_HOST`/`SERVER_PORT` aligned with Cargo Leptos's `site-addr`; the example uses Laravel's default `127.0.0.1:8000`.

Build production artifacts with:

```sh
cargo leptos build --release
```

Deploy the server binary, `public/leptos`, and the application's usual configuration and runtime files. Configure `LEPTOS_OUTPUT_NAME=my-app`, `LEPTOS_SITE_ROOT=public/leptos`, and `LEPTOS_SITE_PKG_DIR=pkg` when launching outside Cargo Leptos. Serve the public directory at the same origin, through Laravel or your reverse proxy. Keep Laravel and its server-only dependencies out of the `hydrate` feature.
