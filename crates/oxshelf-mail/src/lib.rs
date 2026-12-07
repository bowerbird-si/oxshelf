//! Interim mail transports for OxShelf. No transport is contacted at startup.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod sendmail;
pub use sendmail::SendmailTransport;

use lettre::message::{Mailbox, MultiPart, SinglePart};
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

/// An email address with an optional display name.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EmailAddress {
    /// The mailbox address, without its display name.
    pub address: String,
    /// Optional human-readable name.
    pub name: Option<String>,
}

/// A message independent of the delivery library.
///
/// Start with [MailConfig::message] for a plain text message with the configured sender.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EmailMessage {
    /// Sender shown in the From header.
    pub from: EmailAddress,
    /// Primary recipients.
    pub to: Vec<EmailAddress>,
    /// Carbon-copy recipients.
    pub cc: Vec<EmailAddress>,
    /// Blind-copy recipients, omitted from the delivered headers.
    pub bcc: Vec<EmailAddress>,
    /// Alternative reply addresses.
    pub reply_to: Vec<EmailAddress>,
    /// Subject line.
    pub subject: String,
    /// Plain text body.
    pub text_body: String,
    /// HTML alternative to the plain text body.
    pub html_body: Option<String>,
}

/// Application mail boundary. Delivery errors are returned to the caller.
///
/// ```no_run
/// # async fn example() -> Result<(), oxshelf_mail::MailError> {
/// use oxshelf_mail::MailConfig;
/// let config = MailConfig::from_env(|key| (key == "MAIL_DRIVER").then_some("array"))?;
/// let message = config.message("reader@example.test", "Hi", "Example".into())?;
/// config.transport()?.send(message).await?;
/// # Ok(())
/// # }
/// ```
pub trait MailTransport: Send + Sync {
    /// Sends one assembled message.
    fn send(&self, message: EmailMessage) -> SendFuture<'_>;
}

/// A thread-safe in-memory record of outgoing messages.
#[derive(Default)]
pub struct ArrayTransport {
    sent: Mutex<Vec<EmailMessage>>,
}

impl ArrayTransport {
    /// Drains the captured messages in send order.
    pub fn take(&self) -> Result<Vec<EmailMessage>, MailError> {
        self.sent
            .lock()
            .map(|mut messages| std::mem::take(&mut *messages))
            .map_err(|_| MailError::Delivery)
    }
}

impl MailTransport for ArrayTransport {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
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
    fn send(&self, _message: EmailMessage) -> SendFuture<'_> {
        Box::pin(async {
            log::info!("OxShelf mail handled by the log transport");
            Ok(())
        })
    }
}

/// SMTP delivery through a pooled Lettre transport.
pub struct SmtpTransport(AsyncSmtpTransport<Tokio1Executor>);

impl MailTransport for SmtpTransport {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        Box::pin(async move {
            self.0
                .send(smtp_message(message)?)
                .await
                .map(|_| ())
                .map_err(|_| MailError::Delivery)
        })
    }
}

fn header_line(value: &str) -> Result<(), MailError> {
    if value.contains(['\r', '\n']) {
        return Err(MailError::Message);
    }
    Ok(())
}

fn smtp_mailbox(address: EmailAddress) -> Result<Mailbox, MailError> {
    if let Some(name) = &address.name {
        header_line(name)?;
    }
    header_line(&address.address)?;
    let mailbox = address.address.parse().map_err(|_| MailError::Message)?;
    Ok(Mailbox::new(address.name, mailbox))
}

fn smtp_message(message: EmailMessage) -> Result<Message, MailError> {
    assemble(message, false)
}

fn assemble(message: EmailMessage, keep_bcc: bool) -> Result<Message, MailError> {
    header_line(&message.subject)?;
    let mut builder = Message::builder()
        .from(smtp_mailbox(message.from)?)
        .subject(message.subject);
    for recipient in message.to {
        builder = builder.to(smtp_mailbox(recipient)?);
    }
    for recipient in message.cc {
        builder = builder.cc(smtp_mailbox(recipient)?);
    }
    for recipient in message.bcc {
        builder = builder.bcc(smtp_mailbox(recipient)?);
    }
    for reply in message.reply_to {
        builder = builder.reply_to(smtp_mailbox(reply)?);
    }
    if keep_bcc {
        builder = builder.keep_bcc();
    }
    match message.html_body {
        Some(html) => builder.multipart(MultiPart::alternative_plain_html(message.text_body, html)),
        None => builder.singlepart(SinglePart::plain(message.text_body)),
    }
    .map_err(|_| MailError::Message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Driver {
    Smtp,
    Sendmail,
    Array,
    Log,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encryption {
    Wrapper,
    StartTls,
    None,
}

/// Translates BookStack and Laravel mail keys. Not printable because it may
/// hold SMTP credentials.
pub struct MailConfig {
    driver: Driver,
    sendmail: Option<SendmailTransport>,
    host: String,
    port: u16,
    encryption: Encryption,
    credentials: Option<(String, String)>,
    from: EmailAddress,
}

impl MailConfig {
    /// Parses values from a configuration lookup. BookStack's `MAIL_DRIVER`
    /// and `MAIL_FROM` are accepted alongside Laravel's newer names.
    ///
    /// The default is implicit TLS on port 465 and required STARTTLS elsewhere.
    /// Explicit `smtps` always uses implicit TLS and `starttls` always requires
    /// STARTTLS. Plaintext SMTP is allowed only for a loopback relay without credentials.
    pub fn from_env<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, MailError> {
        let value = |key| get(key).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"));
        let driver = match value("MAIL_MAILER")
            .or_else(|| value("MAIL_DRIVER"))
            .unwrap_or("smtp")
        {
            "smtp" => Driver::Smtp,
            "sendmail" => Driver::Sendmail,
            "array" => Driver::Array,
            "log" => Driver::Log,
            _ => return Err(MailError::Config("MAIL_MAILER/MAIL_DRIVER")),
        };
        let sendmail = (driver == Driver::Sendmail)
            .then(|| SendmailTransport::new(get("MAIL_SENDMAIL_COMMAND").unwrap_or("/usr/sbin/sendmail -bs")))
            .transpose()?;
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
        let loopback = host.eq_ignore_ascii_case("localhost") || matches!(host.as_str(), "127.0.0.1" | "::1");
        let encryption = match (value("MAIL_ENCRYPTION"), port) {
            (Some("smtps" | "ssl" | "tls") | None, 465) | (Some("smtps"), _) => Encryption::Wrapper,
            (Some("tls" | "ssl" | "starttls") | None, _) => Encryption::StartTls,
            (Some("none"), _) if driver != Driver::Smtp || (loopback && credentials.is_none()) => {
                Encryption::None
            }
            _ => return Err(MailError::Config("MAIL_ENCRYPTION")),
        };
        if driver == Driver::Smtp
            && value("MAIL_VERIFY_SSL").is_some_and(|s| matches!(s, "false" | "(false)" | "0"))
        {
            return Err(MailError::Config("MAIL_VERIFY_SSL"));
        }
        let address = value("MAIL_FROM_ADDRESS")
            .or_else(|| value("MAIL_FROM"))
            .unwrap_or("bookstack@example.com");
        header_line(address).map_err(|_| MailError::Config("MAIL_FROM_ADDRESS/MAIL_FROM"))?;
        let address: lettre::Address = address
            .parse()
            .map_err(|_| MailError::Config("MAIL_FROM_ADDRESS/MAIL_FROM"))?;
        let name = value("MAIL_FROM_NAME").unwrap_or("BookStack");
        header_line(name).map_err(|_| MailError::Config("MAIL_FROM_NAME"))?;
        let from = EmailAddress {
            address: address.to_string(),
            name: Some(name.to_owned()),
        };
        Ok(Self {
            driver,
            sendmail,
            host,
            port,
            encryption,
            credentials,
            from,
        })
    }

    /// Builds a plain text message using the configured From address.
    pub fn message(&self, to: &str, subject: &str, body: String) -> Result<EmailMessage, MailError> {
        header_line(to)?;
        header_line(subject)?;
        let to: Mailbox = to.parse().map_err(|_| MailError::Message)?;
        Ok(EmailMessage {
            from: self.from.clone(),
            to: vec![EmailAddress {
                address: to.email.to_string(),
                name: to.name,
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            subject: subject.to_owned(),
            text_body: body,
            html_body: None,
        })
    }

    /// Builds the selected transport. This does not open a connection.
    pub fn transport(&self) -> Result<Box<dyn MailTransport>, MailError> {
        match self.driver {
            Driver::Array => Ok(Box::new(ArrayTransport::default())),
            Driver::Sendmail => self
                .sendmail
                .clone()
                .map(|transport| Box::new(transport) as Box<dyn MailTransport>)
                .ok_or(MailError::Config("MAIL_SENDMAIL_COMMAND")),
            Driver::Log => Ok(Box::new(LogTransport)),
            Driver::Smtp => {
                let params =
                    || TlsParameters::new(self.host.clone()).map_err(|_| MailError::Config("MAIL_HOST"));
                let tls = match self.encryption {
                    Encryption::Wrapper => Tls::Wrapper(params()?),
                    Encryption::StartTls => Tls::Required(params()?),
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
        assert_eq!(messages[0].from.name.as_deref(), Some("Wiki"));
        assert_eq!(messages[0].from.address, "wiki@example.test");
        assert_eq!(messages[0].to[0].address, "reader@example.test");
        assert_eq!(messages[0].subject, "Example");
        assert_eq!(messages[0].text_body, "Test message");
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

    #[test]
    fn unauthenticated_remote_smtp_requires_tls() -> Result<(), MailError> {
        let smtp = |host, encryption| {
            MailConfig::from_env(|key| match key {
                "MAIL_HOST" => Some(host),
                "MAIL_ENCRYPTION" => encryption,
                _ => None,
            })
        };
        assert!(matches!(
            smtp("smtp.example.test", Some("none")),
            Err(MailError::Config("MAIL_ENCRYPTION"))
        ));
        for loopback in ["localhost", "127.0.0.1", "::1"] {
            assert!(smtp(loopback, Some("none"))?.encryption == Encryption::None);
        }
        for (setting, expected) in [
            (None, Encryption::StartTls),
            (Some("tls"), Encryption::StartTls),
            (Some("starttls"), Encryption::StartTls),
            (Some("smtps"), Encryption::Wrapper),
        ] {
            assert!(smtp("smtp.example.test", setting)?.encryption == expected);
        }
        Ok(())
    }

    #[test]
    fn smtp_assembles_multipart_and_keeps_bcc_out_of_headers() -> Result<(), MailError> {
        let config = MailConfig::from_env(|_| None)?;
        let mut email = config.message("Reader <reader@example.test>", "Example", "test message".into())?;
        let address = |address: &str| EmailAddress {
            address: address.into(),
            name: None,
        };
        email.cc.push(address("copy@example.test"));
        email.bcc.push(address("hidden@example.test"));
        email.reply_to.push(address("reply@example.test"));
        email.html_body = Some("<p>test message</p>".into());
        let message = smtp_message(email)?;
        let formatted = String::from_utf8(message.formatted()).map_err(|_| MailError::Message)?;
        for header in [
            "To: Reader <reader@example.test>",
            "Cc: copy@example.test",
            "Reply-To: reply@example.test",
            "Content-Type: multipart/alternative",
        ] {
            assert!(formatted.contains(header));
        }
        assert!(!formatted.contains("hidden@example.test"));
        let hidden = "hidden@example.test".parse().map_err(|_| MailError::Message)?;
        assert!(message.envelope().to().contains(&hidden));
        Ok(())
    }

    #[test]
    fn smtp_rejects_header_newlines_even_in_direct_messages() -> Result<(), MailError> {
        let config = MailConfig::from_env(|_| None)?;
        let mut email = config.message("reader@example.test", "Example", "test message".into())?;
        email.subject = "Example\r\nX-Injected: yes".into();
        assert!(matches!(smtp_message(email), Err(MailError::Message)));

        let mut email = config.message("reader@example.test", "Example", "test message".into())?;
        email.from.name = Some("Wiki\nX-Injected: yes".into());
        assert!(matches!(smtp_message(email), Err(MailError::Message)));
        Ok(())
    }
}
