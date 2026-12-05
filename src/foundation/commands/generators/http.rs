use super::{Name, parse_name, write};
use crate::Result;
use crate::console::{Commands, Console, clap};

const HANDLERS: &str = "src/http/handlers";
const MIDDLEWARE: &str = "src/http/middleware";

const HANDLER: &str = r#"pub async fn index() -> &'static str {
    "Hello, world!"
}
"#;

const RESOURCE_HANDLERS: &str = "use laravel::http::StatusCode;

pub async fn index() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub async fn create() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub async fn store() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub async fn show() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub async fn edit() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub async fn update() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}

pub async fn destroy() -> StatusCode {
    StatusCode::NOT_IMPLEMENTED
}
";

pub(super) fn register(commands: &mut Commands) {
    commands
        .add::<MakeHandler>()
        .add::<MakeMiddleware>()
        .add::<MakeRequest>()
        .add::<MakeResource>();
}

/// Create an HTTP handler module.
#[derive(clap::Parser)]
#[command(name = "make:handler", visible_alias = "make:controller")]
struct MakeHandler {
    /// The handler module name, such as `BlogPosts` or `blog_posts`.
    #[arg(value_parser = parse_name)]
    name: Name,
    /// Include the seven resource actions.
    #[arg(long)]
    resource: bool,
}

#[crate::console::command]
impl MakeHandler {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let name = self.name.module();
        let contents = if self.resource { RESOURCE_HANDLERS } else { HANDLER };
        write(console, HANDLERS, name, "Handler", contents)?;
        console.info(format!(
            "Declare `pub mod {name};` in your handlers module (usually `{HANDLERS}/mod.rs`)."
        ));
        if self.resource {
            console.info(format!(
                "Import `laravel::routing::resource` and the handler module in your route file. Add `resource!({name});` in the function that takes `route: &mut Router`."
            ));
        }
        Ok(())
    }
}

/// Create an HTTP middleware.
#[derive(clap::Parser)]
#[command(name = "make:middleware")]
struct MakeMiddleware {
    /// The middleware name, such as `LogRequest`.
    #[arg(value_parser = parse_name)]
    name: Name,
}

#[crate::console::command]
impl MakeMiddleware {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let name = self.name.module();
        let contents = format!(
            "use laravel::http::{{Next, Request, Response, middleware}};

#[middleware]
pub async fn {name}(request: Request, next: Next) -> Response {{
    next.run(request).await
}}
"
        );
        write(console, MIDDLEWARE, name, "Middleware", &contents)?;
        console.info(format!(
            "Declare `pub mod {name};` in your middleware module (usually `{MIDDLEWARE}/mod.rs`)."
        ));
        console.info(format!(
            "Attach it to a route with `.middleware({name}::{name})` after importing the module."
        ));
        Ok(())
    }
}

/// Create a validated HTTP request input.
#[derive(clap::Parser)]
#[command(name = "make:request")]
struct MakeRequest {
    /// The input type name, such as `StorePost`.
    #[arg(value_parser = parse_name)]
    name: Name,
}

#[crate::console::command]
impl MakeRequest {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let name = self.name.module();
        let input = self.name.type_name();
        let contents = format!(
            "#[laravel::input]
#[validate(authenticated)]
pub struct {input} {{
    #[validate(required, max_length(255))]
    pub title: std::string::String,
}}
"
        );
        write(console, "src/http/requests", name, "Request", &contents)?;
        declare_http_module(console, "requests", name);
        console.info(format!("Use `laravel::validation::Valid<{input}>` in your handler."));
        Ok(())
    }
}

/// Create a serializable HTTP response type.
#[derive(clap::Parser)]
#[command(name = "make:resource")]
struct MakeResource {
    /// The response type name, such as `PostResource`.
    #[arg(value_parser = parse_name)]
    name: Name,
}

#[crate::console::command]
impl MakeResource {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let name = self.name.module();
        let resource = self.name.type_name();
        let contents = format!(
            "#[derive(serde::Serialize)]
pub struct {resource} {{
    pub id: i64,
}}
"
        );
        write(console, "src/http/resources", name, "Resource", &contents)?;
        declare_http_module(console, "resources", name);
        console.info(format!("Return `laravel::http::Json<{resource}>` from your handler."));
        Ok(())
    }
}

fn declare_http_module(console: &mut Console, parent: &str, name: &str) {
    console.info(format!(
        "Declare `pub mod {name};` in your `{parent}` module (`src/http/{parent}/mod.rs` or `src/http/{parent}.rs`)."
    ));
    console.info(format!(
        "For a new `{parent}` module, also declare `pub mod {parent};` in your HTTP module."
    ));
}
