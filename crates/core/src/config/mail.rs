//! The `mail` configuration section: named mailers, the default sender, and the delivery queue.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use super::app::App;
use super::queue::AwsCredentials;
use super::{DriverSettings, Env};
use crate::mail::address::Address;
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
/// | `mailers` | | `resend`, `ses`, `log`, and `failover` over `resend` then `ses` |
///
/// The `resend` mailer reads `RESEND_KEY`. The `ses` mailer reads the AWS variables that
/// [`Ses::from_env`] lists. Reading configuration contacts no provider. The default mailer, and
/// every mailer a failover mailer names, must exist when the application boots. A missing
/// Resend key fails when you send, not at startup.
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
    /// The name of the mailer that `laravel::mail` uses unless a send names another.
    pub default: String,
    /// The sender of every email that doesn't set its own.
    pub from: Address,
    /// The queue connection for queued email, or `None` for the queue's default connection.
    pub queue_connection: Option<String>,
    /// The queue for queued email, or `None` for the connection's default queue.
    pub queue: Option<String>,
    /// The URL of the image that the `laravel::mail.message` view shows in its header, or `None` to show
    /// the app's name. Mail clients load it from the URL, so it must be public.
    pub logo: Option<String>,
    /// The mailers, by name.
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
            .add_mailer("log", MailerConfig::Log)
            .add_mailer("failover", MailerConfig::failover(["resend", "ses"]));

        mail
    }
}

impl Mail {
    /// Reads the section from the environment, over its defaults.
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
        mail.add_mailer("resend", Resend::from_env(env))
            .add_mailer("ses", Ses::from_env(env));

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
    /// When a mailer returns an error, the failover mailer logs a warning with that mailer's name
    /// and the error, and tries the next one. It returns the last error if every mailer fails. If
    /// a provider accepts an email and then times out, the next mailer sends the same email again.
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
            Self::Resend(_) => "resend",
            Self::Ses(_) => "ses",
            Self::Log => "log",
            Self::Failover(_) => "failover",
            Self::Custom(mailer) => &mailer.driver,
        }
    }
}

/// A mailer sending through Resend's HTTP API, with the `resend` transport.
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
    /// The API key. Debug output never includes it.
    pub key: String,
    /// The API's origin, `https://api.resend.com` unless a test or proxy needs another.
    pub endpoint: String,
    /// How long one request may take, ten seconds by default.
    pub timeout: ExactDuration,
}

impl Resend {
    /// Returns a mailer using this API key, the endpoint `https://api.resend.com`, and a ten-second
    /// timeout.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            endpoint: "https://api.resend.com".into(),
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }

    /// Returns a mailer using `RESEND_KEY`, or an empty key when it isn't set. An empty key fails
    /// when you send.
    pub fn from_env(env: &Env) -> Self {
        Self::new(env.get::<String>("RESEND_KEY").unwrap_or_default())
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

/// A mailer sending through Amazon SES, with the `ses` transport. Needs the `ses` feature.
///
/// Attachments, inline images, and custom headers reach SES, and tags become SES message tags.
/// SES needs an `html` or `text` body, and sends only the bodies the email has. SES has no
/// idempotency key, so if a request times out after SES accepted the email, a retry can send it
/// twice.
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
    /// Returns a mailer that uses the region and credentials the AWS SDK finds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a mailer using these variables, when they're set:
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

    /// Uses this AWS region.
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

    /// Signs requests with this access key, instead of the credentials the AWS SDK finds.
    #[must_use]
    pub fn credentials(mut self, key: impl Into<String>, secret: impl Into<String>) -> Self {
        self.credentials = Some(AwsCredentials {
            key: key.into(),
            secret: secret.into(),
            token: None,
        });
        self
    }

    /// Sends every email with this configuration set.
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
    /// Gives the mailer settings of the driver's own type, for a driver that several mailers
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
