use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::console::events::{ArtisanStarting, CommandFinished, CommandStarting};
use laravel::event::{self, Event};
use laravel::testing::MakesConsoleRequests;

struct CommandWork;

#[laravel::console::command("events:child", alias = "events:alias")]
async fn child() -> u8 {
    event::dispatch(CommandWork).await.unwrap();
    event::dispatch_background(CommandWork).unwrap();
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
    let ids = Arc::new(Mutex::new(Vec::new()));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.app.name = "Console events".into())
        .with_commands(|commands, _| {
            commands.add::<parent>().add::<child>().add::<failure>();
        })
        .with_events({
            let log = Arc::clone(&log);
            let ids = Arc::clone(&ids);
            move |events, _| {
                let starting = Arc::clone(&log);
                let starting_ids = Arc::clone(&ids);
                events.listen(move |event: Event<ArtisanStarting>| {
                    let log = Arc::clone(&starting);
                    let ids = Arc::clone(&starting_ids);
                    async move {
                        ids.lock()
                            .unwrap()
                            .push(event.metadata().invocation_id.clone().unwrap());
                        assert_eq!(laravel::config().app.name, "Console events");
                        assert!(event.commands.find_subcommand("events:parent").is_some());
                        log.lock().unwrap().push("ready".into());
                    }
                });
                let starting = Arc::clone(&log);
                let starting_ids = Arc::clone(&ids);
                events.listen(move |event: Event<CommandStarting>| {
                    let log = Arc::clone(&starting);
                    let ids = Arc::clone(&starting_ids);
                    async move {
                        ids.lock()
                            .unwrap()
                            .push(event.metadata().invocation_id.clone().unwrap());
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
                    let ids = Arc::clone(&ids);
                    async move {
                        ids.lock()
                            .unwrap()
                            .push(event.metadata().invocation_id.clone().unwrap());
                        assert_eq!(laravel::config().app.name, "Console events");
                        log.lock()
                            .unwrap()
                            .push(format!("finish:{}:{}", event.command.command, event.exit_code));
                    }
                });
            }
        })
        .create();

    let work = app.scope(async { event::fake().only::<CommandWork>() }).await;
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

    let ids = ids.lock().unwrap();
    assert_eq!(ids.len(), 11);
    assert_eq!(ids[0], ids[1]);
    assert_eq!(ids[0], ids[5]);
    assert_eq!(ids[2], ids[3]);
    assert_eq!(ids[2], ids[4]);
    assert_eq!(ids[6], ids[7]);
    assert_eq!(ids[6], ids[8]);
    let unique: std::collections::HashSet<_> = [0, 2, 6, 9, 10].map(|index| &ids[index]).into();
    assert_eq!(unique.len(), 5);
    assert!(unique.iter().all(|id| !id.as_str().is_empty()));
    let recorded = work.dispatched::<CommandWork>();
    assert_eq!(recorded.len(), 2);
    for event in recorded {
        assert_eq!(event.metadata().invocation_id.as_ref(), Some(&ids[2]));
    }
}

#[tokio::test]
async fn default_serve_events_keep_original_arguments() {
    let app = Application::configure().replace_env(Env::default()).create();
    let events = app.scope(async { event::fake() }).await;

    app.command_args(std::iter::empty::<&str>())
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("The serve command requires the application's binary.");
    app.command_args(["serve"])
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("The serve command requires the application's binary.");
    app.command_args(["-n", "--port=9000"])
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("The serve command requires the application's binary.");

    let starting = events.dispatched::<CommandStarting>();
    let finished = events.dispatched::<CommandFinished>();
    assert_eq!(starting.len(), 3);
    assert_eq!(finished.len(), 3);
    let expected: &[&[&str]] = &[&[], &["serve"], &["-n", "--port=9000"]];
    for (index, arguments) in expected.iter().enumerate() {
        let arguments: Vec<_> = arguments.iter().copied().map(std::ffi::OsString::from).collect();
        assert_eq!(starting[index].command, "serve");
        assert_eq!(starting[index].program, "app");
        assert_eq!(starting[index].arguments, arguments);
        assert_eq!(finished[index].command.command, "serve");
        assert_eq!(finished[index].command.arguments, arguments);
        assert_eq!(finished[index].exit_code, 1);
    }
}
