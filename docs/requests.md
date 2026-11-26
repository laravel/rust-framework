# Requests

- [Introduction](#introduction)
- [Typed, validated input](#typed-validated-input)
- [Accessing the request](#accessing-the-request)
- [Request path, host, and method](#request-path-host-and-method)
- [Request headers](#request-headers)
- [Content negotiation](#content-negotiation)
- [Cookies](#cookies)
- [Input](#input)
    - [Retrieving input](#retrieving-input)
    - [Determining if input is present](#determining-if-input-is-present)
    - [Typed input values](#typed-input-values)
    - [Deserializing input](#deserializing-input)
    - [The raw body and JSON](#the-raw-body-and-json)
    - [Old input](#old-input)
- [Files](#files)
    - [Retrieving uploaded files](#retrieving-uploaded-files)
    - [File names, types, and extensions](#file-names-types-and-extensions)
    - [Keeping uploaded files](#keeping-uploaded-files)
- [Input in middleware](#input-in-middleware)
    - [Changing input](#changing-input)
    - [Transforming input](#transforming-input)

<a name="introduction"></a>
## Introduction

Laravel's `Request` type lets you work with the HTTP request your application is currently handling. Through it, you may read the request's URL, headers, and cookies, as well as the input and files the client submitted. For example, a sign-up form's handler might read the name and email address the user typed, and an API endpoint might read the JSON its client sent.

For most forms and API endpoints, you won't need the `Request` itself. Instead, you may describe the input you expect as a struct, and Laravel validates the input before your handler runs.

<a name="typed-validated-input"></a>
## Typed, validated input

To receive a form's fields or a JSON body as a type of your own, describe them in a struct marked with `#[laravel::input]`, and take a `Valid<T>` argument in your handler. For example, this handler receives a new user's name and email address:

```rust
use laravel::prelude::*;

#[laravel::input]
#[validate(anyone)]
pub struct NewUser {
    #[validate(required, max_length = 100)]
    name: String,
    #[validate(required, email)]
    email: String,
}

pub async fn store(Valid(user): Valid<NewUser>) -> Redirect {
    // Store the user...

    Redirect::route(users::index, ())
}
```

Your handler only runs when the input fits the struct and passes its rules. Otherwise, Laravel redirects a browser back to the form with the errors and the input the user typed, and an API client gets a `422` JSON response that lists the errors. `Valid<T>` reads the request's body, so it must be the handler's last argument. To learn more about the rules you may use, check out the [validation guide](validation.md).

<a name="accessing-the-request"></a>
## Accessing the request

Sometimes a handler needs more than a form's fields, such as a header, a cookie, or input that no struct describes. To get the current request in a handler, take a `Request` argument:

```rust
use laravel::prelude::*;

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let name = request.string("name").or_abort(422)?;

    // Store the user...

    Ok(Redirect::route(users::index, ()))
}
```

Laravel reads the request's body before your handler runs, so JSON and form input are ready to use. Like `Valid<T>`, a `Request` argument must be the handler's last argument. If your handler also takes route parameters or other arguments, put them before the request:

```rust
use laravel::prelude::*;

pub async fn update(Params(id): Params<u64>, request: Request) -> laravel::Result<Redirect> {
    // Update the user with the given ID...

    Ok(Redirect::route(users::index, ()))
}
```

<a name="request-path-host-and-method"></a>
## Request path, host, and method

Your handlers will often need to know where a request was sent. For example, you might highlight the current page in your navigation based on the request's path, or build a link from its full URL. The request provides several methods for reading its path, URL, host, and method:

```rust
use laravel::http::Method;

request.path();      // "/users/1"
request.url();       // "https://example.com/users/1", without the query string
request.full_url();  // "https://example.com/users/1?tab=posts"
request.origin();    // "https://example.com"
request.host();      // "example.com"
request.is_secure(); // Whether it was made over HTTPS
request.ip();        // The client's IP address, as an `IpAddr`, such as 203.0.113.5

if request.method() == Method::POST {
    // ...
}
```

To check whether the path matches a pattern, use `resembles`. A `*` matches any part of the path, so `admin/*` matches `/admin/users` and `/admin/users/1`:

```rust
if request.resembles("admin/*") {
    // ...
}
```

If your application runs behind a load balancer, `ip`, `host`, and `is_secure` describe the load balancer's request to your application, not the client's original request. Once you [trust the load balancer as a proxy](middleware.md#trusting-proxies), they describe the client's request instead.

Sometimes you'll want to link to the current page with a different query string, such as for sorting a list or moving between pages. Use `full_url_with_query` to add or replace query parameters, and `full_url_without_query` to remove them. For example, on `https://example.com/users?page=2`:

```rust
// "https://example.com/users?page=2&sort=name"
request.full_url_with_query([("sort", "name")]);
request.full_url_without_query(["page"]);        // "https://example.com/users"
```

To learn more about reading a route parameter or checking which route matched the request, such as in a middleware, check out the routing guide's section on [accessing the current route](routing.md#accessing-the-current-route).

<a name="request-headers"></a>
## Request headers

To read a header the client sent, such as the `User-Agent` of the browser that made the request, use `header`. It returns `None` when the client didn't send the header. If your API authenticates clients with tokens, `bearer_token` reads the token from an `Authorization: Bearer` header:

```rust
let agent = request.header("user-agent"); // Option<&str>
let token = request.bearer_token();       // Option<&str>
```

Sometimes you'll need every header the client sent, such as to log what a webhook provider sends you while you set up its integration. For that, use `headers`, which returns the request's `HeaderMap`. You may loop over the map to read each header's name and value. A header's value may contain bytes that aren't text, so convert it with `to_str`, which fails for those values:

```rust
for (name, value) in request.headers() {
    tracing::info!(
        header = %name,
        value = value.to_str().unwrap_or("(not text)"),
        "Webhook header",
    );
}
```

The map may also hold several values for one header name, such as when a client sends an `Accept` header more than once. To read all of them, use `get_all`:

```rust
for value in request.headers().get_all("accept") {
    // ...
}
```

<a name="content-negotiation"></a>
## Content negotiation

Sometimes one URL serves several kinds of clients, such as a browser that wants an HTML page and a script that wants JSON. Each client lists the types of response it can handle in its `Accept` header, and the request offers a few methods for reading that list.

To check whether the client accepts a type at all, use `accepts`. For example, before you offer a CSV export of a report, you might check that the client can receive CSV:

```rust
if request.accepts(&["text/csv"]) {
    // Offer the CSV export...
}
```

To respond in whichever format the client prefers, pass the types you offer to `prefers`. It follows the order and quality values in the client's `Accept` header, and returns `None` when the client accepts none of your types. For example, this handler serves a documentation page as Markdown to AI agents that ask for Markdown, and as HTML to browsers:

```rust
use laravel::http::header;
use laravel::prelude::*;

pub async fn show(request: Request) -> Response {
    let markdown = "# Installation\n\nRun `cargo install laravel-rust-cli`.";

    match request.prefers(&["text/html", "text/markdown"]) {
        Some("text/markdown") => {
            ([(header::CONTENT_TYPE, "text/markdown")], markdown).into_response()
        }
        _ => view("docs.page", data! { markdown }).into_response(),
    }
}
```

If you only need to know whether the client wants JSON, use `wants_json`. It returns `true` when the type the client prefers most is JSON, such as for an API client that sends `Accept: application/json`. For example, this handler returns the posts as JSON to API clients, and as a page to everyone else:

```rust
use laravel::prelude::*;

use crate::models::Post;

pub async fn index(request: Request) -> laravel::Result<Response> {
    let posts = Post::all().await?;

    if request.wants_json() {
        return Ok(Json(posts).into_response());
    }

    Ok(view("posts.index", data! { posts }).into_response())
}
```

Browsers and some frontend libraries, including Inertia, can load a page before the user clicks a link to it, so the page appears instantly when they do. These requests carry a `Sec-Purpose: prefetch` or `Purpose: prefetch` header, and `prefetch` returns `true` for them. The user may never see a prefetched page, so skip side effects such as counting a page view:

```rust
if !request.prefetch() {
    // Count the page view...
}
```

<a name="cookies"></a>
## Cookies

To read a cookie the browser sent, such as the color theme a user picked, use `cookie`. On routes in the `web` group, Laravel encrypts your cookies, so `cookie` returns the decrypted value. If the browser changed the cookie's value, `cookie` returns `None`:

```rust
let theme = request.cookie("theme"); // Option<String>
```

To learn more about setting and deleting cookies, check out the cookies guide's section on [sending cookies](cookies.md#sending-cookies).

<a name="input"></a>
## Input

<a name="retrieving-input"></a>
### Retrieving input

A request's input combines the query string with the fields of a JSON, URL-encoded, or `multipart/form-data` body. So you read input with the same methods, whichever HTTP method or content type the client used. Use `all` to retrieve every field, or `input` to retrieve one:

```rust
let all = request.all();          // &Map<String, Value>
let name = request.input("name"); // Option<&Value>
```

To reach nested input, use "dot" notation. For example, `user.name` reads the `name` field inside a JSON body's `user` object, or a form field named `user[name]`, and `tags.0` reads the first value of a form's `tags[]` fields:

```rust
let name = request.input("user.name");
let first_tag = request.input("tags.0");
```

To read only the query string, ignoring the body, use `query`:

```rust
let search = request.query("search"); // Option<String>
```

To retrieve some of the input's top-level fields, use `only` to keep the fields you list, or `except` to drop them. Both return a new map:

```rust
let credentials = request.only(&["email", "password"]);
let everything_else = request.except(&["password"]);
```

Laravel's default middleware trim whitespace from every input value except passwords, and turn empty strings into `null`. They do this for the query string and the body alike. To learn more about turning either one off or exempting a field, check out the middleware guide's section on [customizing the defaults](middleware.md#customizing-the-defaults).

<a name="determining-if-input-is-present"></a>
### Determining if input is present

To check whether the client sent a field, use `has`. It returns `true` even when the field's value is empty. To also require a value, use `filled`, which returns `false` for a field that's `null`, blank, or an empty list:

```rust
if request.has("name") {
    // ...
}

if request.filled("name") {
    // ...
}
```

To check whether the client sent any of several fields, use `has_any`. To check whether a field is absent, use `missing`:

```rust
if request.has_any(&["name", "email"]) {
    // ...
}

if request.missing("name") {
    // ...
}
```

<a name="typed-input-values"></a>
### Typed input values

Input values are JSON values, and a form sends every value as text, such as `"42"` for a number. These methods retrieve a value as the type you want, and parse text from forms and the query string:

```rust
let name = request.string("name");            // Option<&str>
let age = request.integer("age");             // Option<i64>
let subscribe = request.boolean("subscribe"); // bool
```

The `boolean` method is especially useful for checkboxes. A checked checkbox usually sends a value such as `"on"`, and an unchecked checkbox sends nothing at all. So `boolean` returns `true` for `true`, `1`, `"1"`, `"true"`, `"on"`, and `"yes"`, and `false` for any other value, including a missing field.

For any other type, such as a date, an enum, a float, or a list, use `get`. Like the methods above, it parses numbers and booleans from text, and it returns `None` when the field is missing. If the value doesn't fit the type, `get` fails with a `422` error that names the field:

```rust
use laravel::time::civil::Date;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Active,
    Archived,
}

let status: Option<Status> = request.get("status")?;
let max_price: f64 = request.get("max_price")?.unwrap_or(100.0);
let since: Option<Date> = request.get("since")?;
```

<a name="deserializing-input"></a>
### Deserializing input

When a handler needs several fields but no validation rules, you may deserialize the input into a type of your own with `parse`. Unlike `Valid<T>`, `parse` only decodes the input into your type, without checking any rules:

```rust
use laravel::prelude::*;

#[derive(Deserialize)]
pub struct NewUser {
    name: String,
    email: String,
    #[serde(default)]
    subscribe: bool,
}

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let user: NewUser = request.parse()?;

    // Store the user...

    Ok(Redirect::route(users::index, ()))
}
```

`parse` reads form text as whatever type the field asks for. For example, `age=42` becomes a `u32`, and a checked checkbox's `on` becomes `true`. Nested form fields deserialize into nested structs and lists, so `address[city]` fills the `city` field of an `address` struct, and `items[0][sku]` fills the `sku` of the first item in an `items` list.

If the input doesn't fit your type, `parse` fails with an [`InvalidInput`](errors.md#invalid-input) error, which names every wrong field with a message such as "The email field is required." Laravel responds to this error as it does to failed validation: it redirects a browser back to the form, and gives other clients a `422` response.

These are the same English messages Laravel's validation rules use. If you'd like to change a message, or give a field a friendlier name, use `Valid<T>` instead. To learn more, check out the validation guide's section on [custom messages and labels](validation.md#custom-messages-and-labels).

<a name="the-raw-body-and-json"></a>
### The raw body and JSON

Input is always a map of fields. So a JSON body that's a list or a single value, such as `[{"sku": "A"}]`, isn't available as input. To deserialize the whole body into any type, use `json` instead:

```rust
use laravel::prelude::*;

#[derive(Deserialize)]
pub struct Item {
    sku: String,
    quantity: u32,
}

pub async fn import(request: Request) -> laravel::Result<String> {
    let items: Vec<Item> = request.json()?;

    // Import the items...

    Ok(format!("Imported {} items", items.len()))
}
```

If the body isn't JSON, `json` fails with a `400` error. If the JSON doesn't fit your type, it fails with a `422` error that names the field, such as "The 1.sku field is required." for a second item with no `sku`.

Like the input, the JSON you read with `json` passes through Laravel's default middleware. So a string inside a JSON object, such as `{"title": "  Hello  "}`, arrives trimmed as `"Hello"`. When you need a value exactly as the client sent it, read `content` instead.

Sometimes you need the exact bytes the client sent, such as to verify the signature on a webhook from Stripe. For that, use `content`. It returns the body exactly as the client sent it, before Laravel parses it or trims any whitespace. For a JSON body, that's the JSON text, such as `{"name":"  Taylor  "}`. For a URL-encoded form, it's the encoded text, such as `name=++Taylor++`. A request without a body gives you an empty value. For a `multipart/form-data` body, `content` returns `None`, because Laravel saves uploaded files to disk rather than keeping the body in memory:

```rust
let payload = request.content().or_abort(400)?;
let signature = request.header("stripe-signature").or_abort(400)?;

// Verify the signature against the payload...
```

In a handler, the body is already loaded. To check a signature in a middleware instead, load the body first, as the [input in middleware](#input-in-middleware) section shows.

<a name="old-input"></a>
### Old input

When a form fails validation, Laravel flashes the form's input to the session, so you can fill the form back in with what the user typed. Your templates usually read this old input with `old`. To learn more, check out the validation guide's section on [displaying errors and old input](validation.md#errors-and-old-input).

If you'd like to read old input in a handler instead, call `old` on the request with the type you expect. It returns `None` when the field is absent, when its value isn't the type you asked for, or when the request has no session:

```rust
let name: Option<String> = request.old("name");
let tags = request.old::<Vec<String>>("tags").unwrap_or_default();
```

To flash input yourself, such as after a check of your own fails, redirect back with the request's input:

```rust
return Ok(Redirect::back().with_input(request.all()));
```

> [!NOTE]
> If your application uses [Inertia](inertia.md), you don't need old input. Inertia forms keep the user's input in the browser.

<a name="files"></a>
## Files

<a name="retrieving-uploaded-files"></a>
### Retrieving uploaded files

When a user uploads an avatar or attaches photos to a post, the files arrive in a `multipart/form-data` body. You read the form's other fields as ordinary input. To retrieve an uploaded file, use `file`, which returns an `UploadedFile`:

```rust
use laravel::prelude::*;

pub async fn update(request: Request) -> laravel::Result<Redirect> {
    if let Some(avatar) = request.file("avatar") {
        // ...
    }

    Ok(Redirect::back())
}
```

You may check whether the user uploaded a file with `has_file`. If the user didn't choose a file before submitting the form, `has_file` returns `false`:

```rust
if request.has_file("avatar") {
    // ...
}
```

File fields use "dot" notation like other input. So a `multiple` file input named `photos[]` gives you `photos.0`, `photos.1`, and so on. To retrieve all of them at once, use `files`:

```rust
for photo in request.files("photos") {
    // ...
}
```

To check a file's type and size before you use it, declare it as an `UploadedFile` field of a [validated struct](validation.md#files).

By default, a form with uploads may be up to 16 MB, and may upload at most 20 files. If a route accepts larger files, give it a [`LimitUploads`](middleware.md#body-size) middleware of its own, such as `.middleware(LimitUploads::megabytes(100))`. To allow more files, set the `SERVER_MAX_FILE_UPLOADS` environment variable. A form over either limit gets a `413` response before your handler runs.

<a name="file-names-types-and-extensions"></a>
### File names, types, and extensions

An `UploadedFile` tells you about the file the user uploaded, such as its size and type:

```rust
let name = avatar.client_name();          // "Taylor's photo.PNG"
let size = avatar.size();                 // In bytes
let content_type = avatar.content_type(); // Some("image/png")
let extension = avatar.extension();       // Some("png")
```

Laravel determines `content_type` and `extension` by reading the first few bytes of the file, not by trusting the name the user gave it. Most formats, such as PNG images and PDFs, begin with a recognizable signature. Text formats, such as CSV and plain text files, don't have one, so both methods return `None` for them. To accept a CSV upload, check its name with the `extensions` rule instead, as the validation guide's section on [files](validation.md#files) shows.

> [!WARNING]
> `client_name`, `client_extension`, and `client_content_type` return what the user's browser claimed. Never trust them to decide what a file is, and never use the client name as a path.

Sometimes you'll want to read an uploaded file's contents yourself, such as to import the contacts in a CSV file. For a small file, `bytes` reads the whole file into memory. For example, this handler reads each row of an uploaded CSV:

```rust
use laravel::prelude::*;

pub async fn import(request: Request) -> laravel::Result<Redirect> {
    let contacts = request.file("contacts").or_abort(422)?;

    let bytes = contacts.bytes().await?;
    let contents = String::from_utf8_lossy(&bytes);

    for row in contents.lines() {
        // Import the contact...
    }

    Ok(Redirect::back())
}
```

For a large file, you may not want to load it all into memory at once. Laravel saves each upload to a temporary file, and `path` returns where that file is, so you may pass it to a library that reads the file itself, such as a CSV parser:

```rust
let path = contacts.path(); // &Path
```

<a name="keeping-uploaded-files"></a>
### Keeping uploaded files

Laravel saves each upload in a temporary directory, and deletes it once the request is done. To keep an upload, store it on one of your [filesystem disks](filesystem.md) with `store`. Pass the directory to store the file in, and Laravel gives the file a unique, randomly generated name:

```rust
let path = avatar.store("avatars").disk("public").await?;
```

`store` returns the file's path on the disk, which you may save in your database to find the file again later. If you leave out `.disk(..)`, Laravel stores the file on your default disk.

If you'd like to choose the file's name yourself, use `store_as` and pass the name after the directory:

```rust
let path = avatar.store_as("avatars", "profile.png").disk("public").await?;
```

To learn more about storing uploads, such as validating an upload first, check out the file storage guide's section on [file uploads](filesystem.md#file-uploads).

<a name="input-in-middleware"></a>
## Input in middleware

[Middleware](middleware.md) receive a `Request` too, and its input already holds the query string. However, the request doesn't read its body until something asks for it, so a middleware won't see the fields of a form or JSON body at first. To read body input in a middleware, load it first with `load_input`. For example, this middleware logs the email address of every login attempt:

```rust
use laravel::http::{Next, Request, Response, middleware};

#[middleware]
pub async fn log_login_attempts(
    mut request: Request,
    next: Next,
) -> laravel::Result<Response> {
    request.load_input().await?;

    tracing::info!(email = request.string("email"), "Login attempt");

    Ok(next.run(request).await)
}
```

Some middleware need the body's exact bytes rather than its fields, such as one that verifies the signature on a webhook. Call `load_content` for that instead. It reads the body so that `content` returns it, but doesn't parse the body as input. So the check still runs when the body isn't valid input, such as a JSON list that a provider sends with a batch of events:

```rust
use laravel::OrAbort;
use laravel::http::{Next, Request, Response, middleware};

#[middleware]
pub async fn verify_stripe_signature(
    mut request: Request,
    next: Next,
) -> laravel::Result<Response> {
    request.load_content().await?;

    let payload = request.content().or_abort(400)?;
    let signature = request.header("stripe-signature").or_abort(400)?;

    // Verify the signature against the payload...

    Ok(next.run(request).await)
}
```

Until a middleware loads the body, `content` returns `None`. If the middleware compared an empty payload, it would reject every correctly signed request.

<a name="changing-input"></a>
### Changing input

A middleware may change the input that the rest of your application sees, such as to add a field that every handler behind it reads. Use `merge` to add fields, which replaces any fields with the same names, or `replace` to replace all of the input. Both read the body first, so you need to `.await` them:

```rust
request.merge(json!({ "source": "api" })).await?;

request.replace(json!({ "source": "api" })).await?;
```

<a name="transforming-input"></a>
### Transforming input

Sometimes a middleware should change a field whenever it's read, without forcing the body to load. For that, use `transform_input`. Laravel runs your transform on the input the request has so far, and again on the body's fields once the request reads them. Laravel's own `TrimStrings` and `ConvertEmptyStringsToNull` middleware work this way. For example, this middleware lowercases the `email` field:

```rust
use laravel::http::{Next, Request, Response, middleware};
use serde_json::Value;

#[middleware]
pub async fn lowercase_emails(mut request: Request, next: Next) -> Response {
    request.transform_input(|input| {
        if let Some(Value::String(email)) = input.get_mut("email") {
            *email = email.to_lowercase();
        }
    });

    next.run(request).await
}
```
