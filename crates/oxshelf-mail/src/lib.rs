//! Interim mail transports for OxShelf. No transport is contacted at startup.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

/// Configuration, message assembly, or delivery failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MailError {
    /// An unsupported or malformed setting. The value is not printed.
    #[error("invalid {0}")]
    Config(&'static str),
    /// Message assembly failed.
    #[error("could not construct message")]
    Message,
    /// The transport rejected or could not deliver the message.
    #[error("mail delivery failed")]
    Delivery,
}

/// A boxed send future for object-safe transport adapters.
pub type SendFuture<'a> = Pin<Box<dyn Future<Output = Result<(), MailError>> + Send + 'a>>;

/// Application mail boundary. Delivery errors are returned to the caller.
///
/// ```no_run
/// # async fn example() -> Result<(), oxshelf_mail::MailError> {
/// use oxshelf_mail::{MailConfig, MailTransport};
/// let config = MailConfig::from_env(|key| (key == "MAIL_DRIVER").then_some("array"))?;
/// let message = config.message("reader@example.test", "Hi", "Example".into())?;
/// config.transport()?.send(message).await?;
/// # Ok(())
/// # }
/// ```
pub trait MailTransport: Send + Sync {
    /// Sends one assembled message.
    fn send(&self, message: Message) -> SendFuture<'_>;
}

/// A thread-safe in-memory record of outgoing messages.
#[derive(Default)]
pub struct ArrayTransport {
    sent: Mutex<Vec<Message>>,
}

impl ArrayTransport {
    /// Drains the captured messages in send order.
    pub fn take(&self) -> Result<Vec<Message>, MailError> {
        self.sent
            .lock()
            .map(|mut messages| std::mem::take(&mut *messages))
            .map_err(|_| MailError::Delivery)
    }
}

impl MailTransport for ArrayTransport {
    fn send(&self, message: Message) -> SendFuture<'_> {
        Box::pin(async move {
            self.sent.lock().map_err(|_| MailError::Delivery)?.push(message);
            Ok(())
        })
    }
}

/// Records delivery through the logger without recording addresses or contents.
#[derive(Default)]
pub struct LogTransport;

impl MailTransport for LogTransport {
    fn send(&self, _message: Message) -> SendFuture<'_> {
        Box::pin(async {
            log::info!("OxShelf mail handled by the log transport");
            Ok(())
        })
    }
}

/// SMTP delivery through a pooled Lettre transport.
pub struct SmtpTransport(AsyncSmtpTransport<Tokio1Executor>);

impl MailTransport for SmtpTransport {
    fn send(&self, message: Message) -> SendFuture<'_> {
        Box::pin(async move {
            self.0
                .send(message)
                .await
                .map(|_| ())
                .map_err(|_| MailError::Delivery)
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Driver {
    Smtp,
    Array,
    Log,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encryption {
    Wrapper,
    StartTls,
    Opportunistic,
    None,
}

/// Translates BookStack and Laravel mail keys. Not printable because it may
/// hold SMTP credentials.
pub struct MailConfig {
    driver: Driver,
    host: String,
    port: u16,
    encryption: Encryption,
    credentials: Option<(String, String)>,
    from: Mailbox,
}

impl MailConfig {
    /// Parses values from a configuration lookup. BookStack's `MAIL_DRIVER`
    /// and `MAIL_FROM` are accepted alongside Laravel's newer names.
    ///
    /// Port 465 and explicit `smtps` use implicit TLS. `tls` and `ssl` on
    /// other ports require STARTTLS. With credentials, TLS is always required.
    pub fn from_env<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, MailError> {
        let value = |key| get(key).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"));
        let driver = match value("MAIL_MAILER")
            .or_else(|| value("MAIL_DRIVER"))
            .unwrap_or("smtp")
        {
            "smtp" => Driver::Smtp,
            "array" => Driver::Array,
            "log" => Driver::Log,
            _ => return Err(MailError::Config("MAIL_MAILER/MAIL_DRIVER")),
        };
        let host = value("MAIL_HOST").unwrap_or("smtp.mailgun.org").to_owned();
        let port = value("MAIL_PORT")
            .unwrap_or("587")
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or(MailError::Config("MAIL_PORT"))?;
        let credentials = match (value("MAIL_USERNAME"), value("MAIL_PASSWORD")) {
            (Some(user), Some(password)) => Some((user.to_owned(), password.to_owned())),
            (None, None) => None,
            _ if driver != Driver::Smtp => None,
            _ => return Err(MailError::Config("MAIL_USERNAME/MAIL_PASSWORD")),
        };
        let encryption = match (value("MAIL_ENCRYPTION"), port) {
            (Some("smtps" | "ssl" | "tls") | None, 465) | (Some("smtps"), _) => Encryption::Wrapper,
            (Some("tls" | "ssl" | "starttls"), _) => Encryption::StartTls,
            (None, _) if credentials.is_some() => Encryption::StartTls,
            (None, _) => Encryption::Opportunistic,
            (Some("none"), port) if credentials.is_none() && port != 465 => Encryption::None,
            _ => return Err(MailError::Config("MAIL_ENCRYPTION")),
        };
        if driver == Driver::Smtp
            && value("MAIL_VERIFY_SSL").is_some_and(|s| matches!(s, "false" | "(false)" | "0"))
        {
            return Err(MailError::Config("MAIL_VERIFY_SSL"));
        }
        let address = value("MAIL_FROM_ADDRESS")
            .or_else(|| value("MAIL_FROM"))
            .unwrap_or("bookstack@example.com")
            .parse()
            .map_err(|_| MailError::Config("MAIL_FROM_ADDRESS/MAIL_FROM"))?;
        let from = Mailbox::new(
            Some(value("MAIL_FROM_NAME").unwrap_or("BookStack").to_owned()),
            address,
        );
        Ok(Self {
            driver,
            host,
            port,
            encryption,
            credentials,
            from,
        })
    }

    /// Builds a plain text message using the configured From address.
    pub fn message(&self, to: &str, subject: &str, body: String) -> Result<Message, MailError> {
        let to = to.parse().map_err(|_| MailError::Message)?;
        Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .body(body)
            .map_err(|_| MailError::Message)
    }

    /// Builds the selected transport. This does not open a connection.
    pub fn transport(&self) -> Result<Box<dyn MailTransport>, MailError> {
        match self.driver {
            Driver::Array => Ok(Box::new(ArrayTransport::default())),
            Driver::Log => Ok(Box::new(LogTransport)),
            Driver::Smtp => {
                let params =
                    || TlsParameters::new(self.host.clone()).map_err(|_| MailError::Config("MAIL_HOST"));
                let tls = match self.encryption {
                    Encryption::Wrapper => Tls::Wrapper(params()?),
                    Encryption::StartTls => Tls::Required(params()?),
                    Encryption::Opportunistic => Tls::Opportunistic(params()?),
                    Encryption::None => Tls::None,
                };
                let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.host)
                    .port(self.port)
                    .tls(tls);
                if let Some((username, password)) = &self.credentials {
                    builder = builder.credentials(Credentials::new(username.clone(), password.clone()));
                }
                Ok(Box::new(SmtpTransport(builder.build())))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn array_capture_and_bookstack_aliases() -> Result<(), MailError> {
        let config = MailConfig::from_env(|key| match key {
            "MAIL_DRIVER" => Some("array"),
            "MAIL_FROM" => Some("wiki@example.test"),
            "MAIL_FROM_NAME" => Some("Wiki"),
            _ => None,
        })?;
        let array = ArrayTransport::default();
        array
            .send(config.message("reader@example.test", "Example", "Test message".into())?)
            .await?;
        let messages = array.take()?;
        assert_eq!(messages.len(), 1);
        assert!(String::from_utf8_lossy(&messages[0].formatted()).contains("From: Wiki <wiki@example.test>"));
        assert!(array.take()?.is_empty());
        Ok(())
    }

    #[test]
    fn credentials_require_tls() -> Result<(), MailError> {
        let config = MailConfig::from_env(|key| match key {
            "MAIL_USERNAME" => Some("fixture"),
            "MAIL_PASSWORD" => Some("not a real credential"),
            _ => None,
        })?;
        assert!(config.encryption == Encryption::StartTls);
        assert!(MailConfig::from_env(|key| (key == "MAIL_PORT").then_some("-1")).is_err());
        Ok(())
    }
}
