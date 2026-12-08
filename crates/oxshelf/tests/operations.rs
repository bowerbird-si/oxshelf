//! Exercises the installed process without assuming a source tree or database.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
    time::Duration,
};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oxshelf"));
    command.env_clear();
    command
}

#[test]
fn version_needs_no_deployment() -> Result<(), Box<dyn std::error::Error>> {
    let empty = tempfile::tempdir()?;
    for flag in ["--version", "-V"] {
        let output = binary()
            .current_dir(empty.path())
            .env("OXSHELF_DATA_DIR", empty.path().join("not-created"))
            .env("APP_URL", "definitely invalid")
            .arg(flag)
            .output()?;
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("oxshelf {}\n", oxshelf::version())
        );
        assert!(output.stderr.is_empty());
    }
    assert_eq!(empty.path().read_dir()?.count(), 0);
    Ok(())
}

#[test]
fn healthcheck_uses_the_data_dir_mount_and_loopback_http_status() -> Result<(), Box<dyn std::error::Error>> {
    let cwd = tempfile::tempdir()?;
    let data = tempfile::tempdir()?;
    for (status, code) in [("200 OK", 0), ("500 Internal Server Error", 1), ("302 Found", 1)] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        std::fs::write(
            data.path().join(".env"),
            format!("APP_URL=https://localhost/wiki\nOXSHELF_LISTEN=0.0.0.0:{port}\n"),
        )?;
        let child = binary()
            .current_dir(cwd.path())
            .env("OXSHELF_DATA_DIR", data.path())
            .arg("--healthcheck")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        // Bound accept as well so a regression in address selection can't hang the test.
        listener.set_nonblocking(true)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut child = child;
        let mut connection = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => {
                    let _ = child.kill();
                    let output = child.wait_with_output()?;
                    return Err(format!(
                        "probe did not connect: {error}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    )
                    .into());
                }
            }
        };
        connection.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut reader = BufReader::new(&mut connection);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        assert_eq!(line, "GET /wiki/status HTTP/1.1\r\n");
        while line != "\r\n" {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Err("truncated HTTP request".into());
            }
        }
        write!(
            connection,
            "HTTP/1.1 {status}\r\nLocation: /wiki/status\r\nContent-Length: 0\r\n\r\n"
        )?;
        let output = child.wait_with_output()?;
        assert_eq!(output.status.code(), Some(code));
        assert_eq!(output.stderr.is_empty(), code == 0);
    }
    Ok(())
}
