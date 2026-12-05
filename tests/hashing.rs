use laravel::Application;
use laravel::config::Env;
use laravel::config::hashing::{Argon, Driver, Hashing};
use laravel::foundation::StartupError;
use laravel::hash::{self, PasswordHash, PasswordTooLong};
use laravel::http::StatusCode;

fn app(rounds: &str) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("BCRYPT_ROUNDS", rounds)]))
        .create()
}

fn argon2_app(memory: &str, time: &str, threads: &str) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("HASH_DRIVER", "argon2id"),
            ("ARGON_MEMORY", memory),
            ("ARGON_TIME", time),
            ("ARGON_THREADS", threads),
        ]))
        .create()
}

#[tokio::test]
async fn passwords_hash_as_2y_with_the_configured_rounds_and_check() {
    app("5")
        .scope(async || {
            let hash = hash::make("secret-password").await?;

            assert!(hash.as_str().starts_with("$2y$05$"), "{}", hash.as_str());
            assert_eq!(hash.as_str().len(), 60);
            assert!(hash::check("secret-password", &hash).await);
            assert!(!hash::check("secret-passwore", &hash).await);
            assert_ne!(hash::make("secret-password").await?, hash, "each hash has its own salt");
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn passwords_hash_as_argon2id_with_configured_parameters_and_check() {
    argon2_app("64", "2", "1")
        .scope(async || {
            let hash = hash::make("secret-password").await?;

            assert!(
                hash.as_str().starts_with("$argon2id$v=19$m=64,t=2,p=1$"),
                "{}",
                hash.as_str()
            );
            assert!(hash::check("secret-password", &hash).await);
            assert!(!hash::check("secret-passwore", &hash).await);
            assert_ne!(hash::make("secret-password").await?, hash, "each hash has its own salt");
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn argon2id_supports_passwords_longer_than_72_bytes_without_truncation() {
    argon2_app("64", "1", "1")
        .scope(async || {
            let passphrase = format!("{}—{}", "é".repeat(40), "trailing-entropy");
            assert!(passphrase.len() > hash::MAX_PASSWORD_BYTES);

            let hash = hash::make(&passphrase).await?;

            assert!(hash::check(&passphrase, &hash).await);
            assert!(!hash::check(&format!("{passphrase}!"), &hash).await);
            assert!(!hash::check(&passphrase[..passphrase.len() - 1], &hash).await);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn check_verifies_both_bcrypt_and_argon2id_regardless_of_configured_driver() {
    let bcrypt_hash = app("4")
        .scope(async || hash::make("secret-password").await)
        .await
        .unwrap();
    let argon2_hash = argon2_app("64", "1", "1")
        .scope(async || hash::make("secret-password").await)
        .await
        .unwrap();

    argon2_app("64", "1", "1")
        .scope(async || {
            assert!(hash::check("secret-password", &bcrypt_hash).await);
            assert!(!hash::check("wrong-password", &bcrypt_hash).await);
            assert!(hash::check("secret-password", &argon2_hash).await);
        })
        .await;

    app("4")
        .scope(async || {
            assert!(hash::check("secret-password", &argon2_hash).await);
            assert!(!hash::check("wrong-password", &argon2_hash).await);
            assert!(hash::check("secret-password", &bcrypt_hash).await);
        })
        .await;
}

#[tokio::test]
async fn hashes_need_rehashing_unless_they_are_2y_with_the_configured_rounds() {
    let hash = app("4")
        .scope(async || hash::make("secret-password").await)
        .await
        .unwrap();
    let argon2_hash = argon2_app("64", "1", "1")
        .scope(async || hash::make("secret-password").await)
        .await
        .unwrap();
    let as_2b = hash.as_str().replacen("$2y$", "$2b$", 1);

    app("4")
        .scope(async || {
            assert!(!hash::needs_rehash(&hash));
            assert!(hash::needs_rehash(&as_2b));
            assert!(hash::needs_rehash(&argon2_hash));
            assert!(hash::needs_rehash(""));
            assert!(hash::needs_rehash("secret-password"));
        })
        .await;
    app("5").scope(async || assert!(hash::needs_rehash(&hash))).await;
}

#[tokio::test]
async fn argon2id_hashes_need_rehashing_on_algorithm_or_parameter_mismatch() {
    let bcrypt_hash = app("4")
        .scope(async || hash::make("secret-password").await)
        .await
        .unwrap();
    let argon2_hash = argon2_app("64", "1", "1")
        .scope(async || hash::make("secret-password").await)
        .await
        .unwrap();

    argon2_app("64", "1", "1")
        .scope(async || {
            assert!(!hash::needs_rehash(&argon2_hash));
            assert!(hash::needs_rehash(&bcrypt_hash));
            assert!(hash::needs_rehash(""));
            assert!(hash::needs_rehash("not-a-hash"));
            assert!(hash::needs_rehash("$argon2id$v=19$m=64,t=1,p=1"));
        })
        .await;

    argon2_app("128", "1", "1")
        .scope(async || assert!(hash::needs_rehash(&argon2_hash)))
        .await;
    argon2_app("64", "2", "1")
        .scope(async || assert!(hash::needs_rehash(&argon2_hash)))
        .await;
    argon2_app("64", "1", "2")
        .scope(async || assert!(hash::needs_rehash(&argon2_hash)))
        .await;
}

#[tokio::test]
async fn passwords_over_72_bytes_are_refused_rather_than_cut_short() {
    app("4")
        .scope(async || {
            let at_limit = "é".repeat(36);
            let hash = hash::make(&at_limit).await.unwrap();
            assert!(hash::check(&at_limit, &hash).await);

            let error = hash::make(&format!("{at_limit}a")).await.unwrap_err();
            assert!(error.is::<PasswordTooLong>());
            assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        })
        .await;
}

#[test]
fn rounds_default_to_12_and_must_be_ones_bcrypt_accepts() {
    assert_eq!(Hashing::default().rounds, 12);
    assert_eq!(Hashing::from_env(&Env::default()).rounds, 12);

    for invalid in ["3", "32", "twelve"] {
        let env = Env::from_iter([("BCRYPT_ROUNDS", invalid)]);

        assert_eq!(Hashing::from_env(&env).rounds, 12);
        assert!(env.validate().unwrap_err().to_string().contains("BCRYPT_ROUNDS"));
    }
}

#[tokio::test]
async fn php_argon2id_vector_verifies_and_matches_default_argon_settings() {
    // Matches PHP's `password_hash('secret', PASSWORD_ARGON2ID, ['memory_cost' => 65536, 'time_cost' => 4, 'threads' => 1])`.
    const PHP_ARGON2ID: &str =
        "$argon2id$v=19$m=65536,t=4,p=1$MDEyMzQ1Njc4OWFiY2RlZg$Bz3bZTnhBn2YNx9lXZ3uwg5ea4IXJrTfFrtuaVQ7yFw";

    let default_argon = Application::configure()
        .replace_env(Env::from_iter([("HASH_DRIVER", "argon2id")]))
        .create();

    default_argon
        .scope(async || {
            assert!(hash::check("secret", PHP_ARGON2ID).await);
            assert!(!hash::check("wrong", PHP_ARGON2ID).await);
            assert!(!hash::needs_rehash(PHP_ARGON2ID));
        })
        .await;

    app("4")
        .scope(async || {
            assert!(hash::check("secret", PHP_ARGON2ID).await);
            assert!(hash::needs_rehash(PHP_ARGON2ID));
        })
        .await;
}

#[test]
fn driver_and_argon_defaults_and_env_parsing_validate_inputs() {
    let default = Hashing::default();
    assert_eq!(default.driver, Driver::Bcrypt);
    assert_eq!(
        default.argon,
        Argon {
            memory: 65_536,
            time: 4,
            threads: 1,
        }
    );
    assert_eq!(Hashing::from_env(&Env::default()), default);

    let env = Env::from_iter([
        ("HASH_DRIVER", "Argon2id"),
        ("ARGON_MEMORY", "32768"),
        ("ARGON_TIME", "3"),
        ("ARGON_THREADS", "2"),
    ]);
    let parsed = Hashing::from_env(&env);
    assert!(env.validate().is_ok());
    assert_eq!(parsed.driver, Driver::Argon2id);
    assert_eq!(
        parsed.argon,
        Argon {
            memory: 32_768,
            time: 3,
            threads: 2,
        }
    );

    for (key, value) in [
        ("HASH_DRIVER", "scrypt"),
        ("HASH_DRIVER", "argon2i"),
        ("ARGON_MEMORY", "7"),
        ("ARGON_MEMORY", "abc"),
        ("ARGON_TIME", "0"),
        ("ARGON_THREADS", "0"),
        ("ARGON_THREADS", "16777216"),
    ] {
        let env = Env::from_iter([(key, value)]);
        let _ = Hashing::from_env(&env);
        let error = env.validate().unwrap_err().to_string();
        assert!(error.contains(key), "{key}={value}: {error}");
    }
}

#[test]
fn rounds_set_out_of_range_in_code_stop_the_application_from_starting() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.hashing.rounds = 40)
        .try_create()
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "the application's password hashing is invalid: bcrypt's rounds must be between 4 and 31, not 40"
    );
}

#[test]
fn invalid_argon_parameters_stop_the_application_from_starting() {
    let error = Application::configure()
        .replace_env(Env::from_iter([("ARGON_MEMORY", "16"), ("ARGON_THREADS", "4")]))
        .try_create()
        .unwrap_err();
    assert!(matches!(error, StartupError::Hashing(_)));
    assert!(error.to_string().contains("8 * threads (32 KiB)"), "{error}");

    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.hashing.argon.time = 0)
        .try_create()
        .unwrap_err();
    assert!(matches!(error, StartupError::Hashing(_)));
    assert!(error.to_string().contains("time must be at least 1"), "{error}");

    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.hashing.argon.memory = 4)
        .try_create()
        .unwrap_err();
    assert!(matches!(error, StartupError::Hashing(_)));
    assert!(error.to_string().contains("memory must be at least 8 KiB"), "{error}");
}

#[test]
fn stored_hashes_are_redacted_in_debug_output() {
    #[derive(Debug)]
    #[expect(dead_code, reason = "the test reads the fields only through `Debug`")]
    struct User {
        email: String,
        password: PasswordHash,
    }
    for raw in [
        "$2y$04$a00sXhTyLarJluVqJv6oIe39zZcRUDrmRAo3aeIuOn4SVlee0IjP2",
        "$argon2id$v=19$m=64,t=1,p=1$c29tZXNhbHQ$RdescudvJCsgt3ub+b+dWRWJTmaaJObG",
    ] {
        let user = User {
            email: "taylor@example.com".into(),
            password: raw.into(),
        };

        let output = format!("{user:?}");

        assert!(output.contains("password: PasswordHash([redacted])"), "{output}");
        assert!(!output.contains("$2y$"));
        assert!(!output.contains("$argon2id$"));
    }
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn stored_hashes_bind_and_decode_as_text() -> laravel::Result<()> {
    use laravel::config::database::{ConnectionConfig, Database};
    use laravel::db::{self, DatabaseManager};

    #[derive(db::FromRow)]
    struct User {
        password: PasswordHash,
        previous_password: Option<PasswordHash>,
    }

    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect(config)?;
    let password = PasswordHash::from("$2y$04$a00sXhTyLarJluVqJv6oIe39zZcRUDrmRAo3aeIuOn4SVlee0IjP2");
    let previous_password: Option<PasswordHash> = None;

    db::query!(
        connection,
        "CREATE TABLE users (password TEXT NOT NULL, previous_password TEXT)"
    )
    .statement()
    .await?;
    db::query!(connection, "INSERT INTO users VALUES ({password}, {previous_password})")
        .insert()
        .await?;
    let user = db::query!(connection, "SELECT * FROM users")
        .select_one_as::<User>()
        .await?
        .unwrap();
    let mut native_connection = connection.typed::<db::sqlx::Sqlite>()?.acquire().await?;
    let native: PasswordHash = db::sqlx::query_scalar("SELECT password FROM users")
        .fetch_one(&mut *native_connection)
        .await?;
    db::sqlx::query("INSERT INTO users (password) VALUES (?)")
        .bind(&native)
        .execute(&mut *native_connection)
        .await?;
    let count: i64 = db::sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE password = ?")
        .bind(native.clone())
        .fetch_one(&mut *native_connection)
        .await?;

    assert_eq!(user.password, password);
    assert_eq!(user.previous_password, None);
    assert_eq!(native, password);
    assert_eq!(count, 2);
    Ok(())
}
