use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::console::events::{ArtisanStarting, CommandFinished, CommandStarting};
use laravel::event::Event;
use laravel::testing::MakesConsoleRequests;

#[laravel::console::command("events:child", alias = "events:alias")]
async fn child() -> u8 {
    7
}

#[laravel::console::command("events:parent")]
async fn parent(app: &Application) {
    app.command("events:alias").await.assert_exit_code(7);
}

#[laravel::console::command("events:failure")]
async fn failure() -> laravel::Result<()> {
    Err(laravel::Error::msg(500, "command failed"))
}

#[tokio::test]
async fn console_events_follow_nested_execution_and_keep_nonzero_statuses() {
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.app.name = "Console events".into())
        .with_commands(|commands, _| {
            commands.add::<parent>().add::<child>().add::<failure>();
        })
        .with_events({
            let log = Arc::clone(&log);
            move |events, _| {
                let starting = Arc::clone(&log);
                events.listen(move |event: Event<ArtisanStarting>| {
                    let log = Arc::clone(&starting);
                    async move {
                        assert_eq!(laravel::config().app.name, "Console events");
                        assert!(event.commands.find_subcommand("events:parent").is_some());
                        log.lock().unwrap().push("ready".into());
                    }
                });
                let starting = Arc::clone(&log);
                events.listen(move |event: Event<CommandStarting>| {
                    let log = Arc::clone(&starting);
                    async move {
                        assert_eq!(laravel::config().app.name, "Console events");
                        assert_eq!(event.program, "app");
                        if event.command == "events:child" {
                            assert_eq!(event.arguments, [std::ffi::OsString::from("events:alias")]);
                        }
                        log.lock().unwrap().push(format!("start:{}", event.command));
                    }
                });
                events.listen(move |event: Event<CommandFinished>| {
                    let log = Arc::clone(&log);
                    async move {
                        assert_eq!(laravel::config().app.name, "Console events");
                        log.lock()
                            .unwrap()
                            .push(format!("finish:{}:{}", event.command.command, event.exit_code));
                    }
                });
            }
        })
        .create();

    app.command("events:parent").await.assert_successful();
    app.command("events:failure")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("command failed");
    app.command("events:child --help").await.assert_successful();
    app.command("missing:command").await.assert_exit_code(2);

    assert_eq!(
        *log.lock().unwrap(),
        [
            "ready",
            "start:events:parent",
            "ready",
            "start:events:child",
            "finish:events:child:7",
            "finish:events:parent:0",
            "ready",
            "start:events:failure",
            "finish:events:failure:1",
            "ready",
            "ready",
        ]
    );
}
