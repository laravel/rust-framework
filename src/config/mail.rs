//! The `mail` configuration section: named mailers, the default sender, and the delivery queue.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use super::app::App;
use super::queue::AwsCredentials;
use super::{DriverSettings, Env, UnknownValue};
use crate::mail::Address;
use crate::time::ExactDuration;

/// Mail: the default sender and any number of named mailers, each using a transport.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `MAIL_MAILER` | `log` |
/// | `from` | `MAIL_FROM_ADDRESS`, `MAIL_FROM_NAME` | `hello@example.com`, the app's name |
/// | `queue_connection` | `MAIL_QUEUE_CONNECTION` | The default queue connection |
/// | `queue` | `MAIL_QUEUE` | The connection's default queue |
/// | `logo` | `MAIL_LOGO_URL` | None, so the header shows the app's name |
/// | `mailers` | | `smtp`, `resend`, `ses`, `log`, and `failover` over `resend` then `ses` |
///
/// The `smtp` mailer reads the variables that [`Smtp::from_env`] lists. The `resend` mailer reads
/// `RESEND_KEY`. The `ses` mailer reads the AWS variables that [`Ses::from_env`] lists. Reading configuration contacts no provider.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::mail::{Mail, MailerConfig, Resend};
///
/// pub fn config(env: &Env) -> Mail {
///     let mut mail = Mail::from_env(env);
///
///     mail.add_mailer("marketing", Resend::new("re_marketing_key"));
///
///     mail
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Mail {
    /// The name of the mailer that `laravel::mail` uses unless a send names another.
    pub default: String,
    /// The sender of every email that doesn't set its own.
    pub from: Address,
    /// The queue connection for queued email, or `None` for the queue's default connection.
    pub queue_connection: Option<String>,
    /// The queue for queued email, or `None` for the connection's default queue.
    pub queue: Option<String>,
    /// The URL of the image that `laravel::mail.message` shows in its header, or `None` to show
    /// the app's name. Mail clients load it from the URL, so it must be public.
    pub logo: Option<String>,
    /// Mailer definitions, keyed by application-defined names.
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
        mail.add_mailer("smtp", Smtp::new("127.0.0.1", 2525))
            .add_mailer("resend", Resend::new(""))
            .add_mailer("ses", Ses::new())
            .add_mailer("log", MailerConfig::Log)
            .add_mailer("failover", MailerConfig::failover(["resend", "ses"]));

        mail
    }
}

impl Mail {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mail = Self::default();
        let name = env
            .get::<String>("MAIL_FROM_NAME")
            .or_else(|| env.get("APP_NAME"))
            .or_else(|| mail.from.name().map(str::to_owned));
        let address = env
            .get::<String>("MAIL_FROM_ADDRESS")
            .unwrap_or_else(|| mail.from.email().to_owned());
        let from = match name {
            Some(name) => Address::new(address).with_name(name),
            None => Address::new(address),
        };

        let mut mail = Self {
            default: env.get("MAIL_MAILER").unwrap_or(mail.default),
            from,
            queue_connection: env.get("MAIL_QUEUE_CONNECTION"),
            queue: env.get("MAIL_QUEUE"),
            logo: env.get("MAIL_LOGO_URL"),
            ..mail
        };
        mail.add_mailer("smtp", Smtp::from_env(env))
            .add_mailer("resend", Resend::from_env(env))
            .add_mailer("ses", Ses::from_env(env));

        mail
    }

    /// Add a named mailer, replacing any mailer with the same name.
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
    /// Through an SMTP server.
    Smtp(Smtp),
    /// Through Resend's HTTP API.
    Resend(Resend),
    /// Through Amazon SES. Needs the `ses` feature.
    Ses(Ses),
    /// Into the application's log, without sending anything.
    Log,
    /// Through the first of several other mailers that works. See [`MailerConfig::failover`].
    Failover(FailoverMailer),
    /// Through a transport an application or package registered by name. See [`MailerConfig::custom`].
    Custom(CustomMailer),
}

impl MailerConfig {
    /// A mailer using a transport registered with [`Drivers::extend`](crate::mail::Drivers::extend).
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

    /// A mailer that tries other mailers, by name, in order, and stops at the first that sends
    /// the email.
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

    /// The name of the transport that sends the mailer's email.
    #[must_use]
    pub fn driver(&self) -> &str {
        match self {
            Self::Smtp(_) => "smtp",
            Self::Resend(_) => "resend",
            Self::Ses(_) => "ses",
            Self::Log => "log",
            Self::Failover(_) => "failover",
            Self::Custom(mailer) => &mailer.driver,
        }
    }
}

/// A mailer sending through an SMTP server, with the `smtp` transport.
///
/// ```
/// use laravel::config::mail::Smtp;
///
/// let smtp = Smtp::new("smtp.example.com", 587).credentials("apikey", "secret");
/// ```
///
/// The mailer opens a connection for each email and closes it after sending.
#[derive(Clone)]
pub struct Smtp {
    /// The server's host name or IP address.
    pub host: String,
    /// The server's port.
    pub port: u16,
    /// How the connection is encrypted.
    pub scheme: SmtpScheme,
    /// The user name to authenticate as, or `None` to send without authenticating.
    pub username: Option<String>,
    /// The password. Debug output never includes it.
    pub password: Option<String>,
    /// The domain the mailer greets the server with in `EHLO`, or `None` for this machine's
    /// host name.
    pub local_domain: Option<String>,
    /// How long connecting, and each command after it, may take. Ten seconds by default.
    pub timeout: ExactDuration,
}

impl Smtp {
    /// A mailer using the server at this host and port, without authenticating. Port 465 uses
    /// [`SmtpScheme::Smtps`], and any other port uses [`SmtpScheme::Smtp`].
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            scheme: SmtpScheme::for_port(port),
            username: None,
            password: None,
            local_domain: None,
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }

    /// A mailer using these variables:
    ///
    /// | Variable | Setting | Default |
    /// | --- | --- | --- |
    /// | `MAIL_HOST` | `host` | `127.0.0.1` |
    /// | `MAIL_PORT` | `port` | `2525` |
    /// | `MAIL_SCHEME` | `scheme`: `smtp` or `smtps` | `smtps` on port 465, `smtp` otherwise |
    /// | `MAIL_USERNAME`, `MAIL_PASSWORD` | `username`, `password` | None |
    /// | `MAIL_EHLO_DOMAIN` | `local_domain` | This machine's host name |
    pub fn from_env(env: &Env) -> Self {
        let port = env.get("MAIL_PORT").unwrap_or(2525);

        Self {
            scheme: env.get("MAIL_SCHEME").unwrap_or(SmtpScheme::for_port(port)),
            username: env.get("MAIL_USERNAME"),
            password: env.get("MAIL_PASSWORD"),
            local_domain: env.get("MAIL_EHLO_DOMAIN"),
            ..Self::new(
                env.get::<String>("MAIL_HOST").unwrap_or_else(|| "127.0.0.1".into()),
                port,
            )
        }
    }

    /// Encrypt the connection this way, rather than as the port suggests.
    #[must_use]
    pub const fn scheme(mut self, scheme: SmtpScheme) -> Self {
        self.scheme = scheme;
        self
    }

    /// Authenticate with this user name and password.
    #[must_use]
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self.password = Some(password.into());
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

/// How an [`Smtp`] mailer encrypts its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpScheme {
    /// Connect in plain text and upgrade with `STARTTLS` when the server offers it, usually on
    /// port 587. A server that doesn't offer it, such as a local mail catcher, receives the
    /// email unencrypted.
    Smtp,
    /// Encrypt with TLS from the start, usually on port 465.
    Smtps,
}

impl SmtpScheme {
    const fn for_port(port: u16) -> Self {
        if port == 465 { Self::Smtps } else { Self::Smtp }
    }
}

impl FromStr for SmtpScheme {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "smtp" => Ok(Self::Smtp),
            "smtps" => Ok(Self::Smtps),
            _ => Err(UnknownValue::new(value, "smtp, smtps")),
        }
    }
}

/// A mailer sending through Resend's HTTP API, with the `resend` transport.
///
/// ```
/// use laravel::config::mail::Resend;
///
/// let resend = Resend::new("re_123");
/// ```
#[derive(Clone)]
pub struct Resend {
    /// The API key. Debug output never includes it.
    pub key: String,
    /// The API's origin, `https://api.resend.com` unless a test or proxy needs another.
    pub endpoint: String,
    /// How long one request may take, ten seconds by default.
    pub timeout: ExactDuration,
}

impl Resend {
    /// A mailer using this API key.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            endpoint: "https://api.resend.com".into(),
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }

    /// A mailer using `RESEND_KEY`.
    pub fn from_env(env: &Env) -> Self {
        Self::new(env.get::<String>("RESEND_KEY").unwrap_or_default())
    }

    /// Send requests to another origin, such as a proxy.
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

/// A mailer sending through Amazon SES, with the `ses` transport. Needs the `ses` feature.
///
/// ```
/// use laravel::config::mail::Ses;
///
/// let ses = Ses::new().region("eu-west-1").configuration_set("transactional");
/// ```
#[derive(Debug, Clone, Default)]
pub struct Ses {
    /// The AWS region, or `None` for the region the AWS SDK finds, such as `AWS_REGION`.
    pub region: Option<String>,
    /// Another SES endpoint, such as a local emulator's.
    pub endpoint: Option<String>,
    /// An access key, or `None` for the credentials the AWS SDK finds, such as an instance's role.
    pub credentials: Option<AwsCredentials>,
    /// The configuration set every email uses, for event publishing and dedicated IP pools.
    pub configuration_set: Option<String>,
}

impl Ses {
    /// A mailer in the AWS SDK's region, with its credentials.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A mailer using these variables, when they're set:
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

    /// Use this AWS region.
    #[must_use]
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Send requests to another endpoint, such as a local emulator.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Sign requests with this access key, instead of the credentials the AWS SDK finds.
    #[must_use]
    pub fn credentials(mut self, key: impl Into<String>, secret: impl Into<String>) -> Self {
        self.credentials = Some(AwsCredentials {
            key: key.into(),
            secret: secret.into(),
            token: None,
        });
        self
    }

    /// Send every email with this configuration set.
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

/// A mailer using other mailers, in order, with the `failover` transport. See [`MailerConfig::failover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverMailer {
    /// The names of the mailers to try, first to last.
    pub mailers: Vec<String>,
}

/// A mailer using a transport that an application or package registered by name.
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
    /// Give the mailer settings of the driver's own type, for a driver that several mailers
    /// use differently.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// #[derive(Debug)]
    /// struct PostmarkSettings { stream: String }
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer(
    ///     "broadcasts",
    ///     MailerConfig::custom("postmark").settings(PostmarkSettings { stream: "broadcast".into() }),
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
            ("RESEND_KEY", "re_123"),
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
}
