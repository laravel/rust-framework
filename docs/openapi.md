# OpenAPI

- [Introduction](#introduction)
- [Installation](#installation)
- [Describing handlers](#describing-handlers)
    - [What's inferred](#whats-inferred)
    - [Validation rules](#validation-rules)
- [Serving the document](#serving-the-document)
- [Writing the document to a file](#writing-the-document-to-a-file)

<a name="introduction"></a>
## Introduction

When a mobile app, a partner, or another team calls your API, they need to know its paths, what each one accepts, and what it responds with. An [OpenAPI](https://www.openapis.org) document describes exactly that, and tools read it to render API references, generate clients in other languages, and test the API.

Laravel writes an OpenAPI 3.1 document for you, from your [API routes](routing.md#the-default-route-files) and the types your handlers take and return. Your handlers' signatures already say most of what the document needs, so you add little more than a doc comment.

<a name="installation"></a>
## Installation

Enable Laravel's `openapi` feature, and add the [`schemars`](https://docs.rs/schemars) crate, whose `JsonSchema` derive describes your types:

```toml
laravel-rust = { path = "../rust-framework", features = ["openapi"] }
schemars = "1"
```

<a name="describing-handlers"></a>
## Describing handlers

Derive `JsonSchema` on the types your handlers take and return, next to `Deserialize` or `Serialize`. The schemas follow your `serde` attributes, such as `rename_all`, and your doc comments become their descriptions. Then mark each handler with `#[openapi::operation]`:

```rust
use laravel::http::Created;
use laravel::openapi;
use laravel::prelude::*;
use laravel::validation::{Valid, Validate};
use schemars::JsonSchema;

#[derive(Deserialize, Validate, JsonSchema)]
#[validate(anyone)]
pub struct NewUser {
    /// The user's display name.
    #[validate(required, max_length = 100)]
    name: String,
    #[validate(required, email)]
    email: String,
}

#[derive(Serialize, JsonSchema)]
pub struct UserResource {
    id: u64,
    name: String,
}

/// Create a user.
///
/// The user may sign in as soon as the request succeeds.
#[openapi::operation]
pub async fn store(Valid(input): Valid<NewUser>) -> laravel::Result<Created<UserResource>> {
    Ok(Created(UserResource { id: 1, name: input.name }))
}
```

For `route.post("/users", users::store)` in your API routes, the document's `POST /api/users` has the summary "Create a user." from the doc comment's first paragraph, and the rest as its description. It accepts a JSON `NewUser` whose `name` has a `maxLength` of 100, and responds with a `201` and a `UserResource`, a `422` when validation fails, or a `500`.

The attribute leaves the handler unchanged. It goes on an async function without generic parameters.

<a name="whats-inferred"></a>
### What's inferred

The document describes every route in your API routes that has a handler, including handlers without the attribute. Each operation's tag is the handler's module, and its ID is the handler's path after your `handlers` module, so `app::http::handlers::users::store` is the operation `users.store`, tagged `users`. Each path parameter is a string, and a route with an [optional parameter](routing.md#optional-parameters) is two paths, one without it.

A described handler's arguments say what the operation accepts:

| Argument | Describes |
| --- | --- |
| `Valid<T>`, `ValidRequest<T>` | A query parameter for each of `T`'s fields on `GET` and `DELETE` routes, or a JSON body on the others, with a `422` response |
| `Json<T>` | A JSON body |
| `Params<T>` | The path parameters' types |

Its return type says what the operation responds with:

| Return type | Describes |
| --- | --- |
| `Json<T>` | A `200` with a JSON `T` |
| `Created<T>` | A `201` with a JSON `T` |
| `NoContent` | A `204` |
| `String`, `&'static str` | A `200` with text |
| `Html`, `View` | A `200` with HTML |
| `laravel::Result<T>` | `T`'s response, and a `500` |

Other arguments, such as `Request` or `Inject<T>`, describe nothing, and neither do other return types, such as `Response` or `impl IntoResponse`. An operation without a success response gets a `200`.

The `422` and `500` responses have the [JSON body](validation.md#validation-responses) your API responds with, which the document describes once and shares.

<a name="validation-rules"></a>
### Validation rules

A `Valid<T>` argument adds `T`'s validation rules to its schema, along with the rules of the types it nests. Rules that JSON Schema can express become constraints:

| Rule | Constraint |
| --- | --- |
| `required` | The field is `required` |
| `min_length`, `max_length` | `minLength`, `maxLength` |
| `min_value`, `max_value`, `between` | `minimum`, `maximum` |
| `multiple_of` | `multipleOf` |
| `min_items`, `max_items`, `distinct` | `minItems`, `maxItems`, `uniqueItems` |
| `one_of` | `enum` |
| `email`, `url`, `uuid`, `ipv4`, `ipv6`, `date`, `datetime` | The `email`, `uri`, `uuid`, `ipv4`, `ipv6`, `date`, and `date-time` formats |
| `regex` | `pattern`, unless it has inline flags such as `(?i)` |

Rules that compare fields, such as `required_if` or `confirmed`, and custom rules aren't part of the schema. They still run, and their errors are in the `422` response.

<a name="serving-the-document"></a>
## Serving the document

Register a route for the document with `openapi` in your API routes. It serves the document as JSON:

```rust
pub fn routes(route: &mut Router) {
    route.post("/users", users::store);

    // GET /api/openapi.json...
    route.openapi("/openapi.json");
}
```

Anyone who may request the route can read your API's paths and types, so add middleware to it if your API isn't public. The document's server is your application's URL, from `APP_URL`, and its title is your application's name.

<a name="writing-the-document-to-a-file"></a>
## Writing the document to a file

The `openapi:generate` command writes the document to `openapi.json` in your application's directory, or to the path you give it:

```shell
cargo run -- openapi:generate
cargo run -- openapi:generate --path=public/openapi.json
```

You may commit the file to review how each change affects your API, or hand it to a client generator in CI.
