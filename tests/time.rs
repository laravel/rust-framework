//! The application's time: `laravel::now()` and tests' time travel.

use laravel::Application;
use laravel::config::Env;
use laravel::time::{ToSpan, Zoned, civil};

fn app() -> Application {
    Application::configure()
        .with_env(Env::from_iter([("APP_TIMEZONE", "America/Chicago")]))
        .create()
}

async fn now(app: &Application) -> Zoned {
    app.scope(async { laravel::now() }).await
}

#[tokio::test]
async fn now_is_utc_even_with_a_legacy_timezone_setting_and_zoned_time_travel() {
    let app = app();
    let midnight = civil::date(2026, 10, 5)
        .at(0, 0, 0, 0)
        .in_tz("America/Chicago")
        .unwrap();
    app.travel_to(&midnight);
    let current = now(&app).await;
    assert_eq!(current.time_zone(), &laravel::time::tz::TimeZone::UTC);
    assert_eq!(current.hour(), 5);
    assert_eq!(current.timestamp(), midnight.timestamp());
}

#[tokio::test]
async fn time_travels_by_calendar_units_in_utc() {
    let app = app();
    let end_of_january = civil::date(2026, 1, 31).at(23, 0, 0, 0).in_tz("UTC").unwrap();

    app.travel_to(&end_of_january);
    assert_eq!(now(&app).await, end_of_january);

    app.travel(1.month());
    assert_eq!(now(&app).await.date(), civil::date(2026, 2, 28));

    app.travel(std::time::Duration::from_secs(60 * 60));
    assert_eq!(now(&app).await.date(), civil::date(2026, 3, 1));
}

#[tokio::test]
async fn frozen_time_stands_still_until_it_travels_back() {
    let app = app();

    let _ = app.freeze_time();
    let frozen = now(&app).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(now(&app).await, frozen);

    let _ = app.travel_back();
    assert!(now(&app).await > frozen);
}

#[test]
fn dates_serialize_as_text() {
    let created_at: laravel::time::Timestamp = "2026-10-05T19:30:00Z".parse().unwrap();

    let json = serde_json::to_string(&created_at).unwrap();
    assert_eq!(json, r#""2026-10-05T19:30:00Z""#);
    assert_eq!(
        serde_json::from_str::<laravel::time::Timestamp>(&json).unwrap(),
        created_at
    );
}
