# Requests

- [Introduction](#introduction)
- [Typed, validated input](#typed-validated-input)
- [Accessing the request](#accessing-the-request)
- [Request path, host, and method](#request-path-host-and-method)
- [Request headers](#request-headers)
- [Content negotiation](#content-negotiation)
- [Input](#input)
    - [Retrieving input](#retrieving-input)
    - [Old input](#old-input)
    - [Typed input values](#typed-input-values)
    - [Determining if input is present](#determining-if-input-is-present)
    - [Deserializing input](#deserializing-input)
    - [The raw body and JSON](#the-raw-body-and-json)
    - [Body size](#body-size)
- [Files](#files)
    - [Retrieving uploaded files](#retrieving-uploaded-files)
    - [File names, types, and extensions](#file-names-types-and-extensions)
    - [Keeping uploaded files](#keeping-uploaded-files)
- [Input in middleware](#input-in-middleware)
    - [Changing input](#changing-input)
    - [Transforming input](#transforming-input)
- [Cookies](#cookies)

<a name="introduction"></a>
## Introduction

Laravel Omega's `Request` gives you everything the client sent: its input, headers, cookies, and uploaded files. If you've used Laravel Classic's request API, you'll recognize its helpers.

<a name="typed-validated-input"></a>
## Typed, validated input

Most forms and API endpoints know exactly what input they expect. Describe that input as a type, and take a `Valid<T>` argument:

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

Your handler runs only once the input fits its type and passes its rules. Otherwise, API clients get a `422` JSON response, and Laravel Omega redirects browser forms back with errors and old input. `Valid<T>` reads the request body, so it must be the handler's last argument. [Validation](validation.md) lists the available rules and covers `request.validate::<T>().await` for when you want to handle errors yourself.

For untyped input, files, or headers, take a `Request` instead, as described below.

<a name="accessing-the-request"></a>
## Accessing the request

To get the current request in a handler, take a `Request` argument:

```rust
use laravel::Request;

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let name = request.string("name").or_abort(422)?;

    // Store the user...

    Redirect::route(users::index, ())
}
```

A handler's `Request` has already read the body, so JSON and form input are ready to use. Like `Valid<T>`, it must be the handler's last argument.

<a name="request-path-host-and-method"></a>
## Request path, host, and method

These methods tell you where the request was sent:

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

Read domain and path parameters with `request.route("user")`, and inspect the [matched route](routing.md#accessing-the-current-route) itself with `request.current_route()`.

`request.ip()` returns the client's IP address, as reported by a [trusted proxy](middleware.md#trusting-proxies) or the connection itself.

To link to the current page with one query parameter changed, such as for sorting or pagination, use `full_url_with_query` to add or replace parameters, and `full_url_without_query` to remove them:

```rust
request.full_url_with_query([("sort", "name")]);   // "https://example.com/users?page=2&sort=name"
request.full_url_with_query([("page", 3)]);        // "https://example.com/users?page=3"
request.full_url_without_query(["page"]);          // "https://example.com/users"
```

<a name="request-headers"></a>
## Request headers

You can read a single header, the bearer token, or every header at once:

```rust
let agent = request.header("user-agent");          // Option<&str>
let token = request.bearer_token();                // from `Authorization: Bearer ...`
let headers = request.headers();                   // every header
```

<a name="content-negotiation"></a>
## Content negotiation

These methods tell you what kind of response the client wants:

```rust
request.wants_json();     // the client's preferred type is JSON
request.expects_json();   // an `api` route, or the client asked for JSON, or made an AJAX request preferring no type in particular
request.ajax();           // an `X-Requested-With: XMLHttpRequest` request
request.prefetch();       // the browser is prefetching the page (`Purpose: prefetch`)
```

To respond in whichever format the client prefers, such as Markdown for an AI agent and HTML for a browser, pass the types you offer to `prefers`. It follows the `Accept` header's order and quality values, and it accepts short names such as `"json"`:

```rust
match request.prefers(&["text/html", "text/markdown"]) {
    Some("text/markdown") => Ok(Response::new(([(header::CONTENT_TYPE, "text/markdown")], markdown))),
    _ => Ok(Response::new(view("docs.page", data! { page }))),
}
```

A client asking for a JSON type such as `application/vnd.api+json` prefers `"json"` too. `prefers` returns `None` when the client accepts none of the types or sent no `Accept` header. `accepts(&["text/csv"])` tells you whether the client accepts any of the given types, and `acceptable_types()` lists every type the client accepts, most preferred first.

The [error handler](errors.md) uses `expects_json` to choose between a JSON error and an HTML page. Unlike Laravel Classic's `expectsJson`, `expects_json` is always true for routes in the `api` group, so API clients get JSON errors even without an `Accept` header.

<a name="input"></a>
## Input

<a name="retrieving-input"></a>
### Retrieving input

You can read all of the user's input the same way, whichever HTTP verb or content type the request used. Input merges the query string with a JSON, URL-encoded, or `multipart/form-data` body:

```rust
let all = request.all();                   // &Map<String, Value>
let name = request.input("name");          // Option<&Value>
```

Use "dot" notation to reach nested input, whether from a JSON body or form fields such as `user[name]` and `tags[]`:

```rust
let name = request.input("user.name");
let first_tag = request.input("tags.0");
```

As in PHP, Laravel Omega ignores form fields nested more than 64 levels deep.

To read only the query string, use `query`:

```rust
let page = request.query("page");          // Option<String>
```

<a name="old-input"></a>
### Old input

When a form fails validation, you'll usually want to refill it with what the user typed. Use `old` to retrieve the input the previous request flashed to the session:

```rust
let name = request.old("name");           // Option<Value>
let first_tag = request.old("tags.0");
```

`old` returns `None` when the field is absent or the request has no session. [Validation](validation.md#errors-and-old-input) flashes input for you when it redirects a failed form. To flash input yourself, use `Redirect::back().with_input(request.all())`.

<a name="typed-input-values"></a>
### Typed input values

Input values are JSON, so these helpers retrieve them as the type you want:

```rust
let name = request.string("name");         // Option<&str>
let age = request.integer("age");          // Option<i64>, parsing strings from forms
let subscribe = request.boolean("subscribe");
```

`boolean` suits checkboxes. It returns `true` for `true`, `1`, `"1"`, `"true"`, `"on"`, and `"yes"`, and `false` for everything else, including missing input.

For any other type, such as a date, an enum, a float, or a list, use `get`. `get` parses numbers and booleans from form and query string text. A value that doesn't fit the type is a `422` error that names the field:

```rust
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status { Active, Archived }

let status: Option<Status> = request.get("status")?;
let max_price: f64 = request.get("max_price")?.unwrap_or(100.0);
let since: Option<jiff::civil::Date> = request.get("since")?;
```

Numbers must fit the requested type, and floats must be finite.

To retrieve a subset of the input, use `only` or `except`:

```rust
let credentials = request.only(&["email", "password"]);
let everything_else = request.except(&["password"]);
```

<a name="determining-if-input-is-present"></a>
### Determining if input is present

Use `has` to check whether a field is present, and `filled` to check that it isn't empty:

```rust
if request.has("name") {
    // The input has a value, even an empty one...
}

if request.filled("name") {
    // The input has a value that isn't empty...
}
```

<a name="deserializing-input"></a>
### Deserializing input

The helpers above suit a field or two. When a handler needs several fields, deserialize the input into a type of your own with `parse`. Unlike `Valid<T>`, `parse` only decodes the input and doesn't run validation rules:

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

`parse` reads form text as whatever type the field asks for, so `age=42` becomes a `u32`, and a checked checkbox's `on` becomes `true`. Nested fields such as `address[city]` or `items[0][sku]` deserialize into nested structs and lists.

If the input doesn't fit, `parse` fails with [`InvalidInput`](errors.md#invalid-input), a `422` error that names every wrong field. It uses Laravel Classic's messages, such as "The email field is required." A `null` field counts as missing unless its type is an `Option`. Remember that `ConvertEmptyStringsToNull` turns empty fields into `null`. In input of more than about a thousand values, the error names only the first missing fields, so a large request can't make decoding slow.

<a name="the-raw-body-and-json"></a>
### The raw body and JSON

Input is always a map of fields, so a JSON body that's a list or a single value, such as `[{"sku": "A"}]`, isn't available as input. Deserialize the whole body into any type with `json` instead:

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

A body that isn't JSON is a `400` error. JSON that doesn't fit the type is a `422` error that names the field, such as "The 1.sku field is required."

When you need the exact bytes the client sent, such as to verify a webhook's signature, use `content`. It returns `None` for `multipart/form-data` bodies, because Laravel Omega doesn't keep their files in memory:

```rust
let payload = request.content().or_abort(400)?;
let signature = request.header("stripe-signature").or_abort(400)?;

verify(payload, signature)?;
```

In [middleware](#input-in-middleware), load the input first.

<a name="body-size"></a>
### Body size

Laravel Omega reads bodies other than multipart forms into memory. A body can be up to 2 MB unless the route sets its own [`LimitBody`](middleware.md#body-size). A larger body gets a `413 Payload Too Large` response. So does a form with more than 1,000 fields, a limit that the `server` section's [`max_input_vars`](configuration.md) option changes. A malformed body, such as invalid JSON, gets a `400 Bad Request` response.

<a name="files"></a>
## Files

<a name="retrieving-uploaded-files"></a>
### Retrieving uploaded files

Files arrive in a `multipart/form-data` body alongside the form's other fields, which you read as ordinary input. Retrieve an uploaded file with `file`, which returns an `UploadedFile`, or check for one with `has_file`:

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

File fields use "dot" notation like input, so `user[avatar]` is `user.avatar`. A `multiple` input named `photos[]` gives you `photos.0`, `photos.1`, and so on. `files` returns all of them at once:

```rust
for photo in request.files("photos") {
    // ...
}
```

`all_files` returns every uploaded file along with its name.

A form with uploads can be up to 16 MB, so give routes that accept large files a [`LimitUploads`](middleware.md#body-size) of their own, such as `.middleware(LimitUploads::megabytes(100))`. As in PHP, a form can also upload at most 20 files and send at most 1,000 other fields. The `server` section's [`max_file_uploads` and `max_input_vars`](configuration.md) options change these limits. A form over any limit gets a `413` response.

<a name="file-names-types-and-extensions"></a>
### File names, types, and extensions

An `UploadedFile` describes the uploaded file:

```rust
let name = avatar.client_name();                // "Taylor's photo.PNG"
let size = avatar.size();                       // in bytes
let content_type = avatar.content_type();       // Some("image/png")
let extension = avatar.extension();             // Some("png")
```

As in Laravel Classic, Laravel Omega detects `content_type` and `extension` from the file's bytes rather than from the name the user supplied. They're `None` for formats it doesn't recognize, such as plain text. Detection identifies the format but doesn't validate the contents.

> [!WARNING]
> `client_name`, `client_extension`, and `client_content_type` return what the user's browser claimed. Never trust them to decide what a file is, and never use the client name as a path.

<a name="keeping-uploaded-files"></a>
### Keeping uploaded files

Laravel Omega streams uploads to temporary files in the system's temporary directory and deletes them once the request is done with them. To keep an upload, read it with `bytes`, or copy it from its `path`:

```rust
let directory = laravel::config().app.storage_path("app/avatars");
tokio::fs::create_dir_all(&directory).await?;
let path = directory.join(format!("{}.png", user.id));
tokio::fs::copy(avatar.path(), &path).await?;
```

Name the copy yourself, as above, rather than with `client_name`.

> [!NOTE]
> `TMPDIR` changes the temporary directory. Some containers keep it in memory, so make sure it has room for your largest uploads.

> [!NOTE]
> Laravel Classic's `store` and `storeAs` methods, which save files to a filesystem disk, aren't available yet.

<a name="input-in-middleware"></a>
## Input in middleware

[Middleware](middleware.md) receive a `Request` too, but the request doesn't read its body until something asks for it, so middleware that never look at input never wait for the body. To read body input in middleware, load it first:

```rust
request.load_input().await?;

let name = request.string("name");
```

<a name="changing-input"></a>
### Changing input

Middleware can change the input the rest of your application sees. These methods may need to read the body, so they're `async`:

```rust
request.merge(json!({ "source": "import" })).await?;     // add input, replacing the same keys
request.replace(json!({ "only": "this" })).await?;       // replace all input

let input = request.input_mut().await?;                   // &mut Map<String, Value>
input.remove("internal");
```

<a name="transforming-input"></a>
### Transforming input

To change input whenever it's read, without reading the body only for that, use `transform_input`, much like Laravel Classic's `TransformsRequest`. The transform runs on any input read so far, and again on the body once the request reads it. Transforms run in the order middleware added them:

```rust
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

Laravel Omega's own `TrimStrings` and `ConvertEmptyStringsToNull` middleware work this way.

<a name="cookies"></a>
## Cookies

To read a cookie the browser sent, use `cookie`. Routes in the `web` middleware group receive it already decrypted:

```rust
let theme = request.cookie("theme");     // Option<String>
```

To set or delete cookies, attach them to the response with [`with_cookie` and `without_cookie`](cookies.md#sending-cookies). Attaching cookies to the response doesn't change the cookies on the incoming request.
