# Building APIs

- [Introduction](#introduction)
- [Your first endpoint](#your-first-endpoint)
- [Writing resources](#writing-resources)
    - [Model resources](#model-resources)
    - [Creating a record](#creating-a-record)
    - [Custom resources](#custom-resources)
- [Authenticating requests](#authenticating-requests)
- [Listing resources](#listing-resources)
    - [Filtering and sorting](#filtering-and-sorting)
    - [Including relationships](#including-relationships)
    - [Authorizing an include](#authorizing-an-include)
- [Documenting your API](#documenting-your-api)
    - [Describing an endpoint](#describing-an-endpoint)
    - [Describing your data](#describing-your-data)
    - [Exporting an OpenAPI document](#exporting-an-openapi-document)
    - [Publishing with Mintlify](#publishing-with-mintlify)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

When building an API, you often need a transformation layer between your models and the JSON responses returned to clients. For example, a client listing their projects might need each project's name and outstanding invoices, without seeing the internal notes your team keeps on the account.

Laravel's API resources let you choose the exact fields to return and the relationships a client may request, filter, or sort by. Once you're ready to share your endpoints, Laravel inspects your routes, resources, and validation rules to generate an [OpenAPI](https://www.openapis.org/) 3.1 document automatically.

You can preview that specification locally with an interactive explorer, or export it and publish polished, interactive API documentation on services like [Mintlify](https://www.mintlify.com/), [Scalar](https://scalar.com/), and [ReadMe](https://readme.com/). Because the specification is generated directly from your Rust types and validation rules, your API reference, request playgrounds, and generated client SDKs stay in sync as your application evolves.

<a name="your-first-endpoint"></a>
## Your first endpoint

Let's start with an endpoint that tells a client which currencies your application accepts. In `src/http/handlers/billing.rs`, write a [handler](handlers.md) that returns the currency codes as JSON:

```rust
use laravel::prelude::*;

/// List supported currencies
///
/// Use one of these currency codes when you create an invoice.
#[laravel::endpoint]
pub async fn currencies() -> Json<Vec<String>> {
    Json(vec!["USD".into(), "EUR".into()])
}
```

Declare `pub mod billing;` in `src/http/handlers/mod.rs`. Then, register the route in `src/routes/api.rs`. Laravel adds the `/api` prefix to routes in this file, so a client may now make a `GET` request to `/api/currencies`:

```rust
use laravel::prelude::*;

use crate::http::handlers::billing;

pub fn routes(route: &mut Router) {
    route.get("/currencies", billing::currencies);
}
```

To try your endpoint, start your application as usual, then run `api:docs` in another terminal to open the interactive reference in [Scalar](https://scalar.com/):

```shell
laravel api:docs
```

The `api:docs` command runs a separate local server (requiring `APP_ENV=local`) rather than adding a documentation route to your application, so restart the command whenever you change an endpoint to see the updated reference.

Laravel uses the first paragraph of the handler's doc comment as the endpoint's summary and any following paragraphs as its description. The route supplies the HTTP method and path, while the return type (`Json<Vec<String>>`) tells clients to expect an array of strings.

The `#[laravel::endpoint]` attribute only adds a handler's routes to your OpenAPI documentation, so you may omit it on internal routes you don't want to publish. To control who may call a route, use [authentication](#authenticating-requests) and [authorization](authorization.md).

<a name="writing-resources"></a>
## Writing resources

Resources define the exact JSON shape your endpoints return and document each field in your OpenAPI specification. By listing only the fields you want to expose, you can add columns to your models later without accidentally leaking internal data to API clients.

You may keep resources shared across multiple endpoints in a `src/http/resources/` directory (for example, `src/http/resources/project.rs`), or define a resource directly alongside the handlers that use it in `src/http/handlers/`.

<a name="model-resources"></a>
### Model resources

Most API endpoints return data backed by a [model](models.md). Suppose your application has a `Project` model with an ID, a name, a team ID, and some internal notes. Annotate a resource struct with `#[laravel::resource(model = Project)]` and list only the fields your clients need:

```rust
use laravel::prelude::*;

use crate::models::{Project, User};
use crate::policies::ProjectPolicy;

#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
}

/// Get a project
#[laravel::endpoint(response(403, "You can't view this project."))]
pub async fn show(
    Authenticated(user): Authenticated<User>,
    project: Project,
) -> laravel::Result<Json<ProjectResource>> {
    user.authorize(ProjectPolicy::view, &project).await?;

    Ok(Json(ProjectResource::from(project)))
}
```

For a route like `/projects/{project}`, [route model binding](models.md#route-model-binding) finds the project or returns a `404` response. If the route binds a different column, such as `/projects/{project:slug}`, Laravel uses that column's type in the OpenAPI document as well. Once the policy allows the user to view the project, `ProjectResource::from` copies its `id` and `name`, leaving internal columns out of the response.

<a name="computed-fields"></a>
#### Computed fields

Sometimes a client needs a value your model doesn't store directly, such as a formatted identifier or a derived flag. Keep `model = Project` and add `#[from(...)]` with a closure or function that borrows the model:

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
    #[from(|project| format!("prj_{}", project.id))]
    pub public_id: String,
}
```

Laravel computes each `#[from(...)]` field before copying the remaining columns, so you can read fields from the model even when the resource also returns them directly. Because computed fields aren't database columns, you can't combine `#[from(...)]` with `#[filterable]`, `#[sortable]`, or `#[include]`.

<a name="creating-a-record"></a>
### Creating a record

Clients don't always send the same fields they receive. When creating a project, the client supplies a name, the application chooses the team, and the database assigns the ID. Describe the client's part with a [validated input](validation.md) and return the new project with a `201 Created` status:

```rust
use laravel::http::Created;
use laravel::model::create;
use serde_json::json;

#[laravel::input(fills = Project)]
#[validate(authenticated)]
pub struct NewProject {
    /// The project name shown on the dashboard.
    #[validate(required, max_length(80))]
    pub name: String,
}

/// Create a project
///
/// The project belongs to your current team.
#[laravel::endpoint(example = json!({ "name": "Atlas" }))]
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewProject>,
) -> laravel::Result<Created<ProjectResource>> {
    let project = create!(Project { team_id: user.team_id, ..input }).await?;

    Ok(Created(ProjectResource::from(project)))
}
```

If the client sends malformed JSON, Laravel returns a `400` response; if the JSON is valid but `name` is missing, empty, or longer than 80 characters, Laravel returns a `422` response with the validation errors. Those same validation rules are reflected in your OpenAPI schema so clients know `name` is required and capped at 80 characters, and updating the rule automatically updates the schema the next time you export.

<a name="custom-resources"></a>
### Custom resources

When an endpoint returns JSON that doesn't map directly to a database table, such as an account summary showing how many invoices a client has left to pay and how much they owe, omit `model = ...` and define a plain `#[laravel::resource]` struct:

```rust
#[laravel::resource]
pub struct Balance {
    pub unpaid_invoices: u32,
    /// The outstanding balance in cents.
    pub amount: i64,
}
```

You can now return `Json(Balance { unpaid_invoices: 2, amount: 12500 })` from a handler. Laravel serializes the struct as a JSON object and includes each field's doc comment in your API reference.

<a name="authenticating-requests"></a>
## Authenticating requests

When you enable [personal access tokens](api-authentication.md) with `auth.tokens()` and protect routes in `src/routes/api.rs` with `Authenticate`, Laravel documents those routes as bearer token endpoints automatically. Here, all three project handlers require a token, and `index` also checks for the `projects:read` scope:

```rust
use laravel::auth::{Authenticate, RequireScopes};
use laravel::prelude::*;

use crate::http::handlers::projects;

pub fn routes(route: &mut Router) {
    route.middleware(Authenticate).group(|route| {
        route
            .get("/projects", projects::index)
            .middleware(RequireScopes::all(["projects:read"]));

        route.get("/projects/{project}", projects::show);
        route.post("/projects", projects::store);
    });
}
```

When a client omits the bearer token or sends an invalid one, `Authenticate` returns a `401` response. If you also enable `stateful_api()` for a [single-page app](api-authentication.md#single-page-apps), Laravel lists both bearer tokens and the session cookie as alternatives. Attaching `RequireScopes::all` or `RequireScopes::any` adds a `403` response and notes the required scopes in the endpoint's description.

If you use a custom [request guard](authentication.md#request-guards) with `Authenticate::via`, annotate its `RequestGuard` implementation with `#[laravel::security(bearer)]` so the API explorer sends the token in the `Authorization` header:

```rust
use laravel::auth::RequestGuard;

#[laravel::security(bearer)]
impl RequestGuard for ApiTokens {
    // ...
}
```

If your guard reads an API key from a custom header instead, use `#[laravel::security(api_key, header = "X-API-Key")]`. The attribute only describes how clients send a credential; attach the guard with `Authenticate::via::<ApiTokens>()` to require it on your routes. If you accept [more than one guard](authentication.md#fallback-guards), annotate each one and Laravel will list them as alternatives in the reference.

<a name="listing-resources"></a>
## Listing resources

When returning a list of models, you may let clients filter, sort, and include relationships directly from the fields defined on your resource using `ApiQuery<T>`. For custom parameters that don't map to resource fields, such as a date range on a report, use a [query string input](requests.md#query-string-input) (`Query<T>`) instead, and Laravel will document each field as a separate query parameter.

<a name="filtering-and-sorting"></a>
### Filtering and sorting

Suppose your dashboard shows all of a team's projects, but your mobile app only needs the active ones. Rather than write a second endpoint, let clients ask for projects by status and choose the order they appear in. Once you've added a `status` column to `Project`, mark the fields clients may filter and sort on `ProjectResource`:

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    #[sortable]
    pub name: String,
    #[filterable]
    pub status: String,
}
```

Next, take an `ApiQuery<ProjectResource>` argument in the `index` handler. Start with the projects the user may see, then apply the client's choices to that query:

```rust
use laravel::pagination::Paginator;

/// List projects
#[laravel::endpoint]
pub async fn index(
    Authenticated(user): Authenticated<User>,
    query: ApiQuery<ProjectResource>,
) -> laravel::Result<Json<Paginator<ProjectResource>>> {
    let projects = Project::query()
        .filter(Project::team_id.eq(user.team_id))
        .apply(query)
        .paginate(25)
        .await?;

    Ok(Json(projects))
}
```

Now a client can request the second page of active projects, in reverse alphabetical order:

```http
GET /api/projects?filter[status]=active&sort=-name&page=2
```

Each filter looks for an exact match, and clients may sort by one field at a time (omitting the leading `-` for ascending order). The model's primary key breaks ties, and sending an unknown filter or sort field returns a `400` response.

The [paginator](pagination.md#converting-results-to-json) includes the matching resources under `data`, alongside the total number of matches and links to the other pages. You may also call `simple_paginate` to return a `SimplePaginator<ProjectResource>` without a total count, or `cursor_paginate` to return a `CursorPaginator<ProjectResource>` that uses a `cursor` query parameter instead of `page`. For a short list that doesn't need pagination, call `get()` instead and return `Json<Vec<ProjectResource>>`. When you only need the first matching resource, call `first()` or `first_or_fail()`.

<a name="including-relationships"></a>
### Including relationships

Most clients won't need a list of invoices every time they request a project. To let a client ask for them when it does, define an `InvoiceResource` and add an `#[include]` field named after the project's `invoices` [relationship](model-relationships.md):

```rust
use crate::models::Invoice;

#[laravel::resource(model = Invoice)]
pub struct InvoiceResource {
    pub id: i64,
    pub amount: i64,
}

#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    #[sortable]
    pub name: String,
    #[filterable]
    pub status: String,
    #[include]
    pub invoices: Vec<InvoiceResource>,
}
```

When a client requests `/api/projects?include=invoices`, Laravel eager loads the invoices for the page of projects together. Here's one project from the response:

```json
{
    "id": 42,
    "name": "Atlas",
    "status": "active",
    "invoices": [{ "id": 7, "amount": 12500 }]
}
```

A project with no invoices has an empty `invoices` array. If the client doesn't request invoices, Laravel omits the field altogether, even if you loaded the invoices for some other reason. For a single related record, use its resource type instead of a `Vec`. If the relationship is nullable, use `Option<OwnerResource>` so a requested but missing owner appears as `null`.

Clients may request several direct relationships by separating their names with commas, such as `?include=owner,invoices`, when both fields allow it.

By default, Laravel allows up to 100 invoices per project. You may set a smaller limit with `#[include(limit = 10)]`. If any project on the page exceeds the limit, Laravel returns a `400` response for the whole page rather than sending a partial list. For a long invoice history, give invoices their own paginated route.

<a name="loading-includes-on-a-single-model"></a>
#### Loading includes on a single model

When a `show` endpoint already receives a bound model, clients may still want to request related records with `?include=invoices`. Take an `ApiIncludes<ProjectResource>` argument instead of `ApiQuery<ProjectResource>`, then call `load` to fetch only the requested relationships onto that model:

```rust
/// Get a project
#[laravel::endpoint(response(403, "You can't view this project."))]
pub async fn show(
    Authenticated(user): Authenticated<User>,
    project: Project,
    query: ApiIncludes<ProjectResource>,
) -> laravel::Result<Json<ProjectResource>> {
    user.authorize(ProjectPolicy::view, &project).await?;

    let project = query.load(project).await?;

    Ok(Json(project))
}
```

Because `ApiIncludes` accepts only `include`, Laravel documents only the `include` parameter on `/projects/{project}` and rejects `filter` or `sort` parameters with a `400` response. When the client leaves `include` out, `load` runs no extra queries.

<a name="authorizing-an-include"></a>
### Authorizing an include

Suppose everyone on the team may list projects, but only the people who manage billing may view invoices. Even then, they should only see invoices you've issued. Check the user's permission when the client asks for invoices, then use `constrain` to leave drafts out of the response:

```rust
use laravel::pagination::Paginator;

use crate::policies::BillingPolicy;

/// List projects
#[laravel::endpoint(response(403, "You can't view invoices for this team."))]
pub async fn index(
    Authenticated(user): Authenticated<User>,
    query: ApiQuery<ProjectResource>,
) -> laravel::Result<Json<Paginator<ProjectResource>>> {
    if query.includes(ProjectResource::invoices) {
        user.authorize(BillingPolicy::view, ()).await?;
    }

    let query = query.constrain(
        ProjectResource::invoices,
        Invoice::issued_at.is_not_null(),
    );

    let projects = Project::query()
        .filter(Project::team_id.eq(user.team_id))
        .apply(query)
        .paginate(25)
        .await?;

    Ok(Json(projects))
}
```

While `filter` limits which projects appear in the response, `constrain` applies only to the invoices Laravel loads for those projects, so a project with only draft invoices still appears with an empty `invoices` array when requested.

The `#[include]` attribute doesn't check permissions. If another endpoint accepts `ApiQuery` or `ApiIncludes` for the same resource, call `includes` and `constrain` there too, or use a resource without the `invoices` field.

<a name="documenting-your-api"></a>
## Documenting your API

Laravel inspects your routes, resources, and validated inputs to build an OpenAPI 3.1 specification automatically. You may customize how individual endpoints and data types appear, export the specification to a file, or publish it alongside handwritten guides.

<a name="describing-an-endpoint"></a>
### Describing an endpoint

Laravel groups endpoints by their handler module. For example, `projects::store` appears under **Projects** with the operation ID `createProject`. Many client generators use this ID as a method name, so if you plan to move the handler or publish an SDK, you may give the operation a permanent ID and group with `id` and `tag`.

The return type describes the successful response. For example, `Json<T>` returns `200`, `Created<T>` returns `201`, and `NoContent` returns `204` without a body. Laravel also documents errors that may occur before it calls your handler, such as the `404` for a missing model.

To document a decision your handler makes, add a `response` to the attribute. For example, if `store` rejects a duplicate name and returns a `ProjectConflict` resource, describe the conflict alongside the example request:

```rust
#[laravel::endpoint(
    id = "createProject",
    tag = "Projects",
    example = json!({ "name": "Atlas" }),
    response(
        409,
        ProjectConflict,
        "The team already has a project by that name.",
    ),
)]
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewProject>,
) -> laravel::Result<Created<ProjectResource>> {
    // ...
}
```

You may omit the response type to supply a description alone. If you build a response by hand or return `Json<Value>`, specify the successful response too, as in `response(200, ProjectResource, "The requested project.")`. An explicit success response replaces the response Laravel would infer from your handler's return type, and these descriptions never change what your handler actually returns.

When you add an `example`, Laravel checks it against the handler's request body type during export. If you rename a field or change its type without updating the example, `api:export` fails rather than publishing a stale example.

<a name="describing-your-data"></a>
### Describing your data

Laravel describes the fields on `#[laravel::input]`, `#[laravel::query]`, and `#[laravel::resource]` structs for you. If you already have a type that serializes to JSON, derive `ApiSchema` to include it in an endpoint. For example, a client should be able to see the status values it may send, spelled as they appear in JSON:

```rust
use laravel::ApiSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, ApiSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    OnHold,
    Archived,
}
```

An input and a response may have different shapes even when they share a Rust type. For example, a field with a default may be omitted from the request but always appear in a response, so Laravel describes each direction separately. Rules that depend on the current user or a database lookup still run when a request arrives; explain those requirements in the field's doc comment.

<a name="exporting-an-openapi-document"></a>
### Exporting an OpenAPI document

Laravel uses your application's name and URL for the reference by default. To give the API a different name or point the explorer at a sandbox where developers can try requests, set these values in `.env`:

```ini
API_TITLE="Projects API"
API_VERSION=1.0.0
API_SERVER=https://sandbox.example.com
```

Omit the `/api` prefix from `API_SERVER` because your routes already include it. To generate an OpenAPI 3.1 document, run the `api:export` command from your application directory:

```shell
laravel api:export --output docs/openapi.json
```

Laravel writes a single file with the schemas it references. You can give the file to a client generator or commit it alongside your documentation. If two handlers use the same operation ID, the export fails so you can give each one a distinct name.

<a name="publishing-with-mintlify"></a>
### Publishing with Mintlify

A developer making their first request needs to know where to get a token. You can write those instructions yourself and let [Mintlify](https://www.mintlify.com/docs/api-playground/organize-endpoints) generate the reference for each endpoint. In your Mintlify project, put `openapi.json` beside `docs.json` and write the guide in `api/authentication.mdx`. Then, add both to the navigation in `docs.json`:

```json
{
    "navigation": {
        "groups": [
            { "group": "Getting started", "pages": ["api/authentication"] },
            { "group": "API reference", "openapi": "openapi.json" }
        ]
    }
}
```

As you add endpoints, export `openapi.json` again. Your guide and navigation stay as you wrote them.

<a name="testing"></a>
## Testing

When you publish an API, the fields you leave out matter as much as the ones you return. Use `assert_exact_json` to catch a change that exposes an extra field. You can also inspect the document Laravel builds for your test application without writing it to disk:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn clients_can_discover_the_supported_currencies(app: Application) {
    app.get("/api/currencies")
        .await
        .assert_ok()
        .assert_exact_json(json!(["USD", "EUR"]));

    let spec = laravel::api::document().unwrap();
    let endpoint = &spec["paths"]["/api/currencies"]["get"];

    assert_eq!(endpoint["summary"], "List supported currencies");
}
```
