//! The `mail` configuration section, which holds the named mailers, the default sender, and the
//! queue that delivers queued email.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use super::app::App;
use super::env::EnvInternals as _;
use super::queue::AwsCredentials;
use super::{DriverSettings, Env, UnknownValue};
use crate::mail::address::Address;
use crate::time::ExactDuration;

/// The default sender and the named mailers, each using a transport.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `MAIL_MAILER` | `log` |
/// | `from` | `MAIL_FROM_ADDRESS`, `MAIL_FROM_NAME` | `hello@example.com`, with the application's name |
/// | `queue_connection` | `MAIL_QUEUE_CONNECTION` | The default queue connection |
/// | `queue` | `MAIL_QUEUE` | The connection's default queue |
/// | `logo` | `MAIL_LOGO_URL` | None, so the header shows the application's name |
/// | `mailers` | | `resend`, `ses`, `smtp`, `log`, and a `failover` mailer that tries `resend`, then `ses` |
///
/// The `resend` mailer reads `RESEND_API_KEY`. The `ses` mailer reads the AWS variables that
/// [`Ses::from_env`] lists. The `smtp` mailer reads the SMTP variables that [`Smtp::from_env`]
/// lists. Reading the configuration doesn't contact any provider. The default mailer, and every
/// mailer that a failover mailer names, must exist when the application starts. A missing Resend
/// key fails when you send an email, not at startup.
///
/// ```
/// use laravel::config::mail::{Mail, MailerConfig, Resend};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn mail(env: &Env) -> Mail {
///     let mut mail = Mail::from_env(env);
///
///     mail.add_mailer("marketing", Resend::new("re_marketing_key"));
///
///     mail
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Mail {
    /// The name of the mailer that `laravel::mail` uses when a send doesn't name one.
    pub default: String,
    /// The sender of every email that doesn't set its own sender.
    pub from: Address,
    /// The queue connection for queued email, or `None` for the default queue connection.
    pub queue_connection: Option<String>,
    /// The queue for queued email, or `None` for the queue connection's default queue.
    pub queue: Option<String>,
    /// The URL of the image that the `laravel::mail.message` view shows in its header, or `None`
    /// to show the application's name. Mail clients load the image from the URL, so the URL must
    /// be public.
    pub logo: Option<String>,
    /// The mailers, keyed by name.
    pub mailers: BTreeMap<String, MailerConfig>,
}

impl Default for Mail {
    fn default() -> Self {
        let mut mail = Self {
            default: "log".into(),
            from: Address::new("hello@example.com").with_name(App::default().name),
            queue_connection: None,
            queue: None,
            logo: None,
            mailers: BTreeMap::new(),
        };
        mail.add_mailer("resend", Resend::new(""))
            .add_mailer("ses", Ses::new())
            .add_mailer("smtp", Smtp::new())
            .add_mailer("log", MailerConfig::Log)
            .add_mailer("failover", MailerConfig::failover(["resend", "ses"]));

        mail
    }
}

impl Mail {
    /// Reads the section from the environment, starting from its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mail = Self::default();
        let address = env
            .get::<String>("MAIL_FROM_ADDRESS")
            .unwrap_or_else(|| mail.from.email().to_owned());
        let name = env
            .get::<String>("MAIL_FROM_NAME")
            .or_else(|| env.get("APP_NAME"))
            .unwrap_or_else(|| App::default().name);

        let mut mail = Self {
            default: env.get("MAIL_MAILER").unwrap_or(mail.default),
            from: Address::new(address).with_name(name),
            queue_connection: env.get("MAIL_QUEUE_CONNECTION"),
            queue: env.get("MAIL_QUEUE"),
            logo: env.get("MAIL_LOGO_URL"),
            ..mail
        };
        mail.add_mailer("resend", Resend::from_env(env))
            .add_mailer("ses", Ses::from_env(env))
            .add_mailer("smtp", Smtp::from_env(env));

        mail
    }

    /// Adds a named mailer, replacing any mailer with the same name.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig, Resend};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("transactional", Resend::new("re_key"));
    /// mail.add_mailer("postmark", MailerConfig::custom("postmark"));
    /// ```
    pub fn add_mailer(&mut self, name: impl Into<String>, mailer: impl Into<MailerConfig>) -> &mut Self {
        self.mailers.insert(name.into(), mailer.into());

        self
    }
}

/// How a named mailer sends email.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum MailerConfig {
    /// Sends email through Resend's HTTP API.
    Resend(Resend),
    /// Sends email through Amazon SES. Needs the `ses` feature.
    Ses(Ses),
    /// Sends email over SMTP. Needs the `smtp` feature.
    Smtp(Smtp),
    /// Writes email to the application's log, and sends nothing.
    Log,
    /// Sends email through the first of several other mailers that works. To learn more, read
    /// [`MailerConfig::failover`].
    Failover(FailoverMailer),
    /// Sends email through a transport that the application or a package registers by name. To
    /// learn more, read [`MailerConfig::custom`].
    Custom(CustomMailer),
}

impl MailerConfig {
    /// Returns a mailer that uses a transport registered with
    /// [`Drivers::extend`](crate::mail::Drivers::extend).
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("postmark", MailerConfig::custom("postmark"));
    /// ```
    pub fn custom(driver: impl Into<String>) -> CustomMailer {
        CustomMailer {
            driver: driver.into(),
            settings: None,
        }
    }

    /// Returns a mailer that tries the named mailers in order, and stops at the first mailer that
    /// sends the email.
    ///
    /// When a mailer returns an error, the failover mailer logs a warning with that mailer's name
    /// and the error, and tries the next mailer. If every mailer fails, it returns the last error.
    /// If a provider accepts an email and then times out, the next mailer sends the same email
    /// again.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("resilient", MailerConfig::failover(["resend", "ses"]));
    /// ```
    pub fn failover(mailers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Failover(FailoverMailer {
            mailers: mailers.into_iter().map(Into::into).collect(),
        })
    }

    /// Returns the name of the transport that sends the mailer's email.
    #[must_use]
    pub fn driver(&self) -> &str {
        match self {
            Self::Resend(_) => "resend",
            Self::Ses(_) => "ses",
            Self::Smtp(_) => "smtp",
            Self::Log => "log",
            Self::Failover(_) => "failover",
            Self::Custom(mailer) => &mailer.driver,
        }
    }
}

/// A mailer that sends email through Resend's HTTP API, with the `resend` transport.
///
/// Each request sends the email's ID as its `Idempotency-Key`, so a retry after a timeout doesn't
/// send the email twice. When an email has no `text` body, Resend generates one from the HTML.
///
/// ```
/// use laravel::config::mail::Resend;
///
/// let resend = Resend::new("re_123");
/// ```
#[derive(Clone)]
pub struct Resend {
    /// The API key. The `Debug` output never includes it.
    pub key: String,
    /// The API's origin. The default is `https://api.resend.com`. Change it for a test server or
    /// a proxy.
    pub endpoint: String,
    /// How long one request may take. The default is ten seconds.
    pub timeout: ExactDuration,
}

impl Resend {
    /// Returns a mailer that uses the given API key, the endpoint `https://api.resend.com`, and a
    /// ten-second timeout.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            endpoint: "https://api.resend.com".into(),
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }

    /// Returns a mailer that uses the key in `RESEND_API_KEY`, or an empty key when the variable
    /// isn't set. Sending with an empty key fails.
    pub fn from_env(env: &Env) -> Self {
        Self::new(env.get::<String>("RESEND_API_KEY").unwrap_or_default())
    }

    /// Sends requests to another origin, such as a proxy.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

impl fmt::Debug for Resend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resend")
            .field("key", &"[redacted]")
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl From<Resend> for MailerConfig {
    fn from(mailer: Resend) -> Self {
        Self::Resend(mailer)
    }
}

/// A mailer that sends email through Amazon SES, with the `ses` transport. Needs the `ses`
/// feature.
///
/// The mailer passes attachments, inline images, and custom headers to SES, and turns tags into
/// SES message tags. SES needs an `html` or `text` body, and sends only the bodies that the email
/// has. SES has no idempotency key, so if a request times out after SES accepts the email, a
/// retry can send the email twice.
///
/// ```
/// use laravel::config::mail::Ses;
///
/// let ses = Ses::new().region("eu-west-1").configuration_set("transactional");
/// ```
#[derive(Debug, Clone, Default)]
pub struct Ses {
    /// The AWS region, or `None` for the region that the AWS SDK finds, such as from
    /// `AWS_REGION`.
    pub region: Option<String>,
    /// Another SES endpoint, such as a local emulator's endpoint.
    pub endpoint: Option<String>,
    /// An access key, or `None` for the credentials that the AWS SDK finds, such as an instance's
    /// role.
    pub credentials: Option<AwsCredentials>,
    /// The configuration set that every email uses, for event publishing and dedicated IP pools.
    pub configuration_set: Option<String>,
}

impl Ses {
    /// Returns a mailer that uses the region and credentials that the AWS SDK finds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a mailer that reads these variables when they're set:
    ///
    /// | Variable | Setting |
    /// | --- | --- |
    /// | `AWS_DEFAULT_REGION` | `region` |
    /// | `AWS_ENDPOINT_URL_SESV2` | `endpoint` |
    /// | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | `credentials`, when both the key and the secret are set |
    /// | `SES_CONFIGURATION_SET` | `configuration_set` |
    pub fn from_env(env: &Env) -> Self {
        let credentials = env
            .get::<String>("AWS_ACCESS_KEY_ID")
            .zip(env.get::<String>("AWS_SECRET_ACCESS_KEY"))
            .map(|(key, secret)| AwsCredentials {
                key,
                secret,
                token: env.get("AWS_SESSION_TOKEN"),
            });

        Self {
            region: env.get("AWS_DEFAULT_REGION"),
            endpoint: env.get("AWS_ENDPOINT_URL_SESV2"),
            credentials,
            configuration_set: env.get("SES_CONFIGURATION_SET"),
        }
    }

    /// Sets the AWS region.
    #[must_use]
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Sends requests to another endpoint, such as a local emulator.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Signs requests with the given access key, instead of the credentials that the AWS SDK
    /// finds.
    #[must_use]
    pub fn credentials(mut self, key: impl Into<String>, secret: impl Into<String>) -> Self {
        self.credentials = Some(AwsCredentials {
            key: key.into(),
            secret: secret.into(),
            token: None,
        });
        self
    }

    /// Sends every email with the given configuration set.
    #[must_use]
    pub fn configuration_set(mut self, name: impl Into<String>) -> Self {
        self.configuration_set = Some(name.into());
        self
    }
}

impl From<Ses> for MailerConfig {
    fn from(mailer: Ses) -> Self {
        Self::Ses(mailer)
    }
}

/// How an [`Smtp`] mailer encrypts its connection to the server.
///
/// The default is [`SmtpScheme::Smtp`], which connects over TCP and upgrades with `STARTTLS`
/// when the server advertises it. That works for both local development servers such as Mailpit
/// and relays on port `587`. For production relays, prefer [`SmtpScheme::Smtps`] (port `465`) or
/// [`SmtpScheme::Starttls`] (port `587`) so a send fails rather than falling back to plaintext.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SmtpScheme {
    /// Connects over TCP and upgrades with `STARTTLS` when the server advertises it.
    #[default]
    Smtp,
    /// Connects over implicit TLS from the start (`smtps`, typically port `465`).
    Smtps,
    /// Connects over TCP and requires `STARTTLS`, failing if the server doesn't advertise it.
    Starttls,
    /// Connects over plaintext TCP without TLS, for trusted local relays.
    Plain,
}

impl FromStr for SmtpScheme {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "smtp" => Ok(Self::Smtp),
            "smtps" => Ok(Self::Smtps),
            "starttls" => Ok(Self::Starttls),
            "plain" => Ok(Self::Plain),
            _ => Err(UnknownValue::new(value, "smtp, smtps, starttls, plain")),
        }
    }
}

/// A mailer that sends email over SMTP, with the `smtp` transport. Needs the `smtp` feature.
///
/// The mailer sends each email as raw RFC 5322 MIME, so HTML, plain text, custom headers, inline
/// images, and attachments arrive intact, while `Bcc` recipients stay in the SMTP envelope only.
///
/// ```
/// use laravel::config::mail::{Smtp, SmtpScheme};
///
/// let smtp = Smtp::new()
///     .host("smtp.example.com")
///     .port(465)
///     .scheme(SmtpScheme::Smtps)
///     .credentials("mailer", "secret");
/// ```
#[derive(Clone)]
pub struct Smtp {
    /// The SMTP server's hostname or IP address. The default is `127.0.0.1`.
    pub host: String,
    /// The SMTP server's TCP port. The default is `2525`.
    pub port: u16,
    /// How the connection is encrypted. The default is [`SmtpScheme::Smtp`].
    pub scheme: SmtpScheme,
    /// The SMTP authentication username, when the server requires authentication.
    pub username: Option<String>,
    /// The SMTP authentication password. The `Debug` output never includes it.
    pub password: Option<String>,
    /// The domain sent in the `EHLO` greeting, or `None` to derive it from `APP_URL` or use
    /// `127.0.0.1`.
    pub local_domain: Option<String>,
    /// How long one SMTP operation may take. The default is 30 seconds.
    pub timeout: ExactDuration,
}

const DEFAULT_SMTP_TIMEOUT: Duration = Duration::from_secs(30);

impl Default for Smtp {
    fn default() -> Self {
        Self::new()
    }
}

impl Smtp {
    /// Returns a mailer configured for a local SMTP server on `127.0.0.1:2525` without
    /// authentication and with a 30-second timeout.
    #[must_use]
    pub fn new() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 2525,
            scheme: SmtpScheme::Smtp,
            username: None,
            password: None,
            local_domain: None,
            timeout: ExactDuration::new(DEFAULT_SMTP_TIMEOUT),
        }
    }

    /// Returns a mailer that reads these variables when they're set:
    ///
    /// | Variable | Setting | Default |
    /// | --- | --- | --- |
    /// | `MAIL_URL` | Complete `smtp://` or `smtps://` URL (overrides host, port, scheme, and credentials) | None |
    /// | `MAIL_HOST` | `host` | `127.0.0.1` |
    /// | `MAIL_PORT` | `port` | `2525` |
    /// | `MAIL_SCHEME` | `scheme` (`smtp`, `smtps`, `starttls`, or `plain`) | `smtps` when port is `465`, otherwise `smtp` |
    /// | `MAIL_USERNAME`, `MAIL_PASSWORD` | `username` and `password` | None |
    /// | `MAIL_EHLO_DOMAIN` | `local_domain` | Host of `APP_URL`, if set |
    /// | `MAIL_TIMEOUT` | `timeout`, in whole seconds | `30` |
    pub fn from_env(env: &Env) -> Self {
        let ehlo_domain = env.get::<String>("MAIL_EHLO_DOMAIN");
        let timeout_env = env
            .get::<u64>("MAIL_TIMEOUT")
            .map(|seconds| ExactDuration::new(Duration::from_secs(seconds)));

        if let Some(raw_url) = env.get::<String>("MAIL_URL") {
            return parse_smtp_url(env, &raw_url, ehlo_domain, timeout_env);
        }

        let host = env.get("MAIL_HOST").unwrap_or_else(|| "127.0.0.1".into());
        let port = env.get("MAIL_PORT").unwrap_or(2525);
        let scheme = env.get("MAIL_SCHEME").unwrap_or(if port == 465 {
            SmtpScheme::Smtps
        } else {
            SmtpScheme::Smtp
        });

        Self {
            host,
            port,
            scheme,
            username: env.get("MAIL_USERNAME"),
            password: env.get("MAIL_PASSWORD"),
            local_domain: ehlo_domain.or_else(|| app_url_host(env)),
            timeout: timeout_env.unwrap_or_else(|| ExactDuration::new(DEFAULT_SMTP_TIMEOUT)),
        }
    }

    /// Sets the SMTP server's hostname or IP address.
    #[must_use]
    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    /// Sets the SMTP server's TCP port.
    #[must_use]
    pub const fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Sets how the connection is encrypted.
    #[must_use]
    pub const fn scheme(mut self, scheme: SmtpScheme) -> Self {
        self.scheme = scheme;
        self
    }

    /// Sets the SMTP authentication username and password.
    #[must_use]
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self.password = Some(password.into());
        self
    }

    /// Sets the domain sent in the `EHLO` greeting.
    #[must_use]
    pub fn local_domain(mut self, domain: impl Into<String>) -> Self {
        self.local_domain = Some(domain.into());
        self
    }

    /// Sets how long one SMTP operation may take.
    #[must_use]
    pub fn timeout(mut self, timeout: impl Into<ExactDuration>) -> Self {
        self.timeout = timeout.into();
        self
    }
}

impl fmt::Debug for Smtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Smtp")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("scheme", &self.scheme)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("local_domain", &self.local_domain)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl From<Smtp> for MailerConfig {
    fn from(mailer: Smtp) -> Self {
        Self::Smtp(mailer)
    }
}

fn app_url_host(env: &Env) -> Option<String> {
    let raw = env.get::<String>("APP_URL")?;
    let parsed = url::Url::parse(&raw).ok()?;
    let host = parsed.host_str()?;
    Some(host.trim_matches(['[', ']']).to_owned())
}

fn parse_smtp_url(
    env: &Env,
    raw: &str,
    local_domain_override: Option<String>,
    timeout_override: Option<ExactDuration>,
) -> Smtp {
    let Ok(parsed) = url::Url::parse(raw) else {
        env.record_problem("MAIL_URL", "`MAIL_URL` isn't a valid SMTP URL".into());
        return Smtp::new();
    };

    let mut scheme = match parsed.scheme().to_ascii_lowercase().as_str() {
        "smtp" => SmtpScheme::Smtp,
        "smtps" => SmtpScheme::Smtps,
        "starttls" => SmtpScheme::Starttls,
        other => {
            env.record_problem(
                "MAIL_URL",
                format!("`MAIL_URL` scheme `{other}` isn't supported; expected smtp or smtps"),
            );
            return Smtp::new();
        }
    };

    let Some(host) = parsed.host_str().filter(|host| !host.is_empty()) else {
        env.record_problem("MAIL_URL", "`MAIL_URL` must include a host".into());
        return Smtp::new();
    };
    let host = host.trim_matches(['[', ']']).to_owned();

    let mut url_local_domain = None;
    let mut url_timeout = None;
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "tls" if scheme == SmtpScheme::Smtp => match value.to_ascii_lowercase().as_str() {
                "opportunistic" => scheme = SmtpScheme::Smtp,
                "required" | "starttls" => scheme = SmtpScheme::Starttls,
                "none" | "plain" => scheme = SmtpScheme::Plain,
                other => env.record_problem(
                    "MAIL_URL",
                    format!(
                        "`MAIL_URL` has an unknown `tls` value `{other}`; expected opportunistic, required, or none"
                    ),
                ),
            },
            "auto_tls" if scheme == SmtpScheme::Smtp => {
                if matches!(value.to_ascii_lowercase().as_str(), "false" | "0" | "no" | "off") {
                    scheme = SmtpScheme::Plain;
                }
            }
            "local_domain" if !value.is_empty() => {
                url_local_domain = Some(value.into_owned());
            }
            "timeout" if !value.is_empty() => match value.parse::<u64>() {
                Ok(seconds) => url_timeout = Some(ExactDuration::new(Duration::from_secs(seconds))),
                Err(error) => env.record_problem(
                    "MAIL_URL",
                    format!("`MAIL_URL` has an invalid `timeout` value `{value}`: {error}"),
                ),
            },
            _ => {}
        }
    }

    let default_port = match scheme {
        SmtpScheme::Smtps => 465,
        SmtpScheme::Starttls => 587,
        SmtpScheme::Smtp | SmtpScheme::Plain => 25,
    };
    let port = parsed.port().unwrap_or(default_port);

    let username = (!parsed.username().is_empty()).then(|| percent_decode(parsed.username()));
    let password = parsed.password().map(percent_decode);
    let path_domain = parsed.path().trim_matches('/');
    let local_domain = local_domain_override
        .or(url_local_domain)
        .or_else(|| (!path_domain.is_empty()).then(|| path_domain.to_owned()))
        .or_else(|| app_url_host(env));
    let timeout = timeout_override
        .or(url_timeout)
        .unwrap_or_else(|| ExactDuration::new(DEFAULT_SMTP_TIMEOUT));

    Smtp {
        host,
        port,
        scheme,
        username,
        password,
        local_domain,
        timeout,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push((hi << 4) | lo);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

const fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A mailer that uses other mailers in order, with the `failover` transport.
///
/// [`MailerConfig::failover`] describes how the mailer chooses between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverMailer {
    /// The names of the mailers to try, first to last.
    pub mailers: Vec<String>,
}

/// A mailer that uses a transport the application or a package registers by name.
///
/// [`MailerConfig::custom`] returns one.
#[derive(Debug, Clone)]
pub struct CustomMailer {
    /// The driver's name, matched case-insensitively.
    pub driver: String,
    /// The mailer's own settings, which the driver's factory reads with
    /// [`MailerDefinition::settings`](crate::mail::MailerDefinition::settings).
    pub settings: Option<DriverSettings>,
}

impl CustomMailer {
    /// Gives the mailer settings of a type that the driver defines, for a driver that several
    /// mailers use with different options.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// #[derive(Debug)]
    /// struct PostmarkSettings {
    ///     stream: String,
    /// }
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer(
    ///     "broadcasts",
    ///     MailerConfig::custom("postmark").settings(PostmarkSettings {
    ///         stream: "broadcast".into(),
    ///     }),
    /// );
    /// ```
    #[must_use]
    pub fn settings<T: fmt::Debug + Send + Sync + 'static>(mut self, settings: T) -> Self {
        self.settings = Some(DriverSettings::new(settings));
        self
    }
}

impl From<CustomMailer> for MailerConfig {
    fn from(mailer: CustomMailer) -> Self {
        Self::Custom(mailer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_selects_the_mailer_sender_and_credentials() {
        let env = Env::from_iter([
            ("MAIL_MAILER", "resend"),
            ("MAIL_FROM_ADDRESS", "orders@example.com"),
            ("APP_NAME", "Acme"),
            ("RESEND_API_KEY", "re_123"),
            ("MAIL_QUEUE", "mail"),
        ]);
        let mail = Mail::from_env(&env);

        assert_eq!(mail.default, "resend");
        assert_eq!(mail.from, Address::new("orders@example.com").with_name("Acme"));
        assert_eq!(mail.queue.as_deref(), Some("mail"));
        let Some(MailerConfig::Resend(resend)) = mail.mailers.get("resend") else {
            panic!("the resend mailer is defined");
        };
        assert_eq!(resend.key, "re_123");
        assert!(!format!("{resend:?}").contains("re_123"));
    }

    #[test]
    fn the_sender_name_prefers_mail_from_name() {
        let env = Env::from_iter([("APP_NAME", "Acme"), ("MAIL_FROM_NAME", "Acme Orders")]);

        assert_eq!(Mail::from_env(&env).from.name(), Some("Acme Orders"));
    }

    #[test]
    fn smtp_reads_host_port_credentials_scheme_ehlo_domain_and_timeout_from_env() {
        let env = Env::from_iter([
            ("MAIL_MAILER", "smtp"),
            ("MAIL_HOST", "smtp.acme.test"),
            ("MAIL_PORT", "587"),
            ("MAIL_SCHEME", "starttls"),
            ("MAIL_USERNAME", "mailer@acme.test"),
            ("MAIL_PASSWORD", "s3cr3t-pass"),
            ("MAIL_EHLO_DOMAIN", "mail.acme.test"),
            ("MAIL_TIMEOUT", "15"),
            ("APP_URL", "https://acme.test"),
        ]);
        let mail = Mail::from_env(&env);
        env.validate().unwrap();

        assert_eq!(mail.default, "smtp");
        let Some(MailerConfig::Smtp(smtp)) = mail.mailers.get("smtp") else {
            panic!("the smtp mailer is defined");
        };
        assert_eq!(smtp.host, "smtp.acme.test");
        assert_eq!(smtp.port, 587);
        assert_eq!(smtp.scheme, SmtpScheme::Starttls);
        assert_eq!(smtp.username.as_deref(), Some("mailer@acme.test"));
        assert_eq!(smtp.password.as_deref(), Some("s3cr3t-pass"));
        assert_eq!(smtp.local_domain.as_deref(), Some("mail.acme.test"));
        assert_eq!(Duration::from(smtp.timeout), Duration::from_secs(15));

        let debug = format!("{smtp:?}");
        assert!(!debug.contains("s3cr3t-pass"), "{debug}");
        assert!(debug.contains("[redacted]"), "{debug}");
    }

    #[test]
    fn smtp_defaults_to_smtps_on_port_465_and_derives_local_domain_from_app_url() {
        let env = Env::from_iter([
            ("MAIL_HOST", "smtp.acme.test"),
            ("MAIL_PORT", "465"),
            ("APP_URL", "https://app.acme.test:8443"),
        ]);
        let smtp = Smtp::from_env(&env);
        env.validate().unwrap();

        assert_eq!(smtp.scheme, SmtpScheme::Smtps);
        assert_eq!(smtp.local_domain.as_deref(), Some("app.acme.test"));

        let explicit = Env::from_iter([("MAIL_PORT", "465"), ("MAIL_SCHEME", "plain")]);
        assert_eq!(Smtp::from_env(&explicit).scheme, SmtpScheme::Plain);
    }

    #[test]
    fn smtp_parses_mail_url_with_percent_encoded_credentials_and_tls_options() {
        let smtps_env = Env::from_iter([(
            "MAIL_URL",
            "smtps://user%40acme.test:p%40ss%2Fw0rd@smtp.acme.test?local_domain=ehlo.acme.test&timeout=20",
        )]);
        let smtp = Smtp::from_env(&smtps_env);
        smtps_env.validate().unwrap();

        assert_eq!(smtp.host, "smtp.acme.test");
        assert_eq!(smtp.port, 465);
        assert_eq!(smtp.scheme, SmtpScheme::Smtps);
        assert_eq!(smtp.username.as_deref(), Some("user@acme.test"));
        assert_eq!(smtp.password.as_deref(), Some("p@ss/w0rd"));
        assert_eq!(smtp.local_domain.as_deref(), Some("ehlo.acme.test"));
        assert_eq!(Duration::from(smtp.timeout), Duration::from_secs(20));

        let required_env = Env::from_iter([("MAIL_URL", "smtp://smtp.acme.test?tls=required")]);
        let required = Smtp::from_env(&required_env);
        required_env.validate().unwrap();
        assert_eq!(required.port, 587);
        assert_eq!(required.scheme, SmtpScheme::Starttls);

        let plain_env = Env::from_iter([("MAIL_URL", "smtp://127.0.0.1:1025?tls=none")]);
        let plain = Smtp::from_env(&plain_env);
        plain_env.validate().unwrap();
        assert_eq!(plain.host, "127.0.0.1");
        assert_eq!(plain.port, 1025);
        assert_eq!(plain.scheme, SmtpScheme::Plain);
    }

    #[test]
    fn invalid_smtp_env_values_record_problems_without_leaking_credentials() {
        let bad_url = Env::from_iter([("MAIL_URL", "not a url with secret-pass")]);
        let _ = Smtp::from_env(&bad_url);
        let error = bad_url.validate().unwrap_err().to_string();
        assert!(error.contains("MAIL_URL"), "{error}");
        assert!(!error.contains("secret-pass"), "{error}");

        let bad_scheme = Env::from_iter([("MAIL_SCHEME", "bogus")]);
        let _ = Smtp::from_env(&bad_scheme);
        let error = bad_scheme.validate().unwrap_err().to_string();
        assert!(error.contains("MAIL_SCHEME"), "{error}");
    }
}
