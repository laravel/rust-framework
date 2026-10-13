# Requests

- [Introduction](#introduction)
- [Typed, Validated Input](#typed-validated-input)
- [Accessing the Request](#accessing-the-request)
- [Request Path, Host and Method](#request-path-host-and-method)
- [Request Headers](#request-headers)
- [Content Negotiation](#content-negotiation)
- [Input](#input)
    - [Retrieving Input](#retrieving-input)
    - [Old Input](#old-input)
    - [Typed Input Values](#typed-input-values)
    - [Determining if Input Is Present](#determining-if-input-is-present)
    - [Deserializing Input](#deserializing-input)
    - [The Raw Body and JSON](#the-raw-body-and-json)
    - [Body Size](#body-size)
- [Files](#files)
    - [Retrieving Uploaded Files](#retrieving-uploaded-files)
    - [File Names, Types and Extensions](#file-names-types-and-extensions)
    - [Keeping Uploaded Files](#keeping-uploaded-files)
- [Input in Middleware](#input-in-middleware)
    - [Changing Input](#changing-input)
    - [Transforming Input](#transforming-input)
- [Cookies](#cookies)

<a name="introduction"></a>
## Introduction

`Request` gives you the current request's input, headers, cookies and files. Its helpers will feel familiar if you've used PHP Laravel's request API.

<a name="typed-validated-input"></a>
## Typed, Validated Input

For a form or API endpoint, declare the input as a type and take `Valid<T>`:

```rust
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct NewUser {
    #[validate(required, max_length = 100)]
    name: String,
}

pub async fn store(Valid(user): Valid<NewUser>) -> laravel::Result<Redirect> {
    // Store the user...
    Redirect::route(users::index, ())
}
```

`Valid<T>` reads the request body, so it must be the handler's last argument. The handler receives input that fits its type and rules. Failed validation returns JSON with `422`, or redirects browser forms back with errors and old input. See [Validation](validation.md) for rules, Inertia and browser form flows, and `request.validate::<T>().await` when you need to handle errors yourself.

Take a `Request` for endpoints that need untyped input, files or headers. `Request::parse::<T>()` decodes input without evaluating validation rules or changing its existing `422` error behavior.

<a name="accessing-the-request"></a>
## Accessing the Request

To obtain the current request in a handler, take a `Request` argument:

```rust
use laravel::Request;

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let name = request.string("name").or_abort(422)?;

    // Store the user...

    Redirect::route(users::index, ())
}
```

As a handler argument, `Request` reads the request's body, so JSON and form input are available right away. Because it reads the body, it must be the handler's last argument.

<a name="request-path-host-and-method"></a>
## Request Path, Host and Method

```rust
request.path();          // "/users/1"
request.url();           // "https://example.com/users/1", without the query string
request.full_url();      // "https://example.com/users/1?tab=posts"
request.root();          // "https://example.com"
request.host();          // "example.com"
request.is_secure();     // whether it was made over HTTPS
request.method();        // &Method::GET

if request.is("admin/*") {
    // The path matches the pattern...
}

if *request.method() == Method::POST {
    // ...
}
```

Read domain and path parameters with `request.route("user")`. Use `request.current_route()` to inspect the [matched route](routing.md#accessing-the-current-route), including its URI pattern, domain and handler.

The client's IP address, as reported by a [trusted proxy](middleware.md#trusting-proxies) or the connection itself, is available from `request.ip()`.

Links that change one query parameter of the current page, such as sorting or pagination, start from `full_url_with_query`, which adds parameters, replacing any with the same name, and `full_url_without_query`, which removes them:

```rust
request.full_url_with_query([("sort", "name")]);   // "https://example.com/users?page=2&sort=name"
request.full_url_with_query([("page", 3)]);        // "https://example.com/users?page=3"
request.full_url_without_query(["page"]);          // "https://example.com/users"
```

<a name="request-headers"></a>
## Request Headers

```rust
let agent = request.header("user-agent");          // Option<&str>
let token = request.bearer_token();                // from `Authorization: Bearer ...`
let headers = request.headers();                   // every header
```

<a name="content-negotiation"></a>
## Content Negotiation

```rust
request.wants_json();     // the client's preferred type is JSON
request.expects_json();   // an `api` route, or the client asked for JSON, or made an AJAX request preferring no type in particular
request.ajax();           // an `X-Requested-With: XMLHttpRequest` request
request.prefetch();       // the browser is prefetching the page (`Purpose: prefetch`)
```

To respond in whichever format the client prefers, such as Markdown for an AI agent and HTML for a browser, ask which of the types you offer it prefers, by its `Accept` header's order and quality values. Types may be short names, such as `"json"`:

```rust
match request.prefers(&["text/html", "text/markdown"]) {
    Some("text/markdown") => Ok(Response::new(([(header::CONTENT_TYPE, "text/markdown")], markdown))),
    _ => Ok(Response::new(view("docs.page", data! { page }))),
}
```

`prefers` is `None` when the client accepts none of them, or sent no `Accept` header. `accepts(&["text/csv"])` tells you whether the client accepts any of the types, and `acceptable_types()` lists what it accepts, most preferred first.

Laravel Omega's [error handler](errors.md) uses `expects_json` to decide whether to render an error as JSON or as an HTML page. Unlike PHP Laravel's `expectsJson`, it's true for every request to a route in the `api` group, whatever its headers, so an API client that sends no `Accept` header still gets JSON errors.

<a name="input"></a>
## Input

<a name="retrieving-input"></a>
### Retrieving Input

You may access all of the user's input, from the query string merged with a JSON or form body (URL-encoded, or `multipart/form-data` with [files](#files)), without worrying about which HTTP verb or content type was used:

```rust
let all = request.all();                   // &Map<String, Value>
let name = request.input("name");          // Option<&Value>
```

Nested input, from a JSON body or form fields such as `user[name]` and `tags[]`, is reached with "dot" notation:

```rust
let name = request.input("user.name");
let first_tag = request.input("tags.0");
```

As in PHP, form fields may be nested up to 64 levels deep. A field nested deeper is ignored.

To retrieve only the query string, ignoring the body, use `query`:

```rust
let page = request.query("page");          // Option<String>
```

<a name="old-input"></a>
### Old Input

Use `old` to retrieve input flashed to the session after a previous form submission:

```rust
let name = request.old("name");           // Option<Value>
let first_tag = request.old("tags.0");
```

It reads dotted paths without consuming the value and returns `None` when the field was absent or the request has no session. [Validation](validation.md#errors-and-old-input) flashes input automatically when redirecting a failed browser form; use `Redirect::back().with_input(request.all())` to flash it yourself. Old input lasts for the next request.

<a name="typed-input-values"></a>
### Typed Input Values

Input values are JSON, so helpers retrieve them as the type you want:

```rust
let name = request.string("name");         // Option<&str>
let age = request.integer("age");          // Option<i64>, parsing strings from forms
let subscribe = request.boolean("subscribe");
```

`boolean` returns `true` for `true`, `1`, `"1"`, `"true"`, `"on"` and `"yes"`, which is useful for checkboxes, and `false` for everything else, including missing input.

For any other type, such as a date, an enum, a float or a list, use `get`, which deserializes the value. Values from forms and query strings are text, so numbers and booleans are read from it, and a value that doesn't fit is a `422` naming the field:

```rust
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status { Active, Archived }

let status: Option<Status> = request.get("status")?;
let max_price: f64 = request.get("max_price")?.unwrap_or(100.0);
let since: Option<jiff::civil::Date> = request.get("since")?;
```

Numbers must fit the requested type; floating-point values must also be finite.

To retrieve a subset of the input, use `only` or `except`:

```rust
let credentials = request.only(&["email", "password"]);
let everything_else = request.except(&["password"]);
```

<a name="determining-if-input-is-present"></a>
### Determining if Input Is Present

```rust
if request.has("name") {
    // The input has a value, even an empty one...
}

if request.filled("name") {
    // The input has a value that isn't empty...
}
```

<a name="deserializing-input"></a>
### Deserializing Input

The helpers above are convenient for a field or two. When a handler needs several, describe them with a type of your own, and deserialize the input into it:

```rust
#[derive(Deserialize)]
struct NewUser {
    name: String,
    email: String,
    #[serde(default)]
    subscribe: bool,
}

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let user: NewUser = request.parse()?;
    // ...
}
```

Forms send every value as text, so text is read as whatever the type asks for: `age=42` is a `u32`, and a checked checkbox's `on` (or `1`, `true` or `yes`) is `true`. Nested fields, such as `address[city]` or `items[0][sku]`, deserialize into nested structs and lists.

If the input doesn't match the type, `parse` fails with [`InvalidInput`](errors.md#invalid-input), a `422 Unprocessable Content` naming every field that doesn't fit, with PHP Laravel's messages: a missing `email` is "The email field is required.", and `age=forty` is "The age field must be an integer." A field that's `null`, as `ConvertEmptyStringsToNull` leaves an empty one, is missing too, unless its type is an `Option`. Each missing field means reading the input again, so in input of more than a thousand or so values, only the first missing fields are named, and a large request can't make reading it slow.

<a name="the-raw-body-and-json"></a>
### The Raw Body and JSON

Input is a map of fields, so a JSON body that's a list or a single value, such as `[{"sku": "A"}]` or `3`, isn't input. Deserialize the whole body with `json` instead, into any type:

```rust
#[derive(Deserialize)]
struct Item {
    sku: String,
    quantity: u32,
}

pub async fn import(request: Request) -> laravel::Result<String> {
    let items: Vec<Item> = request.json()?;
    // ...
}
```

A body that isn't JSON is a `400 Bad Request`, and JSON that doesn't fit the type is a `422`, naming the field as `parse` does: "The 1.sku field is required."

The `content` method returns the body exactly as it was sent, as `Bytes`, or `None` for a `multipart/form-data` body, whose files aren't kept in memory. That's what verifying a webhook's signature needs, since the signature is of the exact bytes, not of the input they decode to:

```rust
let payload = request.content().or_abort(400)?;
let signature = request.header("stripe-signature").or_abort(400)?;

verify(payload, signature)?;
```

In a [middleware](#input-in-middleware), load the input first.

<a name="body-size"></a>
### Body Size

Bodies other than multipart forms are read into memory, up to 2 MB unless the route has a [`LimitBody`](middleware.md#body-size) of its own. A larger body is rejected with a `413 Payload Too Large` response, as is a form with more than 1,000 fields, which the `server` section's [`max_input_vars`](configuration.md) changes, and a body that isn't valid for its content type, such as malformed JSON, with a `400 Bad Request`.

<a name="files"></a>
## Files

<a name="retrieving-uploaded-files"></a>
### Retrieving Uploaded Files

A form that uploads files sends them in a `multipart/form-data` body, along with its other fields, which are input like any form's. Retrieve an uploaded file with `file`, which returns an `UploadedFile`, and check for one with `has_file`:

```rust
use laravel::Request;

pub async fn update(request: Request) -> laravel::Result<Redirect> {
    if let Some(avatar) = request.file("avatar") {
        // ...
    }

    if request.has_file("avatar") {
        // ...
    }
    // ...
}
```

A file input left empty uploads nothing, so `has_file` is `false` for it.

Files are named like input, in "dot" notation: `user[avatar]` is `user.avatar`. The files of a list, such as an input named `photos[]` with `multiple`, are `photos.0`, `photos.1` and so on, or all of them at once with `files`:

```rust
for photo in request.files("photos") {
    // ...
}
```

`all_files` gives every uploaded file, with its name.

A form with uploads may be up to 16 MB, so give a route that takes large files a [`LimitUploads`](middleware.md#body-size) of its own, such as `.middleware(LimitUploads::megabytes(100))`. As with PHP's `max_file_uploads` and `max_input_vars`, a form may upload at most 20 files and send at most 1,000 other fields; the `server` section's [`max_file_uploads` and `max_input_vars`](configuration.md) change that. A form over any of these limits is a `413`.

<a name="file-names-types-and-extensions"></a>
### File Names, Types and Extensions

An `UploadedFile` tells you about the file:

```rust
let name = avatar.client_name();                // "Taylor's photo.PNG"
let size = avatar.size();                       // in bytes
let content_type = avatar.content_type();       // Some("image/png")
let extension = avatar.extension();             // Some("png")
```

`content_type` and `extension` come from the file's contents, as PHP Laravel's `getMimeType` and `extension` do, rather than relying on the name the user supplied. This is format detection, not validation of the file's contents. They're `None` for a format that isn't recognized, such as plain text. What the user's browser said is there too, in `client_name`, `client_extension` and `client_content_type`, but it's only the user's claim: never trust it to decide what a file is, or use the name as a path.

<a name="keeping-uploaded-files"></a>
### Keeping Uploaded Files

An upload is written to a temporary file as it arrives, rather than kept in memory, and the temporary file is deleted when the request is done with it. Temporary files are in the system's temporary directory, as PHP's are (`TMPDIR` changes it); in some containers that directory is kept in memory, so give it room for your largest uploads. Read it with `bytes`, or from its `path`, and copy it wherever you'd like to keep it:

```rust
let directory = laravel::config().app.storage_path("app/avatars");
tokio::fs::create_dir_all(&directory).await?;
let path = directory.join(format!("{}.png", user.id));
tokio::fs::copy(avatar.path(), &path).await?;
```

Name the copy yourself, as above, rather than with `client_name`.

> [!NOTE]
> PHP Laravel's `store` and `storeAs`, which save files to a filesystem disk, aren't here yet.

<a name="input-in-middleware"></a>
## Input in Middleware

[Middleware](middleware.md) receive a `Request` too. There, the body isn't read until something needs it, so a middleware that never looks at input doesn't pay for reading it. To read body input in a middleware, load it first:

```rust
request.load_input().await?;

let name = request.string("name");
```

<a name="changing-input"></a>
### Changing Input

A middleware may change the input the rest of the application sees. Changing input may read the body, so these methods are `async`, and the `.await` shows you where that happens:

```rust
request.merge(json!({ "source": "import" })).await?;     // add input, replacing the same keys
request.replace(json!({ "only": "this" })).await?;       // replace all input

let input = request.input_mut().await?;                   // &mut Map<String, Value>
input.remove("internal");
```

<a name="transforming-input"></a>
### Transforming Input

Sometimes you want to change input *whenever* it's read, like PHP Laravel's `TransformsRequest` middleware, without reading the body just to do it. Use `transform_input`: the transform runs on the input read so far right away, and on the body when it's read. Transforms run in the order middleware added them:

```rust
impl Middleware for LowercaseEmails {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        request.transform_input(|input| {
            if let Some(Value::String(email)) = input.get_mut("email") {
                *email = email.to_lowercase();
            }
        });

        Ok(next.run(request).await)
    }
}
```

That's exactly how Laravel Omega's own `TrimStrings` and `ConvertEmptyStringsToNull` middleware work.

<a name="cookies"></a>
## Cookies

To read a cookie the browser sent, use `cookie`. With the `web` middleware group, its value is already decrypted:

```rust
let theme = request.cookie("theme");     // Option<String>
```

To set or delete browser cookies, attach them to the response with [`with_cookie` and `without_cookie`](cookies.md#sending-cookies). Response cookies do not change the values on the incoming request.
