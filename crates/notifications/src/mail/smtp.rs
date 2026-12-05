use std::net::{Ipv4Addr, Ipv6Addr};

use lettre::address::Envelope;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{Address as SmtpAddress, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use tokio::sync::OnceCell;

use super::{Email, SentMessage, Transport};
use crate::config::mail::{Smtp, SmtpScheme};
use crate::{Error, Result};

/// Sends email over SMTP as raw RFC 5322 MIME so HTML, plain text, custom headers, inline images,
/// and attachments arrive identically to API transports while `Bcc` stays in the envelope only.
pub(super) struct SmtpTransport {
    settings: Smtp,
    transport: OnceCell<AsyncSmtpTransport<Tokio1Executor>>,
}

impl SmtpTransport {
    pub(super) fn new(settings: Smtp) -> Self {
        Self {
            settings,
            transport: OnceCell::new(),
        }
    }

    async fn transport(&self) -> Result<&AsyncSmtpTransport<Tokio1Executor>> {
        self.transport
            .get_or_try_init(|| async { self.build_transport() })
            .await
    }

    fn build_transport(&self) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
        let host = self.settings.host.trim().trim_matches(['[', ']']);
        if host.is_empty() {
            return Err(crate::error::fail("the SMTP mailer has no host; set `MAIL_HOST`"));
        }

        crate::tls::install_crypto_provider();

        let tls = match self.settings.scheme {
            SmtpScheme::Smtp => Tls::Opportunistic(tls_parameters(host)?),
            SmtpScheme::Smtps => Tls::Wrapper(tls_parameters(host)?),
            SmtpScheme::Starttls => Tls::Required(tls_parameters(host)?),
            SmtpScheme::Plain => Tls::None,
        };

        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(self.settings.port)
            .tls(tls)
            .timeout(Some(self.settings.timeout.into()));

        if let Some(domain) = self.settings.local_domain.as_deref().filter(|d| !d.is_empty()) {
            builder = builder.hello_name(client_id(domain));
        }

        if self.settings.username.is_some() || self.settings.password.is_some() {
            builder = builder.credentials(Credentials::new(
                self.settings.username.clone().unwrap_or_default(),
                self.settings.password.clone().unwrap_or_default(),
            ));
        }

        Ok(builder.build())
    }
}

impl Transport for SmtpTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        let from = parse_address(email.from().email())?;
        let recipients: Vec<SmtpAddress> = email
            .to()
            .iter()
            .chain(email.cc())
            .chain(email.bcc())
            .map(|address| parse_address(address.email()))
            .collect::<Result<_>>()?;
        let envelope = Envelope::new(Some(from), recipients).map_err(|error| {
            Error::new(
                500,
                crate::queue::delivery::Refused(format!("invalid SMTP envelope: {error}")),
            )
        })?;

        let raw = email.to_mime().await?;
        let transport = self.transport().await?;

        transport.send_raw(&envelope, &raw).await.map_err(|error| {
            let message = format!("SMTP didn't send the email: {error}");
            if error.is_permanent() {
                Error::new(500, crate::queue::delivery::Refused(message))
            } else {
                crate::error::fail(message)
            }
        })?;

        Ok(SentMessage::default())
    }
}

fn parse_address(address: &str) -> Result<SmtpAddress> {
    address.parse().map_err(|error| {
        Error::new(
            500,
            crate::queue::delivery::Refused(format!("invalid SMTP address `{address}`: {error}")),
        )
    })
}

fn tls_parameters(host: &str) -> Result<TlsParameters> {
    TlsParameters::new(host.to_owned())
        .map_err(|error| crate::error::fail(format!("invalid SMTP TLS configuration for `{host}`: {error}")))
}

fn client_id(domain: &str) -> ClientId {
    if let Ok(ip) = domain.parse::<Ipv4Addr>() {
        ClientId::Ipv4(ip)
    } else if let Ok(ip) = domain.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        ClientId::Ipv6(ip)
    } else {
        ClientId::Domain(domain.to_owned())
    }
}
