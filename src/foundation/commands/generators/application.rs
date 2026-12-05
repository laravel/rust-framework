use crate::Result;
use crate::console::{Commands, Console, clap};

use super::{Name, parse_name, write};

pub(super) fn register(commands: &mut Commands) {
    commands
        .add::<MakeCommand>()
        .add::<MakeEvent>()
        .add::<MakeJob>()
        .add::<MakeListener>()
        .add::<MakeMail>()
        .add::<MakeNotification>()
        .add::<MakeProvider>()
        .add::<MakeRule>()
        .add::<MakeTest>()
        .add::<MakeWorkflow>();
    #[cfg(feature = "database")]
    commands.add::<MakePolicy>();
}

// Most application generators take one name and write a single Rust module.
macro_rules! module_generator {
    ($(#[doc = $about:literal])* $command:ident, $cli:literal, $kind:literal, $parent:literal, $template:literal $(, $hint:literal)?) => {
        $(#[doc = $about])*
        #[derive(clap::Parser)]
        #[command(name = $cli)]
        struct $command {
            /// The name of the item to create.
            #[arg(value_parser = parse_name)]
            name: Name,
        }

        #[crate::console::command]
        impl $command {
            async fn handle(self, console: &mut Console) -> Result<()> {
                let contents = render($template, &self.name);
                write_module(console, $parent, &self.name, $kind, &contents)?;
                $(console.info(render($hint, &self.name));)?
                Ok(())
            }
        }
    };
}

module_generator!(
    /// Create a console command.
    MakeCommand,
    "make:command",
    "Command",
    "console",
    r#"use laravel::console::{Console, command};

/// Run the {{command}} command.
#[command("{{command}}")]
pub async fn {{module}}(console: &mut Console) {
    console.line("Hello, world!");
}
"#
);

module_generator!(
    /// Create an event.
    MakeEvent,
    "make:event",
    "Event",
    "events",
    r#"#[derive(laravel::event::Event)]
pub struct {{type}};
"#,
    "Add `pub use {{module}}::{{type}};` to your events module to use this event with `make:listener`."
);

module_generator!(
    /// Create a queued job.
    MakeJob,
    "make:job",
    "Job",
    "jobs",
    r#"use laravel::queue::job;

#[derive(laravel::queue::Queueable)]
pub struct {{type}};

#[job]
impl {{type}} {
    async fn handle(self) -> laravel::Result<()> {
        std::result::Result::Ok(())
    }
}
"#
);

module_generator!(
    /// Create a mailable.
    MakeMail,
    "make:mail",
    "Mailable",
    "mail",
    r#"pub struct {{type}};

impl laravel::mail::Mailable for {{type}} {
    fn build(&self) -> laravel::Result<laravel::mail::Message> {
        let message = laravel::mail::Message::new()
            .subject("{{type}}")
            .text("Hello, world!");
        std::result::Result::Ok(message)
    }
}
"#
);

module_generator!(
    /// Create a mail notification.
    MakeNotification,
    "make:notification",
    "Notification",
    "notifications",
    r#"use laravel::notification;

pub struct {{type}};

#[notification]
impl<__Recipient: laravel::notification::ReceivesMail> {{type}} {
    fn mail(&self, _recipient: &__Recipient) -> laravel::mail::Message {
        laravel::mail::Message::new()
            .subject("{{type}}")
            .text("Hello, world!")
    }
}
"#
);

module_generator!(
    /// Create a service provider.
    MakeProvider,
    "make:provider",
    "Provider",
    "providers",
    r#"pub struct {{type}};

impl laravel::foundation::ServiceProvider for {{type}} {}
"#,
    "Add `providers.add(crate::providers::{{module}}::{{type}});` in your application's `with_providers` callback."
);

module_generator!(
    /// Create a validation rule.
    MakeRule,
    "make:rule",
    "Rule",
    "rules",
    r#"pub struct {{type}};

impl laravel::validation::ValidationRule for {{type}} {
    async fn validate(
        &self,
        field: &laravel::validation::Field<'_>,
    ) -> std::result::Result<(), laravel::validation::RuleError> {
        std::result::Result::Err(field.reject("The :attribute validation rule is not configured."))
    }
}
"#,
    "Implement the check, then use `{{type}}` in an input's `#[validate(...)]` attribute."
);

module_generator!(
    /// Create a durable workflow.
    MakeWorkflow,
    "make:workflow",
    "Workflow",
    "workflows",
    r#"use laravel::workflow::workflow;

#[derive(laravel::queue::Queueable)]
pub struct {{type}};

#[workflow]
impl {{type}} {
    async fn handle(self, _run: &laravel::workflow::Run) -> laravel::Result<()> {
        std::result::Result::Ok(())
    }
}
"#
);

/// Create an event listener.
#[derive(clap::Parser)]
#[command(name = "make:listener")]
struct MakeListener {
    /// The listener function's name.
    #[arg(value_parser = parse_name)]
    name: Name,
    /// The event type exported by the application's events module.
    #[arg(long, value_parser = parse_name)]
    event: Name,
}

#[crate::console::command]
impl MakeListener {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let name = &self.name;
        let module = name.module();
        let event = self.event.type_name();
        let contents = format!(
            "use laravel::event::listener;

#[listener]
pub async fn {module}(_event: laravel::event::Event<crate::events::{event}>) -> laravel::Result<()> {{
    Ok(())
}}
"
        );
        write_module(console, "listeners", name, "Listener", &contents)
    }
}

/// Create an authorization policy for a model.
#[cfg(feature = "database")]
#[derive(clap::Parser)]
#[command(name = "make:policy")]
struct MakePolicy {
    /// The policy type's name.
    #[arg(value_parser = parse_name)]
    name: Name,
    /// The model type exported by the application's models module.
    #[arg(long, value_parser = parse_name)]
    model: Name,
    /// The user type exported by the application's models module.
    #[arg(long, value_parser = parse_name, default_value = "User")]
    user: Name,
}

#[cfg(feature = "database")]
#[crate::console::command]
impl MakePolicy {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let policy = self.name.type_name();
        let model = self.model.type_name();
        let user = self.user.type_name();
        let contents = format!(
            "use laravel::auth::policy;

pub struct {policy};

#[policy]
impl {policy} {{
    pub fn view(_user: &crate::models::{user}, _model: &crate::models::{model}) -> bool {{
        false
    }}
}}
"
        );
        write_module(console, "policies", &self.name, "Policy", &contents)
    }
}

/// Create an integration test file.
#[derive(clap::Parser)]
#[command(name = "make:test")]
struct MakeTest {
    /// The test's name.
    #[arg(value_parser = parse_name)]
    name: Name,
}

#[crate::console::command]
impl MakeTest {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let contents = render(
            r#"#[laravel::test]
#[ignore = "add an assertion for the behavior under test"]
fn {{module}}() {}
"#,
            &self.name,
        );
        write(console, "tests", self.name.module(), "Test", &contents)
    }
}

fn render(template: &str, name: &Name) -> String {
    template
        .replace("{{module}}", name.module())
        .replace("{{type}}", &name.type_name())
        .replace("{{command}}", &name.module().replace('_', "-"))
}

fn write_module(console: &mut Console, parent: &str, name: &Name, kind: &str, contents: &str) -> Result<()> {
    let directory = format!("src/{parent}");
    let module = name.module();
    write(console, &directory, module, kind, contents)?;
    console.info(format!(
        "Declare `pub mod {module};` in your `{parent}` module (`{directory}/mod.rs` or `{directory}.rs`)."
    ));
    console.info(format!(
        "For a new `{parent}` module, also declare `mod {parent};` in `src/lib.rs`."
    ));
    Ok(())
}
