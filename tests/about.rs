use laravel::Application;
use laravel::config::Env;
use laravel::config::broadcasting::Reverb;
use laravel::config::cache::DatabaseStore as CacheDatabaseStore;
use laravel::testing::MakesConsoleRequests;

#[tokio::test]
async fn about_displays_environment_drivers_and_features() {
    let env = Env::from_iter([
        ("APP_NAME", "Acme Store"),
        ("APP_ENV", "staging"),
        ("APP_DEBUG", "true"),
        ("APP_URL", "https://staging.acme.test/"),
        ("APP_CIPHER", "aes-256-gcm"),
        ("APP_BASE_PATH", "/srv/acme"),
        ("BROADCAST_CONNECTION", "log"),
        ("CACHE_STORE", "memory"),
        ("FILESYSTEM_DISK", "public"),
        ("BCRYPT_ROUNDS", "14"),
        ("LOG_CHANNEL", "daily,stderr"),
        ("LOG_LEVEL", "debug"),
        ("LOG_FORMAT", "json"),
        ("MAIL_MAILER", "log"),
        ("QUEUE_CONNECTION", "sync"),
        ("SESSION_DRIVER", "file"),
        ("SMS_SENDER", "log"),
        ("WORKFLOW_STORE", "memory"),
        #[cfg(feature = "database")]
        ("DB_CONNECTION", "main"),
        #[cfg(feature = "database")]
        ("DATABASE_URL", "sqlite::memory:"),
        #[cfg(feature = "inertia")]
        ("INERTIA_SSR", "true"),
    ]);

    let app = Application::configure().replace_env(env).create();
    let result = app.command("about").await;

    result.assert_successful();
    assert!(result.error_output().is_empty());
    assert!(!result.output().contains('\x1b'));

    let out = result.output();
    assert!(out.contains("Environment\n"), "{out}");
    assert!(out.contains("Drivers\n"), "{out}");
    assert!(out.contains("Features\n"), "{out}");
    assert!(out.contains("Application Name") && out.contains("Acme Store"), "{out}");
    assert!(
        out.contains("Laravel Version") && out.contains(laravel::VERSION),
        "{out}"
    );
    assert!(out.contains("Environment") && out.contains("staging"), "{out}");
    assert!(out.contains("Debug Mode") && out.contains("ENABLED"), "{out}");
    assert!(
        out.contains("URL") && out.contains("https://staging.acme.test"),
        "{out}"
    );
    assert!(out.contains("Timezone") && out.contains("UTC"), "{out}");
    assert!(out.contains("Cipher") && out.contains("AES-256-GCM"), "{out}");
    assert!(out.contains("Base Path") && out.contains("/srv/acme"), "{out}");
    assert!(out.contains("Broadcasting") && out.contains("log"), "{out}");
    assert!(out.contains("Cache") && out.contains("memory"), "{out}");
    assert!(out.contains("Filesystem") && out.contains("public (local)"), "{out}");
    assert!(out.contains("Hashing") && out.contains("bcrypt (14 rounds)"), "{out}");
    assert!(
        out.contains("Logs") && out.contains("daily, stderr (debug, json)"),
        "{out}"
    );
    assert!(out.contains("Mail") && out.contains("log"), "{out}");
    assert!(out.contains("Queue") && out.contains("sync"), "{out}");
    assert!(out.contains("Session") && out.contains("file"), "{out}");
    assert!(out.contains("SMS") && out.contains("log"), "{out}");
    assert!(out.contains("Workflow") && out.contains("memory"), "{out}");
    assert!(out.contains("..."), "{out}");

    #[cfg(feature = "database")]
    assert!(out.contains("Database") && out.contains("main (sqlite)"), "{out}");
    #[cfg(feature = "inertia")]
    assert!(out.contains("Inertia SSR") && out.contains("ENABLED"), "{out}");
}

#[tokio::test]
async fn about_json_outputs_structured_sections_and_values() {
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_NAME", "JsonApp"),
            ("APP_ENV", "local"),
            ("APP_DEBUG", "false"),
            ("APP_URL", "http://127.0.0.1:8000"),
            #[cfg(feature = "database")]
            ("DB_CONNECTION", "sqlite"),
            #[cfg(feature = "database")]
            ("DATABASE_URL", "sqlite::memory:"),
        ]))
        .with_config(|config, _| {
            config.cache.add_store("reports", CacheDatabaseStore::new());
            config.cache.default = "reports".to_owned();
            config
                .broadcasting
                .add_connection("realtime", Reverb::new("app-id", "app-key", "app-secret"));
            config.broadcasting.default = "realtime".to_owned();
        })
        .create();

    let result = app.command("about --json").await;
    result.assert_successful();
    assert!(result.error_output().is_empty());
    assert_eq!(result.output().lines().count(), 1);

    let json: serde_json::Value = serde_json::from_str(result.output()).unwrap();
    let root = json.as_object().unwrap();
    let keys: Vec<&str> = root.keys().map(String::as_str).collect();
    assert_eq!(keys, ["environment", "drivers", "features"]);

    assert_eq!(json["environment"]["application_name"], "JsonApp");
    assert_eq!(json["environment"]["laravel_version"], laravel::VERSION);
    assert_eq!(json["environment"]["environment"], "local");
    assert_eq!(json["environment"]["debug_mode"], false);
    assert_eq!(json["environment"]["url"], "http://127.0.0.1:8000");
    assert_eq!(json["environment"]["timezone"], "UTC");
    assert_eq!(json["environment"]["cipher"], "AES-256-CBC");
    assert_eq!(json["environment"]["base_path"], ".");

    assert_eq!(json["drivers"]["broadcasting"], "realtime (reverb)");
    assert_eq!(json["drivers"]["cache"], "reports (database)");
    assert_eq!(json["drivers"]["filesystem"], "local");
    assert_eq!(json["drivers"]["hashing"], "bcrypt (12 rounds)");
    assert_eq!(json["drivers"]["logs"], "stderr (info)");
    assert_eq!(json["drivers"]["mail"], "log");
    assert_eq!(json["drivers"]["queue"], "database");
    assert_eq!(json["drivers"]["session"], "cookie");
    assert_eq!(json["drivers"]["sms"], "log");
    assert_eq!(json["drivers"]["workflow"], "database");

    #[cfg(feature = "database")]
    assert_eq!(json["drivers"]["database"], "sqlite");
    #[cfg(not(feature = "database"))]
    assert!(json["drivers"].get("database").is_none());

    #[cfg(feature = "search")]
    assert_eq!(json["drivers"]["search"], "database");
    #[cfg(not(feature = "search"))]
    assert!(json["drivers"].get("search").is_none());

    assert_eq!(json["features"]["inertia"], cfg!(feature = "inertia"));
    assert_eq!(json["features"]["minijinja"], cfg!(feature = "minijinja"));
    assert_eq!(json["features"]["redis"], cfg!(feature = "redis"));
    assert_eq!(json["features"]["reverb"], cfg!(feature = "reverb"));
    assert_eq!(json["features"]["s3"], cfg!(feature = "s3"));
    assert_eq!(json["features"]["search"], cfg!(feature = "search"));
    assert_eq!(json["features"]["ses"], cfg!(feature = "ses"));
    assert_eq!(json["features"]["sqs"], cfg!(feature = "sqs"));
    #[cfg(feature = "inertia")]
    assert_eq!(json["features"]["inertia_ssr"], false);
}

#[tokio::test]
async fn about_only_filters_sections_case_insensitively_in_text_and_json() {
    let app = Application::configure().replace_env(Env::default()).create();

    let env_only = app.command("about --only=environment").await;
    env_only.assert_successful();
    assert!(env_only.output().contains("Environment\n"));
    assert!(!env_only.output().contains("Drivers\n"));
    assert!(!env_only.output().contains("Features\n"));

    let two_sections = app.command("about --only=DRIVERS,Environment").await;
    two_sections.assert_successful();
    let out = two_sections.output();
    let env_pos = out.find("Environment\n").expect("environment section");
    let drv_pos = out.find("Drivers\n").expect("drivers section");
    assert!(env_pos < drv_pos, "sections keep canonical order:\n{out}");
    assert!(!out.contains("Features\n"));

    let json_only = app.command("about --json --only=environment,drivers,environment").await;
    json_only.assert_successful();
    let parsed: serde_json::Value = serde_json::from_str(json_only.output()).unwrap();
    let keys: Vec<&str> = parsed.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["environment", "drivers"]);

    let repeated = app.command("about --json --only=features --only=environment").await;
    repeated.assert_successful();
    let parsed: serde_json::Value = serde_json::from_str(repeated.output()).unwrap();
    let keys: Vec<&str> = parsed.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["environment", "features"]);
}

#[tokio::test]
async fn about_rejects_unknown_or_empty_only_sections() {
    let app = Application::configure().replace_env(Env::default()).create();

    for (args, expected) in [
        (["about", "--only=bogus"].as_slice(), "unknown section `bogus`"),
        (
            ["about", "--only=environment,Missing"].as_slice(),
            "unknown section `Missing`",
        ),
        (
            ["about", "--only="].as_slice(),
            "`--only` requires at least one section",
        ),
        (
            ["about", "--only= , "].as_slice(),
            "`--only` requires at least one section",
        ),
        (["about", "--json", "--only=nope"].as_slice(), "unknown section `nope`"),
    ] {
        let result = app.command_args(args).await;
        result.assert_exit_code(2);
        assert!(result.output().is_empty(), "{args:?}: {}", result.output());
        result
            .assert_error_output_contains(expected)
            .assert_error_output_contains("environment, drivers, features");
    }
}

#[tokio::test]
async fn about_never_leaks_secrets_in_text_or_json_output() {
    let app_key = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    let prev_key = "base64:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=";
    let db_secret = "super_secret_db_pass_98765";
    let redis_secret = "super_secret_redis_pass_54321";
    let resend_key = "re_live_secret_token_xyz999";
    let aws_key = "AKIASECRETACCESSKEY123";
    let aws_secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYSECRETKEY";
    let aws_token = "FwoGZXIvYXdzESECRETTOKEN";
    let reverb_id = "reverb-secret-app-id";
    let reverb_key = "reverb-secret-key-val";
    let reverb_secret = "reverb-secret-signing-val";
    let telnyx_key = "KEY0123456789_TELNYX_SECRET";
    let slack_token = "xoxb-secret-slack-bot-token";
    let slack_secret = "slack-signing-secret-value";
    let otel_secret = "otel-bearer-secret-header";

    let vars = [
        ("APP_KEY", app_key.to_owned()),
        ("APP_PREVIOUS_KEYS", prev_key.to_owned()),
        (
            "REDIS_URL",
            format!("redis://default:{redis_secret}@redis.internal:6379/0"),
        ),
        ("RESEND_API_KEY", resend_key.to_owned()),
        ("AWS_ACCESS_KEY_ID", aws_key.to_owned()),
        ("AWS_SECRET_ACCESS_KEY", aws_secret.to_owned()),
        ("AWS_SESSION_TOKEN", aws_token.to_owned()),
        ("AWS_BUCKET", "private-uploads".to_owned()),
        ("BROADCAST_CONNECTION", "reverb".to_owned()),
        ("REVERB_APP_ID", reverb_id.to_owned()),
        ("REVERB_APP_KEY", reverb_key.to_owned()),
        ("REVERB_APP_SECRET", reverb_secret.to_owned()),
        ("TELNYX_KEY", telnyx_key.to_owned()),
        ("SLACK_BOT_USER_OAUTH_TOKEN", slack_token.to_owned()),
        ("SLACK_SIGNING_SECRET", slack_secret.to_owned()),
        #[cfg(feature = "database")]
        (
            "DATABASE_URL",
            format!("postgres://dbuser:{db_secret}@db.internal:5432/production"),
        ),
        #[cfg(feature = "opentelemetry")]
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://otel.internal:4318".to_owned()),
        #[cfg(feature = "opentelemetry")]
        (
            "OTEL_EXPORTER_OTLP_HEADERS",
            format!("authorization=Bearer {otel_secret}"),
        ),
    ];

    let app = Application::configure().replace_env(Env::from_iter(vars)).create();

    let secrets = [
        app_key,
        prev_key,
        db_secret,
        redis_secret,
        resend_key,
        aws_key,
        aws_secret,
        aws_token,
        reverb_id,
        reverb_key,
        reverb_secret,
        telnyx_key,
        slack_token,
        slack_secret,
        otel_secret,
        "dbuser",
        "db.internal",
        "redis.internal",
        "otel.internal",
    ];

    for invocation in ["about", "about --json"] {
        let result = app.command(invocation).await;
        result.assert_successful();
        assert!(result.error_output().is_empty());
        for secret in secrets {
            assert!(
                !result.output().contains(secret),
                "`{invocation}` leaked `{secret}` in:\n{}",
                result.output()
            );
        }
    }
}

#[tokio::test]
async fn about_respects_quiet_flag() {
    let app = Application::configure().replace_env(Env::default()).create();

    let result = app.command("about -q").await;
    result.assert_successful();
    assert!(result.output().is_empty());
    assert!(result.error_output().is_empty());
}
