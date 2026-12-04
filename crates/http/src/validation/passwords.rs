use std::sync::LazyLock;
use std::time::Duration;

use bytes::BytesMut;
use futures_util::StreamExt;
use regex::Regex;
use sha1::{Digest, Sha1};

use super::Field;
use super::messages::Message;
use crate::hash::Password;
use crate::http::client::Client;

const PWNED_PASSWORDS_ENDPOINT: &str = "https://api.pwnedpasswords.com/range";
const PWNED_PASSWORDS_RESPONSE_LIMIT: usize = 128 * 1024;
const PWNED_PASSWORDS_TIMEOUT: Duration = Duration::from_secs(10);

static PWNED_PASSWORDS: LazyLock<Client> = LazyLock::new(Client::for_provider);

/// Whether the field holds the logged-in user's password. Guests and users without a password fail.
pub(super) async fn current_password(field: &Field<'_>) -> crate::Result<Option<Message>> {
    let request = field.request("current_password")?;
    let failed = Some(Message::rule("current_password"));
    let Some(password) = field.decoded.as_str() else {
        return Ok(failed);
    };

    let matches = crate::http::identity::check_password(request, &Password::from(password)).await?;

    Ok(if matches { None } else { failed })
}

/// What a new password must contain, such as at least 8 characters with a number.
///
/// The `password` validation rule checks a field against the application's defaults. Register a
/// `PasswordRule` in your services to choose them. Without one, a password needs at least 8
/// characters:
///
/// ```
/// use laravel::Application;
/// use laravel::validation::PasswordRule;
///
/// let app = Application::configure()
///     .with_services(|app| {
///         app.instance(PasswordRule::min(8).letters().mixed_case().numbers());
///     });
/// ```
///
/// A password that misses several requirements gets a message for each one, as in Laravel Classic.
/// To use other requirements for one field, pass them to the rule, as in
/// `#[validate(password(min = 12, symbols, uncompromised))]`, or convert a `PasswordRule` into a
/// [`Rule`](super::Rule) with `Rule::from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasswordRule {
    min: usize,
    max: Option<usize>,
    letters: bool,
    mixed_case: bool,
    numbers: bool,
    symbols: bool,
    compromised_threshold: Option<u64>,
}

/// At least 8 characters, Laravel Classic's default.
impl Default for PasswordRule {
    fn default() -> Self {
        Self::min(8)
    }
}

impl PasswordRule {
    /// Requires at least `min` characters, and at least one.
    #[must_use]
    pub const fn min(min: usize) -> Self {
        Self {
            min: if min == 0 { 1 } else { min },
            max: None,
            letters: false,
            mixed_case: false,
            numbers: false,
            symbols: false,
            compromised_threshold: None,
        }
    }

    /// Allows at most `max` characters.
    #[must_use]
    pub const fn max(mut self, max: usize) -> Self {
        self.max = Some(max);
        self
    }

    /// Requires at least one letter.
    #[must_use]
    pub const fn letters(mut self) -> Self {
        self.letters = true;
        self
    }

    /// Requires at least one uppercase and one lowercase letter.
    #[must_use]
    pub const fn mixed_case(mut self) -> Self {
        self.mixed_case = true;
        self
    }

    /// Requires at least one number.
    #[must_use]
    pub const fn numbers(mut self) -> Self {
        self.numbers = true;
        self
    }

    /// Requires at least one symbol, such as punctuation or a space.
    #[must_use]
    pub const fn symbols(mut self) -> Self {
        self.symbols = true;
        self
    }

    /// Requires a password that has not appeared in a public data leak.
    ///
    /// Laravel sends only the first five characters of the password's SHA-1 hash to Have I Been
    /// Pwned, then compares the returned suffixes locally. SHA-1 is used only because the Pwned
    /// Passwords protocol requires it, never for password storage.
    #[must_use]
    pub const fn uncompromised(mut self) -> Self {
        self.compromised_threshold = Some(0);
        self
    }

    /// Requires a password that has appeared no more than `threshold` times in public data leaks.
    ///
    /// A count equal to the threshold passes, matching Laravel Classic. A greater count fails.
    #[must_use]
    pub const fn uncompromised_with_threshold(mut self, threshold: u64) -> Self {
        self.compromised_threshold = Some(threshold);
        self
    }

    /// Replaces the message this rule reports when a password misses any requirement.
    #[must_use]
    pub fn message(self, message: impl Into<String>) -> super::Rule {
        super::Rule::from(self).message(message)
    }

    /// The message of each requirement the field's value misses, in Laravel Classic's order.
    async fn failures(&self, field: &Field<'_>) -> crate::Result<Vec<Message>> {
        // Laravel Classic's patterns, where `.` stops at a line break...
        static MIXED_CASE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(\p{Ll}+.*\p{Lu})|(\p{Lu}+.*\p{Ll})").expect("valid pattern"));
        static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\pL").expect("valid pattern"));
        static SYMBOLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Z}|\p{S}|\p{P}").expect("valid pattern"));
        static NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\pN").expect("valid pattern"));

        let Some(password) = field.decoded.as_str() else {
            return Ok(vec![Message::rule("string").implied_by_type()]);
        };
        let length = password.chars().count();
        let mut failures = Vec::new();
        if length < self.min {
            failures.push(Message::rule("min_length").with("min", self.min.to_string()));
        }
        if let Some(max) = self.max.filter(|max| length > *max) {
            failures.push(Message::rule("max_length").with("max", max.to_string()));
        }
        let patterns = [
            (self.mixed_case, &MIXED_CASE, "password_mixed_case"),
            (self.letters, &LETTERS, "password_letters"),
            (self.symbols, &SYMBOLS, "password_symbols"),
            (self.numbers, &NUMBERS, "password_numbers"),
        ];
        for (required, pattern, rule) in patterns {
            if required && !pattern.is_match(password) {
                failures.push(Message::rule(rule));
            }
        }
        if !failures.is_empty() {
            return Ok(failures);
        }
        if let Some(threshold) = self.compromised_threshold
            && !is_uncompromised(password, threshold).await?
        {
            failures.push(Message::rule("password_uncompromised"));
        }
        Ok(failures)
    }
}

async fn is_uncompromised(password: &str, threshold: u64) -> crate::Result<bool> {
    if crate::context::Context::current().is_none() {
        return Err(crate::error::fail(
            "uncompromised password validation needs an application context",
        ));
    }

    let hash = hex::encode_upper(Sha1::digest(password.as_bytes()));
    let (prefix, suffix) = hash.split_at(5);
    let body = tokio::time::timeout(PWNED_PASSWORDS_TIMEOUT, pwned_passwords_response(prefix))
        .await
        .map_err(|_| crate::error::fail("the compromised password service timed out"))??;

    parse_pwned_passwords(&body, suffix, threshold)
}

async fn pwned_passwords_response(prefix: &str) -> crate::Result<BytesMut> {
    let response = PWNED_PASSWORDS
        .get(format!("{PWNED_PASSWORDS_ENDPOINT}/{prefix}"))
        .header("Add-Padding", "true")
        .sensitive_url()
        .timeout(PWNED_PASSWORDS_TIMEOUT)
        .stream()
        .await
        .map_err(unavailable)?;
    if !response.successful() {
        return Err(crate::error::fail(format!(
            "the compromised password service returned HTTP {}",
            response.status().as_u16()
        )));
    }

    let mut body = BytesMut::new();
    let mut chunks = response.chunks();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(unavailable)?;
        if body.len().saturating_add(chunk.len()) > PWNED_PASSWORDS_RESPONSE_LIMIT {
            return Err(crate::error::fail(
                "the compromised password service returned an oversized response",
            ));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

fn parse_pwned_passwords(body: &[u8], suffix: &str, threshold: u64) -> crate::Result<bool> {
    let body = std::str::from_utf8(body)
        .map_err(|_| crate::error::fail("the compromised password service returned malformed data"))?;
    let mut entries = 0;
    let mut compromised = false;
    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            return Err(crate::error::fail(
                "the compromised password service returned malformed data",
            ));
        }
        let Some((candidate, count)) = line.split_once(':') else {
            return Err(crate::error::fail(
                "the compromised password service returned malformed data",
            ));
        };
        if candidate.len() != 35 || !candidate.bytes().all(|byte| byte.is_ascii_hexdigit()) || count.contains(':') {
            return Err(crate::error::fail(
                "the compromised password service returned malformed data",
            ));
        }
        if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(crate::error::fail(
                "the compromised password service returned malformed data",
            ));
        }
        let count: u64 = count
            .parse()
            .map_err(|_| crate::error::fail("the compromised password service returned malformed data"))?;
        entries += 1;
        compromised |= candidate.eq_ignore_ascii_case(suffix) && count > threshold;
    }
    if entries == 0 {
        return Err(crate::error::fail(
            "the compromised password service returned malformed data",
        ));
    }

    Ok(!compromised)
}

fn unavailable(error: crate::http::client::Error) -> crate::Error {
    use crate::error::ErrorInternals as _;

    crate::Error::wrap(error, "the compromised password service is unavailable")
}

/// The messages of each requirement the field's value misses: `rule`'s, or the application's
/// [`PasswordRule`] for `None`.
pub(super) async fn strength(field: &Field<'_>, rule: Option<PasswordRule>) -> crate::Result<Vec<Message>> {
    let rule = match rule {
        Some(rule) => rule,
        // `Rules::validate` may run outside an application, where only the default applies...
        None if crate::context::Context::current().is_none() => PasswordRule::default(),
        None => *crate::resolve::<PasswordRule>().await?,
    };
    rule.failures(field).await
}
