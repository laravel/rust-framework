# Building APIs

- [Introduction](#introduction)
- [Your first endpoint](#your-first-endpoint)
- [Defining resources](#defining-resources)
    - [Model resources](#model-resources)
    - [Custom resources](#custom-resources)
- [Authenticating requests](#authenticating-requests)
- [Creating resources](#creating-resources)
- [Querying resources](#querying-resources)
    - [Filtering and sorting](#filtering-and-sorting)
    - [Including relationships](#including-relationships)
    - [Authorizing includes](#authorizing-includes)
    - [Custom query parameters](#custom-query-parameters)
- [Documenting your API](#documenting-your-api)
    - [Describing an endpoint](#describing-an-endpoint)
    - [Describing your data](#describing-your-data)
    - [Exporting an OpenAPI document](#exporting-an-openapi-document)

<a name="introduction"></a>
## Introduction

When building an API, you often need a transformation layer between your models and the JSON responses returned to clients. For example, a client listing their projects might need each project's name and outstanding invoices, without seeing the internal notes your team keeps on the account.

Laravel's API resources let you choose the exact fields to return and the relationships a client may request, filter, or sort by. Once you're ready to share your endpoints, you can generate an [OpenAPI](https://www.openapis.org/) 3.1 document directly from your routes, resources, and validation rules using `laravel api:export`.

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

<a name="defining-resources"></a>
## Defining resources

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
    /// The project's unique identifier.
    pub id: i64,
    /// The project name shown on the dashboard.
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

For a route like `/projects/{project}`, [route model binding](models.md#route-model-binding) finds the project or returns a `404` response. If the route binds a different column, such as `/projects/{project:slug}`, Laravel uses that column's type in the OpenAPI document as well. Any `///` doc comments you add to resource fields are included as field descriptions in your generated OpenAPI schema.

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

Laravel computes each `#[from(...)]` field before copying the remaining columns, so you can read fields from the model even when the resource also returns them directly. Because computed fields aren't database columns, you can't combine `#[from(...)]` with `#[filterable]`, `#[sortable]`, or `#[includable]`.

<a name="conditional-fields"></a>
#### Conditional fields

Sometimes you may want to omit a field from the JSON response entirely when it has no value or when only certain users should see it. Mark an `Option<T>` field with `#[omit_if_none]` so Laravel drops the key whenever its value is `None` (and marks the property as optional in your OpenAPI specification):

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
    #[omit_if_none]
    pub archived_at: Option<Timestamp>,
    #[omit_if_none]
    #[from(|_| None)]
    pub internal_notes: Option<String>,
}
```

For fields that should only be revealed to certain users, `#[from(|_| None)]` tells `ProjectResource::from` to always initialize the field to `None` instead of copying it from the model. That way it stays omitted by default until your handler explicitly populates it:

```rust
let notes = project.internal_notes.clone();
let mut resource = ProjectResource::from(project);

resource.internal_notes = user.is_admin().then_some(notes);

Ok(Json(resource))
```

`#[omit_if_none]` works on custom `#[laravel::resource]` structs as well.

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

Laravel also documents the `401` and `403` responses for these middleware automatically, and notes any scopes required by `RequireScopes::all` or `RequireScopes::any` in the endpoint's description.

If you use a custom [request guard](authentication.md#request-guards) with `Authenticate::via`, annotate its `RequestGuard` implementation with `#[laravel::security(bearer)]` so Laravel documents the `Authorization: Bearer` security scheme in your OpenAPI specification:

```rust
use laravel::auth::RequestGuard;

#[laravel::security(bearer)]
impl RequestGuard for ApiTokens {
    // ...
}
```

If your guard reads an API key from a custom header instead, use `#[laravel::security(api_key, header = "X-API-Key")]`. The attribute only describes how clients send a credential; attach the guard with `Authenticate::via::<ApiTokens>()` to require it on your routes. If you accept [more than one guard](authentication.md#fallback-guards), annotate each one and Laravel will list them as alternatives in the reference.

<a name="creating-resources"></a>
## Creating resources

When accepting incoming data to create a new record, define a [validated input](validation.md) for the fields the client sends and return the created resource wrapped in `Created` so Laravel responds with a `201 Created` status:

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

Laravel validates incoming requests against your `#[laravel::input]` struct automatically and returns any validation errors as JSON. Those same validation rules are reflected in the generated OpenAPI schema so clients can see that `name` is required and limited to 80 characters.

<a name="querying-resources"></a>
## Querying resources

When exposing collections of records over an API, clients rarely want every row in the same order every time. One integration might only need active projects sorted alphabetically, while another wants recent projects along with their invoices.

Rather than hand-coding query-string parsing and allow-lists on every `GET` endpoint, Laravel lets you declare which fields on a resource may be filtered, sorted, or included, then accept `ApiQuery<T>` in your handler. Laravel validates the incoming query parameters, applies them to your model query, and documents every allowed filter, sort, and include in your OpenAPI specification automatically.

<a name="filtering-and-sorting"></a>
### Filtering and sorting

Often, API consumers need to filter records by a specific attribute or sort the results in a particular order. Rather than writing separate endpoints for each view, mark the fields clients may filter and sort on `ProjectResource`:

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

Next, accept an `ApiQuery<ProjectResource>` argument in your `index` handler. Scope your base query to the projects the user is allowed to see, then pass the `ApiQuery` to `apply` so Laravel adds the client's requested filters, sorting, and eager-loaded relationships to the query:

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

Now clients can filter by `status`, sort by `name`, and paginate the results:

```http
GET /api/projects?filter[status]=active&sort=-name&page=2
```

Each `filter[field]=value` parameter returns only rows whose column equals that exact value (for example, `filter[status]=active` matches projects where `status` is `"active"`).

The `sort` parameter orders the results by a single `#[sortable]` field. Pass the field name on its own for ascending order, or prefix it with `-` for descending order:

```http
GET /api/projects?sort=name
GET /api/projects?sort=-name
```

In the example above, `paginate` returns a [`Paginator`](pagination.md#converting-results-to-json) with the matching resources under `data`, the total count, and pagination links. You may also call `simple_paginate`, `cursor_paginate`, or `get` depending on how your endpoint should return results:

```rust
let projects = Project::query()
    .filter(Project::team_id.eq(user.team_id))
    .apply(query)
    .cursor_paginate(25)
    .await?;
```

<a name="including-relationships"></a>
### Including relationships

Sometimes API consumers need related records alongside a resource without making a second HTTP request. For example, suppose your `Project` model defines an `invoices` [relationship](model-relationships.md) and clients occasionally want a project's invoices included in the response. Define an `InvoiceResource` and add an `#[includable]` field matching the relationship's name on `ProjectResource`:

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
    /// Issued invoices belonging to this project.
    #[includable]
    pub invoices: Vec<InvoiceResource>,
}
```

Once a relationship is marked with `#[includable]`, clients can request it using the `include` query parameter, such as `/api/projects?include=invoices`. Laravel eager loads the invoices for the entire page of projects together and includes them in the response:

```json
{
    "id": 42,
    "name": "Atlas",
    "status": "active",
    "invoices": [{ "id": 7, "amount": 12500 }]
}
```

If the client doesn't request `invoices`, Laravel omits the field from the JSON response altogether. When a project has no invoices and the client requests them, Laravel returns an empty `invoices` array. Clients may request multiple relationships at once by separating their names with commas, such as `?include=owner,invoices`.

<a name="single-and-nullable-relationships"></a>
#### Single and nullable relationships

For `BelongsTo` or `HasOne` relationships that return a single related model, use the related resource type directly instead of a `Vec`. If the relationship is nullable (for example, a project whose `owner` may be unassigned), wrap the resource in `Option` so a missing record serializes as `null` when requested:

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
    #[includable]
    pub team: TeamResource,
    #[includable]
    pub owner: Option<UserResource>,
}
```

<a name="limiting-included-records"></a>
#### Limiting included records

By default, Laravel allows up to 100 related records per parent model when including a `HasMany` or `ManyToMany` relationship. To lower that cap, pass `limit` to the `#[includable]` attribute:

```rust
#[laravel::resource(model = Project)]
pub struct ProjectResource {
    pub id: i64,
    pub name: String,
    #[includable(limit = 10)]
    pub invoices: Vec<InvoiceResource>,
}
```

If any parent model on the page has more related records than the limit allows, Laravel returns a `400` response instead of returning a silently truncated list. For relationships that can grow large, expose them on their own paginated endpoint instead.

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

<a name="authorizing-includes"></a>
### Authorizing includes

Sometimes a user is allowed to view a parent resource, but only certain users should be able to include a sensitive relationship, or only a subset of those related records should be returned. Use `query.includes` to check whether the client requested a relationship so you can authorize it, and `query.constrain` to filter the related records before they are loaded. For example, if everyone on a team may list projects but only billing managers may view finalized invoices:

```rust
use laravel::pagination::Paginator;

use crate::policies::InvoicePolicy;

/// List projects
#[laravel::endpoint(response(403, "You can't view invoices for this team."))]
pub async fn index(
    Authenticated(user): Authenticated<User>,
    query: ApiQuery<ProjectResource>,
) -> laravel::Result<Json<Paginator<ProjectResource>>> {
    if query.includes(ProjectResource::invoices) {
        user.authorize(InvoicePolicy::view_any, ()).await?;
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

<a name="custom-query-parameters"></a>
### Custom query parameters

For query parameters that don't map directly to fields on a resource, such as a date range on a billing report, define a [query string input](requests.md#query-string-input) with `#[laravel::query]` and accept `Query<T>` in your handler. Laravel documents each field as a separate query parameter in your OpenAPI specification along with its type and doc comment:

```rust
use laravel::prelude::*;
use laravel::time::civil::Date;

#[laravel::query]
pub struct ReportFilters {
    /// Include activity on or after this date.
    pub from: Date,
    /// Include activity on or before this date.
    pub to: Date,
}

/// Get a billing summary
#[laravel::endpoint]
pub async fn summary(
    Authenticated(user): Authenticated<User>,
    Query(filters): Query<ReportFilters>,
) -> laravel::Result<Json<Balance>> {
    // ...
}
```

<a name="documenting-your-api"></a>
## Documenting your API

When you run `laravel api:docs` or `laravel api:export`, Laravel inspects your routes, resources, and validated inputs to build an OpenAPI 3.1 specification. You may also customize how individual endpoints and data types appear, export the specification to a file, or publish it alongside handwritten guides.

<a name="describing-an-endpoint"></a>
### Describing an endpoint

The `#[laravel::endpoint]` attribute accepts optional parameters to customize how an endpoint appears in your generated OpenAPI specification.

<a name="operation-ids-and-tags"></a>
#### Operation IDs and tags

In OpenAPI, every endpoint has a unique identifier called an `operationId` (such as `createProject`) and a tag that groups related endpoints in your reference sidebar (such as **Projects**). SDK generators use the operation ID as the method name in generated clients, and documentation sites use it for endpoint permalinks.

By default, Laravel derives both from your handler module and function name, so `projects::store` appears under **Projects** with the operation ID `createProject`. To pin them so renaming or moving a handler later won't break generated SDKs or documentation links, set `id` and `tag` explicitly:

```rust
#[laravel::endpoint(id = "createProject", tag = "Projects")]
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewProject>,
) -> laravel::Result<Created<ProjectResource>> {
    // ...
}
```

<a name="custom-responses"></a>
#### Custom responses

Laravel infers the successful response status and schema from your handler's return type (`200` for `Json<T>`, `201` for `Created<T>`, and `204` for `NoContent`) and automatically documents framework errors such as `404` for a missing model. To document additional status codes your handler may return, such as a `409 Conflict` when a project name is already taken, add `response(...)` to the attribute:

```rust
#[laravel::endpoint(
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

You may omit the response type to supply a description alone. If you build a response manually or return `Json<Value>`, you may also specify an explicit success response, such as `response(200, ProjectResource, "The requested project.")`, which replaces the response Laravel would otherwise infer from the return type.

<a name="request-examples"></a>
#### Request examples

To include a sample request body in your API reference, pass `example` to `#[laravel::endpoint]`:

```rust
#[laravel::endpoint(example = json!({ "name": "Atlas" }))]
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewProject>,
) -> laravel::Result<Created<ProjectResource>> {
    // ...
}
```

Laravel validates `example` against your handler's request body type when exporting, so `laravel api:export` fails if you rename a field or change its type without updating the example.

<a name="describing-your-data"></a>
### Describing your data

Laravel automatically generates schemas for `#[laravel::input]`, `#[laravel::query]`, and `#[laravel::resource]` structs. For other types that serialize to JSON, such as a shared enum, derive `ApiSchema` so they appear in your OpenAPI specification:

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

<a name="exporting-an-openapi-document"></a>
### Exporting an OpenAPI document

When you're ready to publish your API documentation or feed your specification into a client SDK generator, run the `api:export` command to write a self-contained OpenAPI 3.1 document to disk:

```shell
laravel api:export --output docs/openapi.json
```

The exported file includes all of your `#[laravel::endpoint]` routes along with every request, response, and resource schema they reference.

By default, Laravel uses your application's `APP_NAME` and `APP_URL` as the API's title and server URL. To customize the title, version, or server URL (for example, to point interactive playgrounds at a sandbox environment), set these environment variables in `.env`, omitting the `/api` prefix from `API_SERVER` since your routes already include it:

```ini
API_TITLE="Projects API"
API_VERSION=1.0.0
API_SERVER=https://sandbox.example.com
```
