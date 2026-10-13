use std::cell::Cell;
use std::future::IntoFuture;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use laravel::Application;
use laravel::config::Env;
use laravel::console::{Choice, Console, clap};
use laravel::testing::MakesConsoleRequests;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Environment {
    Production,
    Staging,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Feature {
    Mail,
    Queues,
    Missing,
}

#[derive(clap::Parser)]
#[command(name = "typed-setup")]
struct Setup {
    #[arg(default_value = "normal")]
    case: String,
}

#[laravel::console::command]
impl Setup {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let name = console.ask("Name?").default("Taylor").await?;
        let mut prompt = console
            .choice(
                "Environment?",
                [
                    Choice::new(Environment::Production, "Production").hint("Live traffic"),
                    Choice::new(
                        if self.case == "duplicate-menu" {
                            Environment::Production
                        } else {
                            Environment::Staging
                        },
                        "Staging",
                    )
                    .hint("Test traffic"),
                ],
            )
            .searchable()
            .validate(|value: &Environment| {
                assert!(!laravel::config().app.name.is_empty());
                if *value == Environment::Production {
                    Err("Use staging for this operation.")
                } else {
                    Ok(())
                }
            });
        if self.case != "no-default" {
            prompt = prompt.default(match self.case.as_str() {
                "missing-default" => Environment::Missing,
                "rejected-default" => Environment::Production,
                _ => Environment::Staging,
            });
        }
        let environment = prompt.await?;
        let reject = self.case == "rejected-multiple";
        let features = console
            .multiselect(
                "Features?",
                [
                    Choice::new(Feature::Mail, "Feature").hint("Email"),
                    Choice::new(Feature::Queues, "Feature").hint("Background work"),
                ],
            )
            .searchable()
            .required(true)
            .default(match self.case.as_str() {
                "missing-multiple" => vec![Feature::Missing],
                "duplicate-multiple" => vec![Feature::Mail, Feature::Mail],
                "empty-multiple" => vec![],
                _ => vec![Feature::Queues, Feature::Mail],
            })
            .validate(move |values: &Vec<Feature>| {
                assert_eq!(values.first(), Some(&Feature::Mail));
                if reject { Err("Features rejected.") } else { Ok(()) }
            })
            .await?;
        let id = console
            .choice("Record?", [Choice::new(10u64, "Taylor"), Choice::new(20u64, "Jess")])
            .default(20u64)
            .await?;
        console.line(format!("{name}: {environment:?}, {features:?}, {id}"))?;
        console.success("Configured.")?;
        Ok(())
    }
}

#[derive(Clone)]
struct Record {
    id: u64,
    revision: Cell<u64>,
}

impl PartialEq for Record {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Record {}

#[derive(clap::Parser)]
#[command(name = "typed-values")]
struct Values;

#[laravel::console::command]
impl Values {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let owned: String = console
            .choice("Owned?", [Choice::new("one".to_owned(), "One")])
            .default("one")
            .await?;
        let borrowed: &'static str = console
            .choice("Borrowed?", [Choice::new("one", "One")])
            .default("one")
            .await?;
        let simple: String = console.choice("Simple?", ["one"]).default("one").await?;
        let owned_many: Vec<String> = console.multiselect("Owned many?", ["one"]).default(["one"]).await?;
        let borrowed_many: Vec<&'static str> = console
            .multiselect("Borrowed many?", [Choice::new("one", "One")])
            .default(["one"])
            .await?;
        assert_eq!(owned, borrowed);
        assert_eq!(simple, borrowed);
        assert_eq!(owned_many, borrowed_many);
        let record = Record {
            id: 10,
            revision: Cell::new(1),
        };
        let chosen = console
            .choice("Object?", [Choice::new(record.clone(), "Taylor")])
            .default(Record {
                id: record.id,
                revision: Cell::new(999),
            })
            .validate(|record: &Record| {
                assert_eq!(record.revision.get(), 1);
                if record.id == 10 { Ok(()) } else { Err("Wrong record") }
            })
            .await?;
        console.line(format!("{}:{}", chosen.id, chosen.revision.get()))?;
        Ok(())
    }
}

fn app() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_commands(|commands, _| {
            commands.add::<Setup>().add::<Values>();
        })
        .create()
}

#[tokio::test]
async fn heterogeneous_scripted_answers_keep_values_typed_and_selections_in_menu_order() {
    let result = app()
        .command("typed-setup")
        .expects_question("Name?", "Jess")
        .expects_choice("Environment?", Environment::Staging)
        .expects_multiselect("Features?", [Feature::Queues, Feature::Mail])
        .expects_choice("Record?", 20u64)
        .await;
    let _ = result
        .assert_successful()
        .assert_output_contains("Jess: Staging, [Mail, Queues], 20")
        .assert_error_output_contains("Configured.");
    assert_eq!(result.questions(), ["Name?", "Environment?", "Features?", "Record?"]);
    assert!(!result.error_output().contains('\x1b'));
}

#[tokio::test]
async fn typed_defaults_and_scripted_answers_have_the_same_behavior() {
    let application = app();
    let defaults = application.command("typed-setup -n").await;
    let scripted = application
        .command("typed-setup")
        .expects_question("Name?", "Taylor")
        .expects_choice("Environment?", Environment::Staging)
        .expects_multiselect("Features?", [Feature::Mail, Feature::Queues])
        .expects_choice("Record?", 20u64)
        .await;
    let _ = defaults.assert_successful();
    let _ = scripted.assert_successful();
    assert_eq!(defaults.output(), scripted.output());
    assert_eq!(defaults.error_output(), scripted.error_output());
}

#[tokio::test]
async fn typed_defaults_are_validated_and_missing_defaults_fail_without_waiting() {
    for (case, message) in [
        ("duplicate-menu", "unique option values"),
        ("missing-default", "is not an option"),
        ("rejected-default", "Use staging"),
        ("no-default", "Supply a default"),
        ("missing-multiple", "is not an option"),
        ("duplicate-multiple", "selected more than once"),
        ("empty-multiple", "Input required"),
        ("rejected-multiple", "Features rejected"),
    ] {
        let _ = app()
            .command(&format!("typed-setup {case} -n"))
            .await
            .assert_exit_code(1)
            .assert_error_output_contains(message);
    }
}

async fn failure(command: laravel::testing::TestCommand) -> String {
    let panic = AssertUnwindSafe(command.into_future())
        .catch_unwind()
        .await
        .unwrap_err();
    if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else {
        panic.downcast_ref::<&str>().unwrap().to_string()
    }
}

#[tokio::test]
async fn incorrect_typed_answers_fail_automatically_with_useful_diagnostics() {
    let wrong_enum = failure(
        app()
            .command("typed-setup")
            .expects_question("Name?", "Taylor")
            .expects_choice("Environment?", Feature::Mail),
    )
    .await;
    assert!(wrong_enum.contains("Environment?"));
    assert!(wrong_enum.contains(
        "expected value type integration::console_choices::Environment, received integration::console_choices::Feature"
    ));
    for (answer, message) in [
        (Environment::Missing, "is not an option"),
        (Environment::Production, "Use staging"),
    ] {
        assert!(
            failure(
                app()
                    .command("typed-setup")
                    .expects_question("Name?", "Taylor")
                    .expects_choice("Environment?", answer)
            )
            .await
            .contains(message)
        );
    }
    for (answers, message) in [
        (vec![Feature::Missing], "is not an option"),
        (vec![Feature::Mail, Feature::Mail], "selected more than once"),
        (vec![], "Input required"),
    ] {
        assert!(
            failure(
                app()
                    .command("typed-setup")
                    .expects_question("Name?", "Taylor")
                    .expects_choice("Environment?", Environment::Staging)
                    .expects_multiselect("Features?", answers)
            )
            .await
            .contains(message)
        );
    }
    let empty_wrong_type = failure(
        app()
            .command("typed-setup")
            .expects_question("Name?", "Taylor")
            .expects_choice("Environment?", Environment::Staging)
            .expects_multiselect("Features?", Vec::<Environment>::new()),
    )
    .await;
    assert!(empty_wrong_type.contains("expected value type alloc::vec::Vec<integration::console_choices::Feature>, received alloc::vec::Vec<integration::console_choices::Environment>"));
    let wrong_number = failure(
        app()
            .command("typed-setup")
            .expects_question("Name?", "Taylor")
            .expects_choice("Environment?", Environment::Staging)
            .expects_multiselect("Features?", [Feature::Mail])
            .expects_choice("Record?", 20u32),
    )
    .await;
    assert!(wrong_number.contains("expected value type u64, received u32"));
}

#[tokio::test]
async fn unmet_expectations_explain_why_the_command_missed_them() {
    let invalid_default = failure(
        app()
            .command("typed-setup missing-default")
            .expects_question("Name?", "Taylor")
            .expects_choice("Environment?", Environment::Staging),
    )
    .await;
    assert!(
        invalid_default.contains("Invalid choice for \"Environment?\": value of type"),
        "{invalid_default}"
    );
    let invalid_argument = failure(
        app()
            .command("typed-setup --unknown")
            .expects_question("Name?", "Taylor"),
    )
    .await;
    assert!(invalid_argument.contains("did not ask"), "{invalid_argument}");
    assert!(
        invalid_argument.contains("exit code: 2") && invalid_argument.contains("unexpected argument '--unknown'"),
        "{invalid_argument}"
    );
}

#[tokio::test]
async fn string_expectations_work_with_owned_and_borrowed_string_menus_and_values_need_no_debug_or_sync() {
    let result = app()
        .command("typed-values")
        .expects_choice("Owned?", "one")
        .expects_choice("Borrowed?", "one".to_owned())
        .expects_choice("Simple?", "one")
        .expects_multiselect("Owned many?", ["one"])
        .expects_multiselect("Borrowed many?", ["one".to_owned()])
        .expects_choice(
            "Object?",
            Record {
                id: 10,
                revision: Cell::new(999),
            },
        )
        .await;
    let _ = result.assert_successful().assert_output_contains("10:1");
    let _ = app().command("typed-values -n").await.assert_successful();
}

#[tokio::test]
async fn concurrent_invocations_and_unused_typed_expectations_remain_isolated() {
    let application = app();
    let (first, second) = tokio::join!(
        application
            .command("typed-setup")
            .expects_question("Name?", "First")
            .expects_choice("Environment?", Environment::Staging)
            .expects_multiselect("Features?", [Feature::Mail])
            .expects_choice("Record?", 10u64),
        application
            .command("typed-setup")
            .expects_question("Name?", "Second")
            .expects_choice("Environment?", Environment::Staging)
            .expects_multiselect("Features?", [Feature::Mail, Feature::Queues])
            .expects_choice("Record?", 20u64),
    );
    let _ = first
        .assert_successful()
        .assert_output_contains("First: Staging, [Mail], 10");
    let _ = second
        .assert_successful()
        .assert_output_contains("Second: Staging, [Mail, Queues], 20");
    assert!(
        failure(
            application
                .command("list")
                .expects_choice("Environment?", Environment::Staging)
        )
        .await
        .contains("did not ask")
    );
}

#[derive(clap::Parser)]
#[command(name = "caught-selection")]
struct CaughtSelection {
    #[arg(long)]
    multiple: bool,
}

#[laravel::console::command]
impl CaughtSelection {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        if self.multiple {
            let _ = console
                .multiselect("Features?", [Choice::new(Feature::Mail, "Mail")])
                .default(Vec::<Feature>::new())
                .await;
        } else {
            let _ = console
                .choice(
                    "Environment?",
                    [
                        Choice::new(Environment::Production, "Production"),
                        Choice::new(Environment::Staging, "Staging"),
                    ],
                )
                .validate(|value: &Environment| {
                    if *value == Environment::Production {
                        Err("Use staging")
                    } else {
                        Ok(())
                    }
                })
                .await;
        }
        console.line("Continued.")?;
        Ok(())
    }
}

#[tokio::test]
async fn caught_typed_errors_fail_expectations_and_optional_empty_answers_keep_their_type() {
    let application = Application::configure()
        .with_env(Env::default())
        .with_commands(|commands, _| {
            commands.add::<CaughtSelection>();
        })
        .create();
    let _ = application
        .command("caught-selection --multiple")
        .expects_multiselect("Features?", Vec::<Feature>::new())
        .await
        .assert_successful();
    for (command, message) in [
        (
            application
                .command("caught-selection")
                .expects_choice("Environment?", Feature::Mail),
            "expected value type",
        ),
        (
            application
                .command("caught-selection")
                .expects_choice("Environment?", Environment::Missing),
            "is not an option",
        ),
        (
            application
                .command("caught-selection")
                .expects_choice("Environment?", Environment::Production),
            "Use staging",
        ),
        (
            application
                .command("caught-selection --multiple")
                .expects_multiselect("Features?", Vec::<Environment>::new()),
            "expected value type",
        ),
        (
            application
                .command("caught-selection --multiple")
                .expects_multiselect("Features?", [Feature::Mail, Feature::Mail]),
            "selected more than once",
        ),
    ] {
        assert!(failure(command).await.contains(message));
    }
    assert!(
        failure(
            application
                .command("caught-selection --multiple -n")
                .expects_multiselect("Features?", Vec::<Feature>::new())
        )
        .await
        .contains("did not ask")
    );
}
