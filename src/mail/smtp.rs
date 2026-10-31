use lettre::address::Envelope;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use tokio::sync::OnceCell;

use super::{Address, Email, SentMessage, Transport};
use crate::config::mail::{Smtp, SmtpScheme};
use crate::{Error, Result};

type Client = AsyncSmtpTransport<Tokio1Executor>;

/// Sends email to an SMTP server, over a new connection for each email.
pub(super) struct SmtpTransport {
    settings: Smtp,
    client: OnceCell<Client>,
}

impl SmtpTransport {
    pub(super) fn new(settings: Smtp) -> Self {
        Self {
            settings,
            client: OnceCell::new(),
        }
    }

    /// Build the client on the first send, so a host that can't use TLS fails the send, not startup...
    async fn client(&self) -> Result<&Client> {
        self.client.get_or_try_init(|| async { self.build() }).await
    }

    fn build(&self) -> Result<Client> {
        let settings = &self.settings;
        let tls = TlsParameters::new(settings.host.clone())
            .map_err(|error| crate::abort_with(500, format!("SMTP host `{}` can't use TLS: {error}", settings.host)))?;
        let tls = match settings.scheme {
            SmtpScheme::Smtp => Tls::Opportunistic(tls),
            SmtpScheme::Smtps => Tls::Wrapper(tls),
        };

        let mut builder = Client::builder_dangerous(&settings.host)
            .port(settings.port)
            .tls(tls)
            .timeout(Some(settings.timeout.into()));
        if let Some(username) = &settings.username {
            let password = settings.password.clone().unwrap_or_default();
            builder = builder.credentials(Credentials::new(username.clone(), password));
        }
        if let Some(domain) = &settings.local_domain {
            builder = builder.hello_name(ClientId::Domain(domain.clone()));
        }

        Ok(builder.build())
    }
}

impl Transport for SmtpTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        let recipients = email
            .to()
            .iter()
            .chain(email.cc())
            .chain(email.bcc())
            .map(envelope_address)
            .collect::<Result<Vec<_>>>()?;
        let envelope = Envelope::new(Some(envelope_address(email.from())?), recipients)
            .map_err(|error| crate::abort_with(500, format!("the email can't be sent over SMTP: {error}")))?;
        let message = email.to_mime().await?;

        self.client()
            .await?
            .send_raw(&envelope, &message)
            .await
            .map_err(|error| {
                let message = format!(
                    "couldn't send the email through the SMTP server at `{}:{}`: {error}",
                    self.settings.host, self.settings.port
                );
                if error.is_permanent() {
                    Error::new(500, super::Rejected(message))
                } else {
                    crate::abort_with(500, message)
                }
            })?;

        Ok(SentMessage::default())
    }
}

fn envelope_address(address: &Address) -> Result<lettre::Address> {
    address.email().parse().map_err(|error| {
        crate::abort_with(
            500,
            format!("`{}` can't be an SMTP address: {error}", address.email().escape_debug()),
        )
    })
}
