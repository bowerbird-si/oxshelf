//! OxShelf command-line entrypoint.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oxshelf_core::config::OxShelfConfig;
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const DEFAULT_LISTEN: &str = "127.0.0.1:8080";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if matches!(arguments.as_slice(), [flag] if matches!(flag.as_str(), "--version" | "-V")) {
        println!("oxshelf {}", oxshelf::version());
        return Ok(());
    }
    run(arguments)
}

#[tokio::main]
async fn run(arguments: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(arguments.as_slice(), [flag] if matches!(flag.as_str(), "help" | "--help" | "-h")) {
        oxshelf::cli::help(io::stdout().lock())?;
        return Ok(());
    }
    if let [command, rest @ ..] = arguments.as_slice()
        && command == "migrate-db"
    {
        let code = oxshelf::cli::run_migrate_db(rest, &mut io::stdout(), &mut io::stderr()).await?;
        if code != 0 {
            std::process::exit(i32::from(code));
        }
        return Ok(());
    }
    let data_dir = std::env::var_os("OXSHELF_DATA_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    if arguments.as_slice() == ["--healthcheck"] {
        let result = async {
            let config = OxShelfConfig::load(data_dir.join(".env"))?;
            healthcheck(&config).await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        }
        .await;
        if let Err(error) = result {
            eprintln!("healthcheck: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let [command, rest @ ..] = arguments.as_slice()
        && command == "theme-migrate"
        && !matches!(rest, [flag] if matches!(flag.as_str(), "--help" | "-h"))
    {
        if !oxshelf::cli::theme_preflight(rest, &data_dir, io::stdout().lock()).map_err(io::Error::other)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    let config = OxShelfConfig::load(data_dir.join(".env"))?;
    if !(arguments.is_empty() || matches!(arguments.as_slice(), [command] if command == "serve")) {
        let code = oxshelf::cli::run_stdio(&arguments, &config, &data_dir)
            .await
            .map_err(io::Error::other)?;
        if code != 0 {
            std::process::exit(i32::from(code));
        }
        return Ok(());
    }
    config.validate_server_transport()?;
    let _telemetry = oxshelf::init_telemetry(&config)?;
    let (database, _) = oxshelf::boot_database(&config).await?;
    oxshelf::validate_server_auth(&config, &database).await?;
    if let Some(warning) = oxshelf::startup_mfa_warning(&config, &database).await {
        eprintln!("{warning}");
    }
    for warning in oxshelf::startup_dump_warnings(&config) {
        eprintln!("{warning}");
    }
    let root = &data_dir;
    let services = oxshelf::Services::load(&config, root)?;
    let address = config.get("OXSHELF_LISTEN").unwrap_or(DEFAULT_LISTEN);
    let address = address.to_owned();
    let app = oxshelf::WebApp::new(config, database, services, root)?;
    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("OxShelf listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        oxshelf::web_router(app).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    drop(_telemetry);
    Ok(())
}

fn healthcheck_target(listen: &str) -> io::Result<SocketAddr> {
    let mut target: SocketAddr = listen.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "OXSHELF_LISTEN must be a socket address",
        )
    })?;
    match target.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => target.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => target.set_ip(Ipv6Addr::LOCALHOST.into()),
        ip if ip.is_loopback() => {}
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "OXSHELF_LISTEN must be loopback or wildcard",
            ));
        }
    }
    Ok(target)
}

async fn healthcheck(config: &OxShelfConfig) -> io::Result<()> {
    let target = healthcheck_target(config.get("OXSHELF_LISTEN").unwrap_or(DEFAULT_LISTEN))?;
    let request = format!(
        "GET {}/status HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n",
        config.mount_path()
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut connection = tokio::net::TcpStream::connect(target).await?;
        connection.write_all(request.as_bytes()).await?;
        let mut line = Vec::new();
        BufReader::new(connection.take(4096))
            .read_until(b'\n', &mut line)
            .await?;
        if let Some(line) = line.strip_suffix(b"\r\n")
            && (line.starts_with(b"HTTP/1.1 200 ") || line.starts_with(b"HTTP/1.0 200 "))
        {
            return Ok(());
        }
        Err(io::Error::other("expected HTTP 200 from /status"))
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "/status probe timed out"))?
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_healthcheck_targets_become_loopback() -> io::Result<()> {
        assert_eq!(healthcheck_target("0.0.0.0:8080")?.to_string(), "127.0.0.1:8080");
        assert_eq!(healthcheck_target("[::]:8080")?.to_string(), "[::1]:8080");
        assert_eq!(healthcheck_target("127.0.0.2:17")?.to_string(), "127.0.0.2:17");
        for bad in ["localhost:8080", "192.0.2.1:8080", "[2001:db8::1]:8080"] {
            assert!(healthcheck_target(bad).is_err());
        }
        Ok(())
    }
}
