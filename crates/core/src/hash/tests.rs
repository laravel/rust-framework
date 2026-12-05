use super::*;

// From PHP 8.2's `password_hash` at cost 4, and its `crypt`, which gives `$2b$` and `$2a$` the same hash...
const PHP_2Y: &str = "$2y$04$a00sXhTyLarJluVqJv6oIe39zZcRUDrmRAo3aeIuOn4SVlee0IjP2";
const PHP_2B: &str = "$2b$04$abcdefghijklmnopqrstuuq8DwlpszTVmH1ckl/VPV38Vwtq3col2";
const PHP_LONG: &str = "$2y$04$3TvZ7w7aj8oYRam51lfLJuIPRKDdK87PweCFSEONM2VjNL9cLDrB.";
// Standard PHC vector (matching PHP's `password_hash('secret', PASSWORD_ARGON2ID, ['memory_cost' => 65536, 'time_cost' => 4, 'threads' => 1])`),
// independently generated with OpenSSL's Argon2id implementation.
const PHP_ARGON2ID: &str =
    "$argon2id$v=19$m=65536,t=4,p=1$MDEyMzQ1Njc4OWFiY2RlZg$Bz3bZTnhBn2YNx9lXZ3uwg5ea4IXJrTfFrtuaVQ7yFw";

#[tokio::test]
async fn hashes_from_php_verify() {
    let php_2a = PHP_2B.replacen("$2b$", "$2a$", 1);

    for hash in [PHP_2Y, PHP_2B, &php_2a] {
        assert!(check("secret-password", hash).await, "{hash}");
        assert!(!check("secret-passwore", hash).await, "{hash}");
    }
}

#[tokio::test]
async fn long_passwords_are_checked_by_their_first_72_bytes() {
    let first_72 = "a".repeat(72);

    assert!(check(&format!("{first_72}TAIL-ONE"), PHP_LONG).await);
    assert!(check(&format!("{first_72}OTHER"), PHP_LONG).await);
    assert!(!check(&"a".repeat(71), PHP_LONG).await);
}

#[tokio::test]
async fn argon2id_hashes_verify_full_password_including_past_72_bytes() {
    let params = Argon2Params::new(64, 1, 1, None).unwrap();
    let long_password = format!("{}TAIL-ONE", "a".repeat(72));
    let hash = hash_argon2id(&long_password, params).unwrap();

    assert!(hash.starts_with("$argon2id$v=19$m=64,t=1,p=1$"), "{hash}");
    assert!(check(&long_password, &hash).await);
    assert!(!check(&format!("{}TAIL-TWO", "a".repeat(72)), &hash).await);
    assert!(!check(&"a".repeat(72), &hash).await);
}

#[tokio::test]
async fn empty_malformed_and_other_hashes_never_match() {
    let truncated = &PHP_2Y[..59];
    let other_algorithm = "$scrypt$ln=16,r=8,p=1$c29tZXNhbHQ$RdescudvJCsgt3ub+b+dWRWJTmaaJObG";
    let argon2i = Argon2::new(
        Algorithm::Argon2i,
        Argon2Version::V0x13,
        Argon2Params::new(64, 1, 1, None).unwrap(),
    )
    .hash_password(b"secret-password")
    .unwrap()
    .to_string();
    let argon2d = Argon2::new(
        Algorithm::Argon2d,
        Argon2Version::V0x13,
        Argon2Params::new(64, 1, 1, None).unwrap(),
    )
    .hash_password(b"secret-password")
    .unwrap()
    .to_string();
    let malformed_argon2 = "$argon2id$v=19$m=64,t=1,p=1$not-valid-base64!!!$also-invalid";
    let truncated_argon2 = "$argon2id$v=19$m=64,t=1,p=1";
    let bad_argon2_params = "$argon2id$v=19$m=0,t=0,p=0$c29tZXNhbHQ$RdescudvJCsgt3ub+b+dWRWJTmaaJObG";
    let buggy_variant = PHP_2B.replacen("$2b$", "$2x$", 1);
    let bad_cost = PHP_2Y.replacen("$04$", "$99$", 1);

    for hash in [
        "",
        "secret-password",
        truncated,
        other_algorithm,
        &argon2i,
        &argon2d,
        malformed_argon2,
        truncated_argon2,
        bad_argon2_params,
        &buggy_variant,
        &bad_cost,
    ] {
        assert!(!check("secret-password", hash).await, "{hash} matched");
    }
}

#[test]
fn argon2id_matches_checks_version_params_and_completeness() {
    let expected = Argon {
        memory: 64,
        time: 1,
        threads: 1,
    };
    let params = Argon2Params::new(64, 1, 1, None).unwrap();
    let valid = hash_argon2id("secret-password", params.clone()).unwrap();
    let old_version = Argon2::new(Algorithm::Argon2id, Argon2Version::V0x10, params)
        .hash_password(b"secret-password")
        .unwrap()
        .to_string();
    let short_output = Argon2::new(
        Algorithm::Argon2id,
        Argon2Version::V0x13,
        Argon2Params::new(64, 1, 1, Some(16)).unwrap(),
    )
    .hash_password(b"secret-password")
    .unwrap()
    .to_string();

    assert!(argon2id_matches(&valid, expected));
    assert!(argon2id_matches(PHP_ARGON2ID, Argon::default()));
    assert!(!argon2id_matches(&old_version, expected));
    assert!(!argon2id_matches(&short_output, expected));
    assert!(!argon2id_matches("$argon2id$v=19$m=64,t=1,p=1", expected));
    assert!(!argon2id_matches(PHP_2Y, expected));
}

#[tokio::test]
async fn php_compatible_argon2id_hash_verifies() {
    assert!(check("secret", PHP_ARGON2ID).await);
    assert!(!check("wrong", PHP_ARGON2ID).await);
}
