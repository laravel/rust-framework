//! `#[laravel::once]` on async functions.

use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::Env;

#[derive(Default)]
struct Lookups(AtomicUsize);

#[laravel::once]
async fn current_team() -> laravel::Result<String> {
    let lookups = laravel::resolve::<Lookups>().await?;
    let count = lookups.0.fetch_add(1, Ordering::SeqCst) + 1;
    tokio::task::yield_now().await;

    Ok(format!("team {count}"))
}

#[laravel::once]
async fn find_user(id: u64, (first, last): (String, String)) -> laravel::Result<String> {
    laravel::resolve::<Lookups>().await?.0.fetch_add(1, Ordering::SeqCst);

    Ok(format!("{id}: {first} {last}"))
}

#[laravel::once]
async fn failing(attempt: u8) -> Result<u8, String> {
    laravel::resolve::<Lookups>()
        .await
        .unwrap()
        .0
        .fetch_add(1, Ordering::SeqCst);

    if attempt == 0 {
        Err("no".to_owned())
    } else {
        Ok(attempt)
    }
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_services(|services| {
            services.instance(Lookups::default());
        })
        .create()
}

async fn lookups(app: &Application) -> usize {
    app.resolve::<Lookups>().await.0.load(Ordering::SeqCst)
}

#[tokio::test]
async fn results_are_remembered_for_the_rest_of_the_context() {
    let app = app();

    app.scope(async {
        assert_eq!(current_team().await.unwrap(), "team 1");
        assert_eq!(current_team().await.unwrap(), "team 1");
    })
    .await;
    app.scope(async {
        assert_eq!(current_team().await.unwrap(), "team 2");
    })
    .await;

    assert_eq!(lookups(&app).await, 2);
}

#[tokio::test]
async fn concurrent_calls_share_one_computation() {
    let app = app();

    app.scope(async {
        let (first, second) = tokio::join!(current_team(), current_team());
        assert_eq!(first.unwrap(), "team 1");
        assert_eq!(second.unwrap(), "team 1");
    })
    .await;

    assert_eq!(lookups(&app).await, 1);
}

#[tokio::test]
async fn arguments_are_the_key() {
    let app = app();

    app.scope(async {
        let taylor = || ("Taylor".to_owned(), "Otwell".to_owned());
        assert_eq!(find_user(1, taylor()).await.unwrap(), "1: Taylor Otwell");
        assert_eq!(find_user(1, taylor()).await.unwrap(), "1: Taylor Otwell");
        assert_eq!(find_user(2, taylor()).await.unwrap(), "2: Taylor Otwell");
        assert_eq!(
            find_user(1, ("Jess".to_owned(), "Archer".to_owned())).await.unwrap(),
            "1: Jess Archer"
        );
    })
    .await;

    assert_eq!(lookups(&app).await, 3);
}

#[tokio::test]
async fn errors_are_remembered_too() {
    let app = app();

    app.scope(async {
        assert_eq!(failing(0).await, Err("no".to_owned()));
        assert_eq!(failing(0).await, Err("no".to_owned()));
        assert_eq!(failing(3).await, Ok(3));
    })
    .await;

    assert_eq!(lookups(&app).await, 2);
}
