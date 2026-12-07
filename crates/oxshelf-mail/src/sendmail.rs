use crate::{EmailMessage, MailError, MailTransport, SendFuture, assemble};
use lettre::Message;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const DELIVERY_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Local Sendmail delivery via direct process execution.
///
/// ```
/// use oxshelf_mail::SendmailTransport;
/// let transport = SendmailTransport::new("/usr/sbin/sendmail -bs")?;
/// # Ok::<(), oxshelf_mail::MailError>(())
/// ```
#[derive(Clone)]
pub struct SendmailTransport {
    executable: String,
    args: Vec<String>,
}

impl SendmailTransport {
    /// Parses space/tab-separated literal arguments. Shell syntax and quoting are not supported.
    pub fn new(command: &str) -> Result<Self, MailError> {
        let invalid = MailError::Config("MAIL_SENDMAIL_COMMAND");
        if command.chars().any(|ch| ch.is_control() && ch != '\t')
            || command.contains([';', '&', '|', '<', '>', '`', '$', '(', ')', '\'', '"', '\\'])
        {
            return Err(invalid);
        }
        let mut words = command.split_ascii_whitespace();
        let executable = words
            .next()
            .filter(|word| !word.starts_with('-'))
            .ok_or(invalid)?;
        Ok(Self {
            executable: executable.to_owned(),
            args: words.map(str::to_owned).collect(),
        })
    }

    async fn deliver(&self, email: EmailMessage) -> Result<(), MailError> {
        let bs = self.args.iter().any(|arg| arg == "-bs");
        let extract_recipients = !bs && self.args.iter().any(|arg| arg == "-t");
        // In -t mode sendmail extracts Bcc from the input, then strips that header.
        let message = assemble(email, extract_recipients)?;
        let from = message.envelope().from().ok_or(MailError::Message)?;
        let mut command = Command::new(&self.executable);
        command
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(if bs { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if extract_recipients {
            if !self.args.iter().any(|arg| matches!(arg.as_str(), "-i" | "-oi")) {
                command.arg("-i");
            }
            if !self.args.iter().any(|arg| arg.starts_with("-f")) {
                command.args(["-f", from.as_ref()]);
            }
        } else if !bs {
            command.args(["-i", "-f", from.as_ref(), "--"]);
            command.args(message.envelope().to().iter().map(AsRef::<str>::as_ref));
        }
        let mut child = command.spawn().map_err(|_| MailError::Delivery)?;
        let mut input = child.stdin.take().ok_or(MailError::Delivery)?;
        if bs {
            let mut output = BufReader::new(child.stdout.take().ok_or(MailError::Delivery)?);
            timeout(DELIVERY_TIMEOUT, dialogue(&mut input, &mut output, &message))
                .await
                .map_err(|_| MailError::Delivery)??;
            // The final DATA 250 is the delivery boundary. Shutdown is best effort
            // and has a separate deadline so a queued message is never retried for it.
            if timeout(SHUTDOWN_TIMEOUT, async {
                if write(&mut input, b"QUIT\r\n").await.is_ok() {
                    let _ = reply(&mut output, &[b"221"]).await;
                }
                drop(input);
                let _ = child.wait().await;
            })
            .await
            .is_err()
            {
                let _ = child.start_kill();
            }
            return Ok(());
        }
        timeout(DELIVERY_TIMEOUT, async {
            write(&mut input, &message.formatted()).await?;
            drop(input);
            if child.wait().await.map_err(|_| MailError::Delivery)?.success() {
                Ok(())
            } else {
                Err(MailError::Delivery)
            }
        })
        .await
        .map_err(|_| MailError::Delivery)?
    }
}

impl MailTransport for SendmailTransport {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        Box::pin(self.deliver(message))
    }
}

async fn write(out: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> Result<(), MailError> {
    out.write_all(bytes).await.map_err(|_| MailError::Delivery)
}

// Bound both line size and the number of continuation lines. Never surface their content.
async fn reply(input: &mut (impl AsyncBufRead + Unpin), expected: &[&[u8; 3]]) -> Result<(), MailError> {
    use tokio::io::AsyncReadExt as _;
    let mut line = Vec::new();
    let mut previous = None;
    for _ in 0..100 {
        line.clear();
        (&mut *input)
            .take(512)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| MailError::Delivery)?;
        let Some((code, rest)) = line.split_at_checked(3) else {
            return Err(MailError::Delivery);
        };
        if !line.ends_with(b"\r\n")
            || !expected.iter().any(|allowed| code == allowed.as_slice())
            || previous.is_some_and(|prior| code != prior)
        {
            return Err(MailError::Delivery);
        }
        previous = Some([code[0], code[1], code[2]]);
        match rest {
            [b'-', ..] => {}
            [b' ', ..] | b"\r\n" => return Ok(()),
            _ => return Err(MailError::Delivery),
        }
    }
    Err(MailError::Delivery)
}

async fn dialogue(
    out: &mut (impl AsyncWrite + Unpin),
    input: &mut (impl AsyncBufRead + Unpin),
    message: &Message,
) -> Result<(), MailError> {
    reply(input, &[b"220"]).await?;
    write(out, b"EHLO localhost\r\n").await?;
    reply(input, &[b"250"]).await?;
    let from = message.envelope().from().ok_or(MailError::Message)?;
    write(out, format!("MAIL FROM:<{from}>\r\n").as_bytes()).await?;
    reply(input, &[b"250"]).await?;
    for to in message.envelope().to() {
        write(out, format!("RCPT TO:<{to}>\r\n").as_bytes()).await?;
        reply(input, &[b"250", b"251"]).await?;
    }
    write(out, b"DATA\r\n").await?;
    reply(input, &[b"354"]).await?;
    let bytes = message.formatted();
    let mut stuffed = Vec::with_capacity(bytes.len() + 5);
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(b".") {
            stuffed.push(b'.');
        }
        stuffed.extend_from_slice(line);
    }
    if !stuffed.ends_with(b"\r\n") {
        stuffed.extend_from_slice(b"\r\n");
    }
    stuffed.extend_from_slice(b".\r\n");
    write(out, &stuffed).await?;
    reply(input, &[b"250"]).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{EmailAddress, MailConfig};
    use std::{fs, os::unix::fs::PermissionsExt};

    fn fixture(directory: &tempfile::TempDir, body: &str) -> std::io::Result<String> {
        let executable = directory.path().join("sendmail");
        fs::write(&executable, format!("#!/bin/sh\nset -eu\n{body}"))?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        Ok(executable.display().to_string())
    }

    fn email() -> Result<EmailMessage, MailError> {
        let config = MailConfig::from_env(|_| None)?;
        let mut email = config.message("reader@example.test", "Hi", "Line\r\n.dot\r\n".into())?;
        email.bcc.push(EmailAddress {
            address: "blind@example.test".into(),
            name: None,
        });
        Ok(email)
    }

    #[tokio::test]
    async fn pipes_stdin_and_envelope_args() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let exe = fixture(
            &dir,
            r#"
[ "$1" = '-i' ] && [ "$2" = '-f' ] && [ "$3" = 'bookstack@example.com' ] &&
[ "$4" = '--' ] && [ "$5" = 'reader@example.test' ] && [ "$6" = 'blind@example.test' ] || exit 1
body=$(cat)
case "$body" in *'blind@example.test'*) exit 1 ;; esac
case "$body" in *'.dot'*) exit 0 ;; *) exit 1 ;; esac
"#,
        )?;
        let config = MailConfig::from_env(|key| match key {
            "MAIL_DRIVER" => Some("sendmail"),
            "MAIL_SENDMAIL_COMMAND" => Some(&exe),
            _ => None,
        })?;
        config.transport()?.send(email()?).await?;

        let exe = fixture(
            &dir,
            r#"
case "$*" in
    '-t -i -f bookstack@example.com'|'-t -oi -fexplicit@example.test'|'-t -i -f explicit@example.test') ;;
    *) exit 1 ;;
esac
body=$(cat)
case "$body" in *'Bcc: blind@example.test'*) ;; *) exit 1 ;; esac
needle=$(printf 'Before\r\n.\r\nAfter\r')
case "$body" in *"$needle"*) ;; *) exit 1 ;; esac
"#,
        )?;
        let mut dotted = email()?;
        dotted.text_body = "Before\r\n.\r\nAfter\r\n".into();
        for args in [
            "-t",
            "-t -oi -fexplicit@example.test",
            "-t -i -f explicit@example.test",
        ] {
            SendmailTransport::new(&format!("{exe} {args}"))?
                .send(dotted.clone())
                .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn bs_dialogue_handles_multiline_and_dot_stuffing() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let exe = fixture(
            &dir,
            r#"
[ "$1" = '-bs' ] || exit 1
cr=$(printf '\r')
read_line() { IFS= read -r line; [ "$line" = "$1$cr" ]; }
printf '220 ready\r\n'
read_line 'EHLO localhost'
printf '250-localhost\r\n250 ok\r\n'
read_line 'MAIL FROM:<bookstack@example.com>'
printf '250 ok\r\n'
read_line 'RCPT TO:<reader@example.test>'
printf '251 forward\r\n'
read_line 'RCPT TO:<blind@example.test>'
printf '250 ok\r\n'
read_line 'DATA'
printf '354 go ahead\r\n'
dotted=no
while IFS= read -r line; do
    case "$line" in
        *'blind@example.test'*) exit 1 ;;
        "..dot$cr") dotted=yes ;;
        ".$cr") break ;;
    esac
done
[ "$dotted" = yes ] || exit 1
printf '250 accepted\r\n'
read_line 'QUIT'
printf '221 bye\r\n'
"#,
        )?;
        let config = MailConfig::from_env(|key| match key {
            "MAIL_MAILER" => Some("sendmail"),
            _ => None,
        })?;
        assert_eq!(config.sendmail.ok_or("transport")?.args, ["-bs"]);
        SendmailTransport::new(&format!("{exe} -bs"))?
            .send(email()?)
            .await?;
        let exe = fixture(&dir, "printf '550 rejected\\r\\n'")?;
        assert!(matches!(
            SendmailTransport::new(&format!("{exe} -bs"))?
                .send(email()?)
                .await,
            Err(MailError::Delivery)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn bs_requires_354_and_only_data_acceptance_counts() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        for (data_code, final_code, accepted) in [(300, 250, false), (354, 550, false), (354, 250, true)] {
            let exe = fixture(
                &dir,
                &format!(
                    r#"
cr=$(printf '\r')
printf '220 ready\r\n'
IFS= read -r line
printf '250 hello\r\n'
IFS= read -r line
printf '250 sender\r\n'
IFS= read -r line
printf '251 forwarding\r\n'
IFS= read -r line
printf '250 recipient\r\n'
IFS= read -r line
[ "$line" = "DATA$cr" ] || exit 1
printf '{data_code} data\r\n'
while IFS= read -r line; do
    if [ "$line" = ".$cr" ]; then
        printf '{final_code} result\r\n'
        exit 1
    fi
done
exit 1
"#
                ),
            )?;
            let result = SendmailTransport::new(&format!("{exe} -bs"))?
                .deliver(email()?)
                .await;
            if accepted {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(MailError::Delivery)));
            }
        }
        Ok(())
    }

    #[test]
    fn rejects_empty_and_shell_commands() {
        for command in [
            "", "  ", "-bs", "a\0", "a\nb", "a\rb", "a;b", "a&b", "a|b", "a>b", "a<b", "a`b", "a$b", "a(b)",
            "a 'b'",
        ] {
            assert!(matches!(
                SendmailTransport::new(command),
                Err(MailError::Config("MAIL_SENDMAIL_COMMAND"))
            ));
        }
    }
}
