use std::path::Path;

use laravel::Application;
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::testing::MakesConsoleRequests;
use rstest::rstest;

use crate::support::TempDir;

const KEY: &str = "ANvVbPbE0tWMHpUySh6liY4WaCmAYKXP";

fn app(root: &Path) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .create()
}

fn displayed_key(output: &str) -> &str {
    let start = output
        .find("base64:")
        .expect("the output should show the generated key");

    output[start..].split_whitespace().next().unwrap()
}

#[tokio::test]
async fn encrypting_writes_the_environment_next_to_it_with_a_generated_key() {
    let root = TempDir::with_files("env-encrypt", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root).command("env:encrypt").await;

    result
        .assert_successful()
        .assert_error_output_contains(".env.encrypted");
    let encrypter = Encrypter::new(displayed_key(result.output()), Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:16:"APP_NAME=Laravel";"#
    );
}

#[tokio::test]
async fn encrypting_fails_without_the_environment_file() {
    let root = TempDir::new("env-encrypt-missing");

    let result = app(&root).command("env:encrypt").await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("environment file `.env` not found");
    assert!(!root.join(".env.encrypted").exists());
}

#[tokio::test]
async fn encrypting_keeps_an_existing_encrypted_file() {
    let root = TempDir::with_files(
        "env-encrypt-existing",
        &[(".env", "APP_NAME=Laravel"), (".env.encrypted", "existing")],
    );

    let result = app(&root).command("env:encrypt").await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`.env.encrypted` already exists; pass `--force` to replace it");
    assert_eq!(
        std::fs::read_to_string(root.join(".env.encrypted")).unwrap(),
        "existing"
    );
}

#[tokio::test]
async fn encrypting_with_force_replaces_an_existing_encrypted_file() {
    let root = TempDir::with_files(
        "env-encrypt-force",
        &[(".env", "APP_NAME=Laravel"), (".env.encrypted", "existing")],
    );

    let result = app(&root).command("env:encrypt --force").await;

    result.assert_successful();
    let encrypter = Encrypter::new(displayed_key(result.output()), Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:16:"APP_NAME=Laravel";"#
    );
}

#[tokio::test]
async fn encrypting_an_environment_writes_its_own_encrypted_file() {
    let root = TempDir::with_files(
        "env-encrypt-env",
        &[(".env", "APP_NAME=Local"), (".env.production", "APP_NAME=Production")],
    );

    let result = app(&root)
        .command_args(["env:encrypt", "--env", "production", "--key", KEY])
        .await;

    result
        .assert_successful()
        .assert_error_output_contains(".env.production.encrypted");
    assert!(!root.join(".env.encrypted").exists());
    let encrypter = Encrypter::new(KEY, Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.production.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:19:"APP_NAME=Production";"#
    );
}

#[rstest]
#[case::parent_directory("../outside")]
#[case::nested("nested/production")]
#[case::backslash("nested\\production")]
#[case::dots("..")]
#[case::terminal_escape("\u{1b}[2Jproduction")]
#[case::empty("")]
#[tokio::test]
async fn encrypting_accepts_only_a_plain_environment_name(#[case] env: &str) {
    let root = TempDir::new("env-encrypt-env-name");
    for file in [".env", ".env.production", "nested/.env.production"] {
        root.write(file, "APP_NAME=Laravel");
    }
    root.write("app/.env", "APP_NAME=Laravel");
    let app_root = root.join("app");
    let before = files(&root);

    let result = app(&app_root)
        .command_args(["env:encrypt", "--env", env, "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`--env` must be a plain environment name, such as `production`")
        .assert_error_output_missing("\u{1b}[2J");
    assert_eq!(files(&root), before);
}

#[cfg(unix)]
#[tokio::test]
async fn encrypting_replaces_a_symbolic_link_instead_of_writing_through_it() {
    let root = TempDir::with_files(
        "env-encrypt-symlink",
        &[(".env", "APP_NAME=Laravel"), ("victim", "untouched")],
    );
    std::os::unix::fs::symlink(root.join("victim"), root.join(".env.encrypted")).unwrap();

    let result = app(&root).command_args(["env:encrypt", "--force", "--key", KEY]).await;

    result.assert_successful();
    assert_eq!(std::fs::read_to_string(root.join("victim")).unwrap(), "untouched");
    assert!(!root.join(".env.encrypted").is_symlink());
}

#[cfg(unix)]
#[tokio::test]
async fn encrypting_refuses_a_dangling_symbolic_link_without_force() {
    let root = TempDir::with_files("env-encrypt-dangling", &[(".env", "APP_NAME=Laravel")]);
    std::os::unix::fs::symlink(root.join("created-by-the-link"), root.join(".env.encrypted")).unwrap();

    let result = app(&root).command_args(["env:encrypt", "--key", KEY]).await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`.env.encrypted` already exists");
    assert!(!root.join("created-by-the-link").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_write_keeps_the_previous_encrypted_file_and_leaves_no_temporary_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = TempDir::with_files(
        "env-encrypt-failed-write",
        &[(".env", "APP_NAME=Laravel"), (".env.encrypted", "previous")],
    );
    let read_only = std::fs::Permissions::from_mode(0o555);
    std::fs::set_permissions(&*root, read_only).unwrap();

    let result = app(&root).command_args(["env:encrypt", "--force", "--key", KEY]).await;

    std::fs::set_permissions(&*root, std::fs::Permissions::from_mode(0o755)).unwrap();
    result
        .assert_exit_code(1)
        .assert_error_output_contains("failed to write `.env.encrypted`")
        .assert_error_output_missing("APP_NAME");
    assert_eq!(
        std::fs::read_to_string(root.join(".env.encrypted")).unwrap(),
        "previous"
    );
    assert_eq!(files(&root).len(), 2);
}

#[tokio::test]
async fn encrypting_interactively_asks_for_a_key_without_showing_it() {
    let root = TempDir::with_files("env-encrypt-ask", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root)
        .command("env:encrypt")
        .expects_choice("What encryption key would you like to use?", "ask")
        .expects_password("What is the encryption key?", KEY)
        .await;

    result
        .assert_successful()
        .assert_output_missing(KEY)
        .assert_error_output_missing(KEY);
    let encrypter = Encrypter::new(KEY, Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:16:"APP_NAME=Laravel";"#
    );
}

#[tokio::test]
async fn encrypting_interactively_can_generate_the_key() {
    let root = TempDir::with_files("env-encrypt-generate", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root)
        .command("env:encrypt")
        .expects_choice("What encryption key would you like to use?", "generate")
        .await;

    result.assert_successful();
    let encrypter = Encrypter::new(displayed_key(result.output()), Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:16:"APP_NAME=Laravel";"#
    );
}

#[tokio::test]
async fn encrypting_with_prune_deletes_the_environment_file() {
    let root = TempDir::with_files("env-encrypt-prune", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root).command_args(["env:encrypt", "--prune", "--key", KEY]).await;

    result.assert_successful();
    assert!(!root.join(".env").exists());
    let encrypter = Encrypter::new(KEY, Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:16:"APP_NAME=Laravel";"#
    );
}

#[tokio::test]
async fn a_failed_write_never_prunes_the_environment_file() {
    // A non-empty directory can't be replaced, while `.env` itself could still be deleted.
    let root = TempDir::with_files(
        "env-encrypt-prune-failed",
        &[(".env", "APP_NAME=Laravel"), (".env.encrypted/keep", "")],
    );

    let result = app(&root)
        .command_args(["env:encrypt", "--prune", "--force", "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("failed to write `.env.encrypted`");
    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "APP_NAME=Laravel");
}

/// The readable file's entries, with each value decrypted.
fn readable_entries(contents: &str) -> Vec<(String, String)> {
    let encrypter = Encrypter::new(KEY, Cipher::Aes256Cbc).unwrap();

    contents
        .lines()
        .map(|line| {
            let (name, payload) = line.split_once('=').expect("each line should be NAME=payload");
            (name.to_owned(), encrypter.decrypt_string(payload).unwrap())
        })
        .collect()
}

async fn encrypt_readable(env: &str) -> (TempDir, String) {
    let root = TempDir::with_files("env-encrypt-readable", &[(".env", env)]);

    app(&root)
        .command_args(["env:encrypt", "--readable", "--key", KEY])
        .await
        .assert_successful();

    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    (root, encrypted)
}

#[tokio::test]
async fn readable_encryption_writes_one_encrypted_value_per_variable() {
    let (_root, encrypted) = encrypt_readable("APP_NAME=Laravel\nAPP_ENV=local").await;

    assert!(encrypted.ends_with('\n'));
    assert_eq!(
        readable_entries(&encrypted),
        [
            ("APP_NAME".to_owned(), "Laravel".to_owned()),
            ("APP_ENV".to_owned(), "local".to_owned())
        ]
    );
}

#[rstest]
#[case::comments_and_blank_lines("# Comment\nAPP_NAME=Laravel\n\nAPP_ENV=local", &[("APP_NAME", "Laravel"), ("APP_ENV", "local")])]
#[case::multiline_values(
    "APP_TEST_1=\"line1\nline2\nline3\"\nAPP_TEST_2=\"línea1\nlìnea2\nlïne3\"",
    &[("APP_TEST_1", "\"line1\nline2\nline3\""), ("APP_TEST_2", "\"línea1\nlìnea2\nlïne3\"")]
)]
#[case::references_unexpanded(
    "APP_TEST=x\nAPP_TEST_1=${APP_TEST}\nAPP_TEST_2=\"${APP_TEST}\"",
    &[("APP_TEST", "x"), ("APP_TEST_1", "${APP_TEST}"), ("APP_TEST_2", "\"${APP_TEST}\"")]
)]
#[case::single_quoted_multiline_values(
    "KEY='-----BEGIN-----\nabc\n-----END-----'\nNEXT=1",
    &[("KEY", "'-----BEGIN-----\nabc\n-----END-----'"), ("NEXT", "1")]
)]
#[case::multiline_values_after_spaces(
    "KEY = \"a\n# kept\n\nb\"\nNEXT=1",
    &[("KEY ", " \"a\n# kept\n\nb\""), ("NEXT", "1")]
)]
#[case::crlf_inside_a_multiline_value("KEY=\"a\r\nb\"\r\nNEXT=1", &[("KEY", "\"a\r\nb\""), ("NEXT", "1")])]
#[case::quotes_and_accents(
    "NAME_1=\"Máximus\"\nNAME_3=\"M'aximus Decimus Meridius\"",
    &[("NAME_1", "\"Máximus\""), ("NAME_3", "\"M'aximus Decimus Meridius\"")]
)]
#[case::equals_signs_in_values("DSN=mysql://u:p@h/db?a=b&c==d", &[("DSN", "mysql://u:p@h/db?a=b&c==d")])]
#[case::hashes_and_shell_characters(
    "#!/usr/bin/env bash\nHASH=a # not a comment here\nPASSWORD='p#$%`id`$(whoami);|&<>'\nPERCENT=100%%PATH%",
    &[("HASH", "a # not a comment here"), ("PASSWORD", "'p#$%`id`$(whoami);|&<>'"), ("PERCENT", "100%%PATH%")]
)]
#[case::crlf_and_a_lone_cr_that_stays_in_its_value("A=1\r\nB=2\rC=3", &[("A", "1"), ("B", "2\rC=3")])]
#[case::backslashes_and_unicode("WIN=\"C:\\\\path\"\nEMOJI=\"🦀 中文\"", &[("WIN", "\"C:\\\\path\""), ("EMOJI", "\"🦀 中文\"")])]
#[tokio::test]
async fn readable_encryption_keeps_each_value_exactly_as_written(#[case] env: &str, #[case] expected: &[(&str, &str)]) {
    let (_root, encrypted) = encrypt_readable(env).await;

    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    assert_eq!(readable_entries(&encrypted), expected);
}

#[rstest]
#[case::a_line_without_an_equals_sign(
    "APP_NAME=SENTINEL_SECRET\nNOT_AN_ASSIGNMENT\nAPP_ENV=local\n",
    "line 2 is invalid"
)]
#[case::an_empty_name("APP_NAME=x\n=SENTINEL_SECRET\n", "line 2 is invalid")]
#[case::a_name_that_spans_lines("# comment\n\"APP\nNAME=SENTINEL_SECRET\"\n", "line 2 is invalid")]
#[case::an_unclosed_quote("NAME=O'Reilly\nPASSWORD=SENTINEL_SECRET\n", "line 1 (`NAME`) is invalid")]
#[case::an_unquoted_backslash("PATH=C:\\SENTINEL_SECRET\\\\\n", "line 1 (`PATH`) is invalid")]
#[tokio::test]
async fn readable_encryption_refuses_a_file_the_application_cant_load(#[case] env: &str, #[case] error: &str) {
    let root = TempDir::with_files("env-encrypt-invalid", &[(".env", env)]);

    let result = app(&root)
        .command_args(["env:encrypt", "--readable", "--prune", "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains(&format!("`.env`: {error}"))
        .assert_output_missing("SENTINEL_SECRET")
        .assert_error_output_missing("SENTINEL_SECRET");
    assert!(!root.join(".env.encrypted").exists());
    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), env);
}

#[tokio::test]
async fn readable_encryption_round_trips_multiline_values_however_theyre_quoted() {
    let env = "SINGLE='a\nb'\nSPACED = \"c\n# kept\nd\"\nCRLF=\"e\r\nf\"\n";
    let root = TempDir::with_files("env-readable-round-trip", &[(".env", env)]);
    let app = app(&root);

    app.command_args(["env:encrypt", "--readable", "--prune", "--key", KEY])
        .await
        .assert_successful();
    app.command_args(["env:decrypt", "--key", KEY])
        .await
        .assert_successful();

    assert_eq!(environment_file(&root), env);
}

fn encrypted_value(value: &str) -> String {
    Encrypter::new(KEY, Cipher::Aes256Cbc)
        .unwrap()
        .encrypt_string(value)
        .unwrap()
}

async fn update_readable(env: &str, baseline: &str) -> (TempDir, laravel::testing::TestCommandResult) {
    let root = TempDir::with_files("env-encrypt-update", &[(".env", env), (".env.encrypted", baseline)]);

    let result = app(&root)
        .command_args(["env:encrypt", "--readable", "--key", KEY])
        .await;

    (root, result)
}

fn encrypted_file(root: &Path) -> String {
    std::fs::read_to_string(root.join(".env.encrypted")).unwrap()
}

#[tokio::test]
async fn updating_a_readable_file_changes_only_the_edited_value() {
    let (host, password, env) = (
        encrypted_value("localhost"),
        encrypted_value("1"),
        encrypted_value("production"),
    );
    let baseline = format!("DB_HOST={host}\nDB_PASSWORD={password}\nAPP_ENV={env}\n");

    let (root, result) = update_readable("DB_HOST=localhost\nDB_PASSWORD=2\nAPP_ENV=production\n", &baseline).await;

    result.assert_successful();
    let encrypted = encrypted_file(&root);
    let lines: Vec<&str> = encrypted.split('\n').collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], format!("DB_HOST={host}"));
    assert_ne!(lines[1], format!("DB_PASSWORD={password}"));
    assert_eq!(lines[2], format!("APP_ENV={env}"));
    assert_eq!(lines[3], "");
    assert_eq!(
        readable_entries(&encrypted)[1],
        ("DB_PASSWORD".to_owned(), "2".to_owned())
    );
    assert!(root.join(".env").exists());
}

fn modified(root: &Path) -> std::time::SystemTime {
    std::fs::metadata(root.join(".env.encrypted"))
        .unwrap()
        .modified()
        .unwrap()
}

#[tokio::test]
async fn updating_a_readable_file_writes_nothing_when_no_value_changed() {
    let baseline = format!(
        "DUP={}\nDUP={}\nMULTILINE={}\nREF={}\nEMPTY={}\n",
        encrypted_value("1"),
        encrypted_value("2"),
        encrypted_value("\"first\nsecond\""),
        encrypted_value("\"${DUP}\""),
        encrypted_value("")
    );
    let root = TempDir::with_files(
        "env-encrypt-unchanged",
        &[
            (
                ".env",
                "DUP=1\nDUP=2\nMULTILINE=\"first\nsecond\"\nREF=\"${DUP}\"\nEMPTY=\n",
            ),
            (".env.encrypted", &baseline),
        ],
    );
    let before = modified(&root);
    std::thread::sleep(std::time::Duration::from_millis(20));

    app(&root)
        .command_args(["env:encrypt", "--readable", "--key", KEY])
        .await
        .assert_successful();

    assert_eq!(encrypted_file(&root), baseline);
    assert_eq!(modified(&root), before);
}

#[tokio::test]
async fn updating_a_readable_file_keeps_occurrences_while_adding_deleting_and_reordering() {
    let (first, second) = (encrypted_value("1"), encrypted_value("2"));
    let baseline = format!("DUP={first}\nREMOVED={}\nDUP={second}\n", encrypted_value("secret"));

    let (root, result) = update_readable("NEW=3\nDUP=1\nDUP=changed\n", &baseline).await;

    result.assert_successful();
    let encrypted = encrypted_file(&root);
    let lines: Vec<&str> = encrypted.split('\n').collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1], format!("DUP={first}"));
    assert!(!encrypted.contains("REMOVED="));
    assert_eq!(
        readable_entries(&encrypted),
        [
            ("NEW".to_owned(), "3".to_owned()),
            ("DUP".to_owned(), "1".to_owned()),
            ("DUP".to_owned(), "changed".to_owned())
        ]
    );
}

#[tokio::test]
async fn updating_a_readable_file_keeps_a_later_duplicate_when_an_earlier_one_is_removed() {
    let (first, second) = (encrypted_value("1"), encrypted_value("2"));

    let (root, result) = update_readable("DUP=2\n", &format!("DUP={first}\nDUP={second}\n")).await;

    result.assert_successful();
    assert_eq!(encrypted_file(&root), format!("DUP={second}\n"));
}

#[tokio::test]
async fn updating_reuses_identical_duplicates_in_their_original_order() {
    let (first, second) = (encrypted_value("1"), encrypted_value("1"));

    let (root, result) = update_readable("DUP=1\nOTHER=x\n", &format!("DUP={first}\nDUP={second}\n")).await;

    result.assert_successful();
    assert!(encrypted_file(&root).starts_with(&format!("DUP={first}\nOTHER=")));
}

#[tokio::test]
async fn updating_a_readable_file_treats_a_quote_change_as_a_value_change() {
    let (root, result) = update_readable("DB_PASSWORD=\"1\"", &format!("DB_PASSWORD={}\n", encrypted_value("1"))).await;

    result.assert_successful();
    assert_eq!(
        readable_entries(&encrypted_file(&root)),
        [("DB_PASSWORD".to_owned(), "\"1\"".to_owned())]
    );
}

#[tokio::test]
async fn updating_a_readable_file_can_delete_every_entry() {
    let (root, result) = update_readable("", &format!("DB_PASSWORD={}\n", encrypted_value("1"))).await;

    result.assert_successful();
    assert_eq!(encrypted_file(&root), "");
}

#[tokio::test]
async fn readable_encryption_creates_a_missing_file_for_the_selected_environment() {
    let root = TempDir::with_files("env-encrypt-readable-env", &[(".env.production", "DB_PASSWORD=1\n")]);

    app(&root)
        .command_args([
            "env:encrypt",
            "--readable",
            "--env",
            "production",
            "--key",
            "base64:QU52VmJQYkUwdFdNSHBVeVNoNmxpWTRXYUNtQVlLWFA=",
        ])
        .await
        .assert_successful();

    let encrypted = std::fs::read_to_string(root.join(".env.production.encrypted")).unwrap();
    assert_eq!(
        readable_entries(&encrypted),
        [("DB_PASSWORD".to_owned(), "1".to_owned())]
    );
}

fn other_key_value(value: &str) -> String {
    Encrypter::new("x".repeat(32), Cipher::Aes256Cbc)
        .unwrap()
        .encrypt_string(value)
        .unwrap()
}

fn invalid_baseline(kind: &str) -> String {
    match kind {
        "blob" => Encrypter::new(KEY, Cipher::Aes256Cbc)
            .unwrap()
            .encrypt_string(r#"s:14:"DB_PASSWORD=1\n";"#)
            .unwrap(),
        "wrong_key" => format!("DB_PASSWORD={}", other_key_value("1")),
        "wrong_cipher" => format!(
            "DB_PASSWORD={}",
            Encrypter::new(KEY, Cipher::Aes256Gcm)
                .unwrap()
                .encrypt_string("1")
                .unwrap()
        ),
        "malformed" => "<<<<<<< HEAD".to_owned(),
        "corrupt_deleted_entry" => "REMOVED=invalid".to_owned(),
        _ => unreachable!(),
    }
}

#[rstest]
#[case::blob("blob", "the file isn't in the readable format; pass `--force` to replace it")]
#[case::wrong_key("wrong_key", "line 1 can't be decrypted; check the key and the cipher")]
#[case::wrong_cipher("wrong_cipher", "line 1 can't be decrypted; check the key and the cipher")]
#[case::malformed("malformed", "line 1 isn't a `NAME=payload` entry")]
#[case::corrupt_deleted_entry("corrupt_deleted_entry", "line 1 can't be decrypted; check the key and the cipher")]
#[tokio::test]
async fn updating_rejects_an_invalid_readable_file_without_writing_or_pruning(#[case] kind: &str, #[case] error: &str) {
    let baseline = invalid_baseline(kind);
    let root = TempDir::with_files(
        "env-encrypt-invalid-baseline",
        &[(".env", "DB_PASSWORD=SENTINEL_SECRET\n"), (".env.encrypted", &baseline)],
    );

    let result = app(&root)
        .command_args(["env:encrypt", "--readable", "--prune", "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains(&format!("`.env.encrypted`: {error}"))
        .assert_error_output_missing("SENTINEL_SECRET")
        .assert_error_output_missing(KEY);
    assert_eq!(encrypted_file(&root), baseline);
    assert!(root.join(".env").exists());
}

#[rstest]
#[case::blob("blob")]
#[case::wrong_key("wrong_key")]
#[case::wrong_cipher("wrong_cipher")]
#[case::malformed("malformed")]
#[case::corrupt_deleted_entry("corrupt_deleted_entry")]
#[tokio::test]
async fn forcing_replaces_an_invalid_readable_file(#[case] kind: &str) {
    let root = TempDir::with_files(
        "env-encrypt-force-invalid",
        &[(".env", "DB_PASSWORD=1"), (".env.encrypted", &invalid_baseline(kind))],
    );

    app(&root)
        .command_args(["env:encrypt", "--readable", "--force", "--key", KEY])
        .await
        .assert_successful();

    assert_eq!(
        readable_entries(&encrypted_file(&root)),
        [("DB_PASSWORD".to_owned(), "1".to_owned())]
    );
}

#[rstest]
#[case::same_key_and_cipher("aes-256-cbc", KEY)]
#[case::new_key("aes-256-cbc", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx")]
#[case::new_cipher("aes-256-gcm", KEY)]
#[tokio::test]
async fn forcing_rebuilds_every_readable_value(#[case] cipher: &str, #[case] key: &str) {
    let (first, second) = (encrypted_value("1"), encrypted_value("2"));
    let root = TempDir::with_files(
        "env-encrypt-force-rebuild",
        &[
            (".env", "FIRST=1\nSECOND=2\n"),
            (".env.encrypted", &format!("FIRST={first}\nSECOND={second}\n")),
        ],
    );

    app(&root)
        .command_args(["env:encrypt", "--readable", "--force", "--cipher", cipher, "--key", key])
        .await
        .assert_successful();

    let encrypted = encrypted_file(&root);
    let encrypter = Encrypter::new(key, cipher.parse().unwrap()).unwrap();
    let lines: Vec<&str> = encrypted.lines().collect();
    assert_ne!(lines[0], format!("FIRST={first}"));
    assert_ne!(lines[1], format!("SECOND={second}"));
    assert_eq!(encrypter.decrypt_string(&lines[0]["FIRST=".len()..]).unwrap(), "1");
    assert_eq!(encrypter.decrypt_string(&lines[1]["SECOND=".len()..]).unwrap(), "2");
}

#[rstest]
#[case::crlf("\r\n", "", "\r\n")]
#[case::lone_cr("\r", "", "\r")]
#[case::no_final_newline("\n", "", "")]
#[case::comments_and_whitespace("\r\n  # between\r\n \t\r\n", "  # before\r\n\t\r\n", "\r\n# after\r\n")]
#[tokio::test]
async fn updating_keeps_the_readable_file_byte_for_byte_when_entries_are_unchanged(
    #[case] separator: &str,
    #[case] prefix: &str,
    #[case] suffix: &str,
) {
    let baseline = format!(
        "{prefix}FIRST={}{separator}SECOND={}{suffix}",
        encrypted_value("1"),
        encrypted_value("2")
    );

    let (root, result) = update_readable("FIRST=1\nSECOND=2\n", &baseline).await;

    result.assert_successful();
    assert_eq!(encrypted_file(&root), baseline);
}

#[tokio::test]
async fn updating_a_readable_file_with_comments_rewrites_only_its_entries() {
    let (first, second) = (encrypted_value("1"), encrypted_value("2"));
    let baseline = format!(" # comment\r\nFIRST={first}\r\n\t\r\nSECOND={second}\r\n");

    let (root, result) = update_readable("FIRST=1\nSECOND=3\n", &baseline).await;

    result.assert_successful();
    let encrypted = encrypted_file(&root);
    let lines: Vec<&str> = encrypted.split('\n').collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], format!("FIRST={first}"));
    assert_eq!(readable_entries(&encrypted)[1], ("SECOND".to_owned(), "3".to_owned()));
}

#[tokio::test]
async fn corruption_after_ignored_lines_names_the_physical_line() {
    let root = TempDir::with_files(
        "env-encrypt-corrupt-line",
        &[
            (".env", "FIRST=1"),
            (".env.encrypted", "  # comment\r\n\t\r\nREMOVED=invalid\r\n"),
        ],
    );

    let result = app(&root)
        .command_args(["env:encrypt", "--readable", "--prune", "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("line 3 can't be decrypted");
    assert!(root.join(".env").exists());
}

#[tokio::test]
async fn updating_writes_a_reordered_file_even_when_every_value_is_unchanged() {
    let (first, second) = (encrypted_value("1"), encrypted_value("2"));

    let (root, result) = update_readable("SECOND=2\nFIRST=1\n", &format!("FIRST={first}\r\nSECOND={second}\r\n")).await;

    result.assert_successful();
    assert_eq!(encrypted_file(&root), format!("SECOND={second}\nFIRST={first}\n"));
}

const KEY_REQUIRED: &str = "the existing encryption key is required to update `.env.encrypted`";

#[tokio::test]
async fn updating_requires_the_existing_key_instead_of_generating_one() {
    let root = TempDir::with_files(
        "env-encrypt-update-no-key",
        &[(".env", "DB_PASSWORD=1"), (".env.encrypted", "existing")],
    );

    let result = app(&root).command("env:encrypt --readable --no-interaction").await;

    result.assert_exit_code(1).assert_error_output_contains(KEY_REQUIRED);
    assert_eq!(encrypted_file(&root), "existing");
}

#[tokio::test]
async fn updating_interactively_asks_only_for_the_existing_key() {
    let baseline = format!("DB_PASSWORD={}\n", encrypted_value("1"));
    let root = TempDir::with_files(
        "env-encrypt-update-ask",
        &[(".env", "DB_PASSWORD=1"), (".env.encrypted", &baseline)],
    );

    let result = app(&root)
        .command("env:encrypt --readable")
        .expects_password("What is the encryption key?", KEY)
        .await;

    result.assert_successful().assert_output_missing(KEY);
    assert_eq!(result.questions(), ["What is the encryption key?"]);
    assert_eq!(encrypted_file(&root), baseline);
}

#[tokio::test]
async fn updating_rejects_an_empty_key_typed_at_the_prompt() {
    let root = TempDir::with_files(
        "env-encrypt-update-empty-prompt",
        &[(".env", "FIRST=1"), (".env.encrypted", "existing")],
    );

    let result = app(&root)
        .command("env:encrypt --readable")
        .expects_password("What is the encryption key?", "")
        .await;

    result.assert_exit_code(1).assert_error_output_contains(KEY_REQUIRED);
    assert_eq!(encrypted_file(&root), "existing");
}

#[tokio::test]
async fn updating_rejects_an_empty_key_option() {
    let root = TempDir::with_files(
        "env-encrypt-update-empty-option",
        &[(".env", "FIRST=1"), (".env.encrypted", "existing")],
    );

    let result = app(&root)
        .command_args(["env:encrypt", "--readable", "--key", "", "--no-interaction"])
        .await;

    result.assert_exit_code(1).assert_error_output_contains(KEY_REQUIRED);
    assert_eq!(encrypted_file(&root), "existing");
}

#[tokio::test]
async fn updating_reports_a_missing_environment_file_before_asking_for_a_key() {
    let root = TempDir::with_files("env-encrypt-update-no-source", &[(".env.encrypted", "existing")]);

    let result = app(&root).command("env:encrypt --readable").await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("environment file `.env` not found");
    assert!(result.questions().is_empty());
    assert_eq!(encrypted_file(&root), "existing");
}

fn blob(contents: &str) -> String {
    encrypted_value(&format!("s:{}:\"{contents}\";", contents.len()))
}

#[tokio::test]
async fn decrypting_writes_the_environment_file_with_the_given_key() {
    let root = TempDir::with_files(
        "env-decrypt",
        &[(".env.encrypted", &blob("APP_NAME=Laravel\nAPP_ENV=local\n"))],
    );

    let result = app(&root).command_args(["env:decrypt", "--key", KEY]).await;

    result
        .assert_successful()
        .assert_error_output_contains("Environment decrypted to `.env`.")
        .assert_output_missing(KEY)
        .assert_error_output_missing(KEY);
    assert_eq!(
        std::fs::read_to_string(root.join(".env")).unwrap(),
        "APP_NAME=Laravel\nAPP_ENV=local\n"
    );
}

#[tokio::test]
async fn decrypting_fails_without_the_encrypted_file() {
    let root = TempDir::new("env-decrypt-missing");

    let result = app(&root).command_args(["env:decrypt", "--key", KEY]).await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("encrypted environment file `.env.encrypted` not found");
    assert!(!root.join(".env").exists());
}

#[tokio::test]
async fn decrypting_keeps_an_existing_environment_file() {
    let root = TempDir::with_files(
        "env-decrypt-existing",
        &[(".env", "existing"), (".env.encrypted", &blob("APP_NAME=Laravel"))],
    );

    let result = app(&root).command_args(["env:decrypt", "--key", KEY]).await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`.env` already exists; pass `--force` to replace it");
    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "existing");
}

#[tokio::test]
async fn decrypting_with_force_replaces_an_existing_environment_file() {
    let root = TempDir::with_files(
        "env-decrypt-force",
        &[(".env", "existing"), (".env.encrypted", &blob("APP_NAME=Laravel"))],
    );

    app(&root)
        .command_args(["env:decrypt", "--force", "--key", KEY])
        .await
        .assert_successful();

    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "APP_NAME=Laravel");
}

#[tokio::test]
async fn decrypting_reads_the_key_from_the_environment() {
    let root = TempDir::with_files("env-decrypt-env-key", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("LARAVEL_ENV_ENCRYPTION_KEY", KEY),
        ]))
        .create();

    app.command("env:decrypt").await.assert_successful();

    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "APP_NAME=Laravel");
}

#[tokio::test]
async fn decrypting_interactively_asks_for_the_key() {
    let root = TempDir::with_files("env-decrypt-ask", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);

    let result = app(&root)
        .command("env:decrypt")
        .expects_password("What is the decryption key?", KEY)
        .await;

    result
        .assert_successful()
        .assert_output_missing(KEY)
        .assert_error_output_missing(KEY);
    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "APP_NAME=Laravel");
}

#[tokio::test]
async fn decrypting_without_a_key_fails_without_interaction() {
    let root = TempDir::with_files("env-decrypt-no-key", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);

    let result = app(&root).command("env:decrypt --no-interaction").await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("a decryption key is required; pass `--key` or set `LARAVEL_ENV_ENCRYPTION_KEY`");
    assert!(!root.join(".env").exists());
}

#[tokio::test]
async fn decrypting_rejects_an_unsupported_cipher() {
    let root = TempDir::with_files("env-decrypt-cipher", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);

    let result = app(&root)
        .command_args(["env:decrypt", "--cipher", "invalid", "--key", KEY])
        .await;

    result
        .assert_exit_code(2)
        .assert_error_output_contains("the cipher `invalid` isn't supported");
    assert!(!root.join(".env").exists());
}

#[tokio::test]
async fn decrypting_rejects_an_invalid_key_without_showing_it() {
    let root = TempDir::with_files("env-decrypt-bad-key", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);

    let result = app(&root)
        .command_args(["env:decrypt", "--cipher", "aes-128-cbc", "--key", "SENTINEL_KEY"])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("the encryption key is 12 bytes, but AES-128-CBC needs 16")
        .assert_error_output_missing("SENTINEL_KEY");
    assert!(!root.join(".env").exists());
}

#[rstest]
#[case::blob(blob("APP_NAME=SENTINEL_SECRET"))]
#[case::readable(format!("APP_NAME={}\n", encrypted_value("SENTINEL_SECRET")))]
#[tokio::test]
async fn decrypting_with_another_key_writes_nothing_and_keeps_the_environment_file(#[case] encrypted: String) {
    let root = TempDir::with_files(
        "env-decrypt-wrong-key",
        &[(".env", "existing"), (".env.encrypted", &encrypted)],
    );

    let result = app(&root)
        .command_args(["env:decrypt", "--force", "--key", &"x".repeat(32)])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("can't be decrypted; check the key and the cipher")
        .assert_error_output_missing("SENTINEL_SECRET");
    assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "existing");
    assert_eq!(files(&root).len(), 2);
}

async fn decrypt(encrypted: &str) -> (TempDir, laravel::testing::TestCommandResult) {
    let root = TempDir::with_files("env-decrypt-format", &[(".env.encrypted", encrypted)]);

    let result = app(&root).command_args(["env:decrypt", "--key", KEY]).await;

    (root, result)
}

fn environment_file(root: &Path) -> String {
    std::fs::read_to_string(root.join(".env")).unwrap()
}

#[tokio::test]
async fn decrypting_detects_a_readable_file() {
    let encrypted = format!(
        "# Comment\nAPP_NAME={}\n\nAPP_ENV={}\nAPP_URL={}\n",
        encrypted_value("Laravel"),
        encrypted_value("local"),
        encrypted_value("\"https://example.com/?a=b\"")
    );

    let (root, result) = decrypt(&encrypted).await;

    result.assert_successful();
    assert_eq!(
        environment_file(&root),
        "APP_NAME=Laravel\nAPP_ENV=local\nAPP_URL=\"https://example.com/?a=b\"\n"
    );
}

#[tokio::test]
async fn decrypting_a_readable_file_keeps_values_that_look_like_base64() {
    let value = "dGhpcyBpcyBiYXNlNjQ=";

    let (root, result) = decrypt(&format!("ENCODED={}\n", encrypted_value(value))).await;

    result.assert_successful();
    assert_eq!(environment_file(&root), format!("ENCODED={value}\n"));
}

#[rstest]
#[case::multiline_values("APP_NAME=Laravel\nPRIVATE_KEY=\"-----BEGIN-----\nabc\n-----END-----\"\nAPP_ENV=local\n")]
#[case::crlf_and_unicode("APP_NAME=\"🦀 中文\"\r\nPASSWORD='p#$%`id`'\r\n")]
#[case::without_a_final_newline("APP_NAME=Laravel")]
#[case::empty("")]
#[tokio::test]
async fn decrypting_a_blob_restores_the_file_byte_for_byte(#[case] contents: &str) {
    let (root, result) = decrypt(&blob(contents)).await;

    result.assert_successful();
    assert_eq!(environment_file(&root), contents);
}

#[rstest]
#[case::newline("\n")]
#[case::crlf("\r\n")]
#[tokio::test]
async fn decrypting_a_blob_that_an_editor_ended_with_a_newline(#[case] ending: &str) {
    let (root, result) = decrypt(&format!("{}{ending}", blob("APP_NAME=Laravel\n"))).await;

    result.assert_successful();
    assert_eq!(environment_file(&root), "APP_NAME=Laravel\n");
}

#[tokio::test]
async fn decrypting_a_readable_file_with_a_tampered_line_writes_nothing() {
    let tampered = encrypted_value("x").replacen('e', "f", 1);
    let encrypted = format!("FIRST={}\nSECOND={tampered}\n", encrypted_value("SENTINEL_SECRET"));

    let (root, result) = decrypt(&encrypted).await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`.env.encrypted`: line 2 can't be decrypted; check the key and the cipher")
        .assert_error_output_missing("SENTINEL_SECRET");
    assert!(!root.join(".env").exists());
}

#[rstest]
#[case::a_merge_conflict_marker("<<<<<<< HEAD".to_owned())]
#[case::a_truncated_line("TRUNCATED".to_owned())]
#[tokio::test]
async fn decrypting_refuses_a_readable_line_that_isnt_an_entry(#[case] line: String) {
    let encrypted = format!(
        "FIRST={}\n{line}\nLAST={}\n",
        encrypted_value("SENTINEL_SECRET"),
        encrypted_value("x")
    );

    let (root, result) = decrypt(&encrypted).await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`.env.encrypted`: line 2 isn't a `NAME=payload` entry")
        .assert_error_output_missing("SENTINEL_SECRET");
    assert!(!root.join(".env").exists());
}

// Other tools write an entry with an empty name for a value line that starts with `=`.
#[tokio::test]
async fn decrypting_reads_a_readable_file_line_by_line() {
    let encrypted = format!(
        "\"QUOTED={}\n={}\nNEXT={}\n",
        encrypted_value("a"),
        encrypted_value("=b"),
        encrypted_value("c")
    );

    let (root, result) = decrypt(&encrypted).await;

    result.assert_successful();
    assert_eq!(environment_file(&root), "\"QUOTED=a\n==b\nNEXT=c\n");
}

#[tokio::test]
async fn updating_keeps_working_when_the_readable_file_holds_an_empty_name() {
    let baseline = format!("={}\nDB_PASSWORD={}\n", encrypted_value("=b"), encrypted_value("1"));

    let (root, result) = update_readable("DB_PASSWORD=1\n", &baseline).await;

    result.assert_successful();
    assert_eq!(
        readable_entries(&encrypted_file(&root)),
        [("DB_PASSWORD".to_owned(), "1".to_owned())]
    );
}

#[tokio::test]
async fn decrypting_an_environment_reads_its_own_encrypted_file() {
    let root = TempDir::with_files(
        "env-decrypt-env",
        &[
            (".env.encrypted", &blob("APP_NAME=Local")),
            (".env.production.encrypted", &blob("APP_NAME=Production")),
        ],
    );

    let result = app(&root)
        .command_args(["env:decrypt", "--env", "production", "--key", KEY])
        .await;

    result
        .assert_successful()
        .assert_error_output_contains("Environment decrypted to `.env.production`.");
    assert_eq!(
        std::fs::read_to_string(root.join(".env.production")).unwrap(),
        "APP_NAME=Production"
    );
    assert!(!root.join(".env").exists());
}

#[rstest]
#[case::filename(&["--filename", ".env.local"], ".env.local")]
#[case::path(&["--path", "deploy"], "deploy/.env")]
#[case::path_and_filename(&["--path", "deploy", "--filename", ".env.local"], "deploy/.env.local")]
#[tokio::test]
async fn decrypting_writes_where_the_options_say(#[case] options: &[&str], #[case] written: &str) {
    let root = TempDir::with_files("env-decrypt-target", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);
    std::fs::create_dir(root.join("deploy")).unwrap();

    let mut arguments = vec!["env:decrypt", "--key", KEY];
    arguments.extend_from_slice(options);
    app(&root).command_args(arguments).await.assert_successful();

    assert_eq!(std::fs::read_to_string(root.join(written)).unwrap(), "APP_NAME=Laravel");
    assert!(!root.join(".env").exists() || written == ".env");
}

#[rstest]
#[case::encrypted_name(".env.encrypted", "`--filename` can't end with `.encrypted`")]
#[case::other_encrypted_name("backup.encrypted", "`--filename` can't end with `.encrypted`")]
#[case::parent_directory("../.env", "`--filename` must be a plain file name, such as `.env.local`")]
#[case::nested("nested/.env", "`--filename` must be a plain file name, such as `.env.local`")]
#[case::absolute("/tmp/.env", "`--filename` must be a plain file name, such as `.env.local`")]
#[case::dots("..", "`--filename` must be a plain file name, such as `.env.local`")]
#[case::current_directory(".", "`--filename` must be a plain file name, such as `.env.local`")]
#[case::terminal_escape("\u{1b}[2J.env", "`--filename` must be a plain file name, such as `.env.local`")]
#[case::empty("", "`--filename` must be a plain file name, such as `.env.local`")]
#[tokio::test]
async fn decrypting_accepts_only_a_plain_file_name(#[case] filename: &str, #[case] error: &str) {
    let root = TempDir::new("env-decrypt-filename");
    root.write("app/.env.encrypted", &blob("APP_NAME=Laravel"));
    let app_root = root.join("app");
    let before = files(&root);

    let result = app(&app_root)
        .command_args(["env:decrypt", "--force", "--filename", filename, "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains(error)
        .assert_error_output_missing("\u{1b}[2J");
    assert_eq!(files(&root), before);
}

#[rstest]
#[case::parent_directory("../production")]
#[case::only_a_dot(".")]
#[tokio::test]
async fn decrypting_accepts_only_a_plain_environment_name(#[case] env: &str) {
    let root = TempDir::with_files("env-decrypt-env-name", &[(".env.encrypted", &blob("APP_NAME=Laravel"))]);

    let result = app(&root)
        .command_args(["env:decrypt", "--env", env, "--key", KEY])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`--env` must be a plain environment name, such as `production`");
}

#[cfg(unix)]
#[tokio::test]
async fn a_decrypted_environment_file_is_readable_only_by_its_owner() {
    use std::os::unix::fs::PermissionsExt as _;

    let (root, result) = decrypt(&blob("APP_NAME=Laravel")).await;

    result.assert_successful();
    let mode = std::fs::metadata(root.join(".env")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[tokio::test]
async fn decrypting_over_an_environment_file_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = TempDir::with_files(
        "env-decrypt-mode",
        &[(".env", "existing"), (".env.encrypted", &blob("APP_NAME=Laravel"))],
    );
    std::fs::set_permissions(root.join(".env"), std::fs::Permissions::from_mode(0o640)).unwrap();

    app(&root)
        .command_args(["env:decrypt", "--force", "--key", KEY])
        .await
        .assert_successful();

    let mode = std::fs::metadata(root.join(".env")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
    assert_eq!(environment_file(&root), "APP_NAME=Laravel");
}

#[cfg(unix)]
#[tokio::test]
async fn decrypting_replaces_a_symbolic_link_instead_of_writing_through_it() {
    let root = TempDir::with_files(
        "env-decrypt-symlink",
        &[
            (".env.encrypted", &blob("APP_NAME=SENTINEL_SECRET")),
            ("victim", "untouched"),
        ],
    );
    std::os::unix::fs::symlink(root.join("victim"), root.join(".env")).unwrap();

    app(&root)
        .command_args(["env:decrypt", "--force", "--key", KEY])
        .await
        .assert_successful();

    assert_eq!(std::fs::read_to_string(root.join("victim")).unwrap(), "untouched");
    assert!(!root.join(".env").is_symlink());
}

const HOSTILE_ENV: &str = "\u{feff}#!/usr/bin/env bash\r\nAPP_NAME=\"🦀 Laravel\"\r\n# comment\nPASSWORD='p#$%`id`$(whoami);|&<>'\rDSN=mysql://u:p@h/db?a=b&c==d\nPRIVATE_KEY=\"-----BEGIN-----\nabc\\\"def\n-----END-----\"\nREF=${APP_NAME}\nEMPTY=\nDUP=1\nDUP=2\n";

#[rstest]
#[tokio::test]
async fn blob_encryption_round_trips_byte_for_byte(
    #[values("aes-128-cbc", "aes-256-cbc", "aes-128-gcm", "aes-256-gcm")] cipher: &str,
) {
    let root = TempDir::with_files("env-round-trip", &[(".env", HOSTILE_ENV)]);
    let app = app(&root);

    let encrypted = app
        .command_args(["env:encrypt", "--cipher", cipher, "--prune", "--no-interaction"])
        .await;
    encrypted.assert_successful();
    let key = displayed_key(encrypted.output()).to_owned();
    app.command_args(["env:decrypt", "--cipher", cipher, "--key", &key])
        .await
        .assert_successful();

    assert_eq!(environment_file(&root), HOSTILE_ENV);
}

#[rstest]
#[tokio::test]
async fn readable_encryption_round_trips_every_entry(
    #[values("aes-128-cbc", "aes-256-cbc", "aes-128-gcm", "aes-256-gcm")] cipher: &str,
) {
    // A lone `\r` after a closing quote makes the file invalid, so this one keeps it inside a value.
    let env = format!("{}LONE_CR=a\rb\n", HOSTILE_ENV.replace("'\rDSN", "'\r\nDSN"));
    let root = TempDir::with_files("env-round-trip-readable", &[(".env", &env)]);
    let app = app(&root);

    let encrypted = app
        .command_args([
            "env:encrypt",
            "--readable",
            "--cipher",
            cipher,
            "--prune",
            "--no-interaction",
        ])
        .await;
    encrypted.assert_successful();
    let key = displayed_key(encrypted.output()).to_owned();
    app.command_args(["env:decrypt", "--cipher", cipher, "--key", &key])
        .await
        .assert_successful();

    assert_eq!(
        environment_file(&root),
        "APP_NAME=\"🦀 Laravel\"\nPASSWORD='p#$%`id`$(whoami);|&<>'\nDSN=mysql://u:p@h/db?a=b&c==d\n\
         PRIVATE_KEY=\"-----BEGIN-----\nabc\\\"def\n-----END-----\"\nREF=${APP_NAME}\nEMPTY=\nDUP=1\nDUP=2\n\
         LONE_CR=a\rb\n"
    );
}

#[tokio::test]
async fn a_raw_key_and_its_base64_form_are_the_same_key() {
    let root = TempDir::with_files("env-key-forms", &[(".env", "APP_NAME=Laravel")]);
    let app = app(&root);

    app.command_args(["env:encrypt", "--prune", "--key", KEY])
        .await
        .assert_successful();
    app.command_args([
        "env:decrypt",
        "--key",
        "base64:QU52VmJQYkUwdFdNSHBVeVNoNmxpWTRXYUNtQVlLWFA=",
    ])
    .await
    .assert_successful();

    assert_eq!(environment_file(&root), "APP_NAME=Laravel");
}

#[tokio::test]
async fn both_commands_are_listed_with_their_help() {
    let root = TempDir::new("env-help");
    let app = app(&root);

    app.command("list")
        .await
        .assert_output_contains("env:encrypt")
        .assert_output_contains("Encrypt an environment file")
        .assert_output_contains("env:decrypt")
        .assert_output_contains("Decrypt an environment file");
    app.command("help env:encrypt")
        .await
        .assert_output_contains("--readable")
        .assert_output_contains("--prune");
    app.command("help env:decrypt")
        .await
        .assert_output_contains("--filename")
        .assert_output_contains("LARAVEL_ENV_ENCRYPTION_KEY");
}

/// Readable files authenticate each value, not its name, so a line's name can be changed without
/// the key. This test records that known limit of the format.
#[tokio::test]
async fn readable_names_are_not_authenticated() {
    let (debug, url) = (encrypted_value("false"), encrypted_value("https://example.com"));

    let (root, result) = decrypt(&format!("APP_DEBUG={url}\nAPP_URL={debug}\n")).await;

    result.assert_successful();
    assert_eq!(
        environment_file(&root),
        "APP_DEBUG=https://example.com\nAPP_URL=false\n"
    );
}

#[rstest]
#[case::length_too_long(r#"s:99:"APP_NAME=Laravel";"#)]
#[case::length_too_short(r#"s:3:"APP_NAME=Laravel";"#)]
#[case::length_in_characters(r#"s:2:"éé";"#)]
#[case::signed_length(r#"s:+16:"APP_NAME=Laravel";"#)]
#[case::empty_length(r#"s::"";"#)]
#[case::without_the_closing_quote(r#"s:16:"APP_NAME=Laravel;"#)]
#[case::without_the_semicolon(r#"s:16:"APP_NAME=Laravel""#)]
#[case::another_type("i:42;")]
#[case::json(r#""APP_NAME=Laravel""#)]
#[tokio::test]
async fn decrypting_rejects_a_blob_that_isnt_one_serialized_string(#[case] serialized: &str) {
    let (root, result) = decrypt(&encrypted_value(serialized)).await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains("`.env.encrypted` can't be decrypted");
    assert!(!root.join(".env").exists());
}

#[tokio::test]
async fn a_serialized_length_counts_bytes() {
    let (root, result) = decrypt(&encrypted_value(r#"s:4:"éé";"#)).await;

    result.assert_successful();
    assert_eq!(environment_file(&root), "éé");
}

fn files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

#[tokio::test]
async fn encrypting_rejects_an_unsupported_cipher() {
    let root = TempDir::with_files("env-encrypt-cipher", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root).command("env:encrypt --cipher invalid").await;

    result
        .assert_exit_code(2)
        .assert_error_output_contains("the cipher `invalid` isn't supported");
    assert!(!root.join(".env.encrypted").exists());
}

#[rstest]
#[case::too_short(
    "aes-128-cbc",
    "SENTINEL_KEY",
    "the encryption key is 12 bytes, but AES-128-CBC needs 16"
)]
#[case::not_base64("aes-256-cbc", "base64:SENTINEL_KEY!", "the encryption key isn't valid base64")]
#[tokio::test]
async fn encrypting_rejects_an_invalid_key_without_showing_it(
    #[case] cipher: &str,
    #[case] key: &str,
    #[case] error: &str,
) {
    let root = TempDir::with_files("env-encrypt-bad-key", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root)
        .command_args(["env:encrypt", "--cipher", cipher, "--key", key])
        .await;

    result
        .assert_exit_code(1)
        .assert_error_output_contains(error)
        .assert_error_output_missing("SENTINEL_KEY")
        .assert_error_output_missing("key:generate")
        .assert_output_missing("SENTINEL_KEY");
    assert!(!root.join(".env.encrypted").exists());
}

#[rstest]
#[case::raw(KEY)]
#[case::base64("base64:QU52VmJQYkUwdFdNSHBVeVNoNmxpWTRXYUNtQVlLWFA=")]
#[tokio::test]
async fn encrypting_with_a_given_key_uses_it_without_showing_it(#[case] key: &str) {
    let root = TempDir::with_files("env-encrypt-key", &[(".env", "APP_NAME=Laravel")]);

    let result = app(&root).command_args(["env:encrypt", "--key", key]).await;

    result
        .assert_successful()
        .assert_output_missing(key)
        .assert_error_output_missing(key)
        .assert_output_missing(KEY)
        .assert_error_output_missing(KEY);
    let encrypter = Encrypter::new(KEY, Cipher::Aes256Cbc).unwrap();
    let encrypted = std::fs::read_to_string(root.join(".env.encrypted")).unwrap();
    assert_eq!(
        encrypter.decrypt_string(&encrypted).unwrap(),
        r#"s:16:"APP_NAME=Laravel";"#
    );
}
