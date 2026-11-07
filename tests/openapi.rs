use laravel::Application;
use laravel::config::Env;
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel::validation::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::support::TempDir;

#[derive(Deserialize, Validate, JsonSchema)]
#[validate(anyone)]
pub struct NewUser {
    /// The user's display name.
    #[validate(required, max_length = 100)]
    name: String,
    #[validate(required, email)]
    email: String,
    #[validate(between(13, 120))]
    age: Option<u8>,
    #[validate]
    address: Option<Address>,
}

#[derive(Deserialize, Validate, JsonSchema)]
pub struct Address {
    #[validate(required, min_length = 2)]
    city: String,
}

#[derive(Deserialize, Validate, JsonSchema)]
#[validate(anyone)]
pub struct Search {
    #[validate(min_length = 2)]
    q: Option<String>,
    #[validate(one_of("name", "email"))]
    sort: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct User {
    id: u64,
    name: String,
}

pub mod handlers {
    pub mod users {
        use laravel::http::{Created, NoContent};
        use laravel::openapi;
        use laravel::prelude::*;
        use laravel::validation::Valid;

        use super::super::{NewUser, Search, User};

        /// List the users.
        ///
        /// Searches by name when given a query.
        #[openapi::operation]
        pub async fn index(Valid(search): Valid<Search>) -> Json<Vec<User>> {
            let _ = (search.q, search.sort);
            Json(Vec::new())
        }

        /// Create a user.
        #[openapi::operation]
        pub async fn store(Valid(user): Valid<NewUser>) -> laravel::Result<Created<User>> {
            let _ = (user.email, user.age, user.address.map(|address| address.city));
            Ok(Created(User { id: 1, name: user.name }))
        }

        /// Show a user.
        #[openapi::operation]
        pub async fn show(Params(id): Params<u64>) -> laravel::Result<Json<User>> {
            Ok(Json(User {
                id,
                name: "Taylor".to_owned(),
            }))
        }

        /// Delete a user.
        #[openapi::operation]
        pub async fn destroy(Params(_id): Params<u64>) -> NoContent {
            NoContent
        }
    }

    pub mod archive {
        use laravel::openapi;
        use laravel::prelude::*;

        /// Show an archive.
        #[openapi::operation]
        pub async fn show(Params((year, month)): Params<(u16, Option<u8>)>) -> String {
            format!("{year} {month:?}")
        }
    }
}

use handlers::{archive, users};

async fn ping() -> &'static str {
    "pong"
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("APP_NAME", "Acme"), ("APP_URL", "https://acme.test")]))
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/users", users::index);
                route.post("/users", users::store);
                route.get("/users/{user}", users::show);
                route.delete("/users/{user}", users::destroy);
                route.get("/archive/{year}/{month?}", archive::show);
                route.get("/ping", ping);
                route.domain("admin.acme.test").group(|route| {
                    route.get("/stats", ping);
                });
                route.openapi("/openapi.json");
            });
            routing.web(|route| {
                route.get("/", ping);
            });
        })
}

async fn document(app: &Application) -> Value {
    let response = app.get("/api/openapi.json").await;
    response.assert_ok();

    response.json()
}

#[tokio::test]
async fn the_document_describes_the_api_routes() {
    let document = document(&configure().create()).await;

    assert_eq!(document["openapi"], "3.1.0");
    assert_eq!(document["info"], json!({ "title": "Acme", "version": "1.0.0" }));
    assert_eq!(document["servers"], json!([{ "url": "https://acme.test" }]));
    let paths: Vec<&str> = document["paths"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        paths,
        [
            "/api/users",
            "/api/users/{user}",
            "/api/archive/{year}",
            "/api/archive/{year}/{month}",
            "/api/ping",
        ]
    );
}

#[tokio::test]
async fn handlers_are_described_by_their_doc_comments_and_signatures() {
    let document = document(&configure().create()).await;

    assert_eq!(
        document["paths"]["/api/users/{user}"]["get"],
        json!({
            "tags": ["users"],
            "summary": "Show a user.",
            "operationId": "users.show",
            "parameters": [{
                "name": "user",
                "in": "path",
                "required": true,
                "schema": { "type": "integer", "format": "uint64", "minimum": 0 },
            }],
            "responses": {
                "200": {
                    "description": "OK",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/User" } } },
                },
                "500": { "$ref": "#/components/responses/ServerError" },
            },
        })
    );
    assert_eq!(
        document["paths"]["/api/users"]["get"]["description"],
        "Searches by name when given a query."
    );
    assert_eq!(
        document["paths"]["/api/users/{user}"]["delete"]["responses"],
        json!({ "204": { "description": "No Content" } })
    );
}

#[tokio::test]
async fn validated_bodies_carry_their_rules_as_constraints() {
    let document = document(&configure().create()).await;

    let store = &document["paths"]["/api/users"]["post"];
    assert_eq!(
        store["requestBody"],
        json!({
            "required": true,
            "content": { "application/json": { "schema": { "$ref": "#/components/schemas/NewUser" } } },
        })
    );
    assert_eq!(
        store["responses"]["201"]["content"]["application/json"]["schema"],
        json!({ "$ref": "#/components/schemas/User" })
    );
    assert_eq!(
        store["responses"]["422"],
        json!({ "$ref": "#/components/responses/ValidationError" })
    );

    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["NewUser"]["properties"]["name"],
        json!({ "description": "The user's display name.", "type": "string", "maxLength": 100 })
    );
    assert_eq!(schemas["NewUser"]["properties"]["email"]["format"], "email");
    assert_eq!(schemas["NewUser"]["properties"]["age"]["minimum"], 13);
    assert_eq!(schemas["NewUser"]["properties"]["age"]["maximum"], 120);
    assert_eq!(schemas["NewUser"]["required"], json!(["name", "email"]));
    assert_eq!(schemas["Address"]["properties"]["city"]["minLength"], 2);
}

#[tokio::test]
async fn validated_queries_become_parameters() {
    let document = document(&configure().create()).await;

    assert_eq!(
        document["paths"]["/api/users"]["get"]["parameters"],
        json!([
            {
                "name": "q",
                "in": "query",
                "required": false,
                "schema": { "type": ["string", "null"], "minLength": 2 },
            },
            {
                "name": "sort",
                "in": "query",
                "required": false,
                "schema": { "type": ["string", "null"], "enum": ["name", "email", null] },
            },
        ])
    );
}

#[tokio::test]
async fn undescribed_handlers_are_inferred_from_their_routes() {
    let document = document(&configure().create()).await;

    assert_eq!(
        document["paths"]["/api/ping"]["get"],
        json!({
            "tags": ["openapi"],
            "operationId": "openapi.ping",
            "responses": { "200": { "description": "OK" } },
        })
    );
}

#[tokio::test]
async fn optional_parameters_have_a_path_each() {
    let document = document(&configure().create()).await;

    let year = json!({
        "name": "year",
        "in": "path",
        "required": true,
        "schema": { "type": "integer", "format": "uint16", "minimum": 0, "maximum": 65535 },
    });
    let month = json!({
        "name": "month",
        "in": "path",
        "required": true,
        "schema": { "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255 },
    });
    let archive = &document["paths"]["/api/archive/{year}"]["get"];
    assert_eq!(archive["parameters"], json!([year]));
    assert_eq!(archive["operationId"], "archive.show");
    let archive = &document["paths"]["/api/archive/{year}/{month}"]["get"];
    assert_eq!(archive["parameters"], json!([year, month]));
    assert_eq!(archive["operationId"], "archive.show.get");
}

#[tokio::test]
async fn validation_errors_match_their_documented_shape() {
    let app = configure().create();
    let document = document(&app).await;

    let response = app.post("/api/users").json(json!({ "email": "not an email" })).await;

    response.assert_unprocessable();
    let body = response.json();
    let documented = &document["components"]["responses"]["ValidationError"]["content"]["application/json"]["schema"];
    assert_eq!(documented["required"], json!(["message", "errors"]));
    assert!(body["message"].is_string(), "{body}");
    assert!(body["errors"]["name"][0].is_string(), "{body}");
}

#[tokio::test]
async fn the_command_writes_the_document() {
    let app = configure().create();
    let directory = TempDir::new("openapi");
    let path = directory.join("openapi.json");

    app.command_args(["openapi:generate", "--path", path.to_str().unwrap()])
        .await
        .assert_successful()
        .assert_error_output_contains("OpenAPI document written to `");

    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written, document(&app).await);
}
