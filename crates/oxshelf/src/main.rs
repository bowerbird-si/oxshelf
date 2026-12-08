//! OxShelf command-line entrypoint.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oxshelf_core::config::OxShelfConfig;
use std::{io, path::Path};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if matches!(arguments.as_slice(), [flag] if matches!(flag.as_str(), "help" | "--help" | "-h")) {
        oxshelf::cli::help(io::stdout().lock())?;
        return Ok(());
    }
    if let [command, rest @ ..] = arguments.as_slice()
        && command == "theme-migrate"
        && !matches!(rest, [flag] if matches!(flag.as_str(), "--help" | "-h"))
    {
        if !oxshelf::cli::theme_preflight(rest, Path::new("."), io::stdout().lock())
            .map_err(io::Error::other)?
        {
            std::process::exit(1);
        }
        return Ok(());
    }
    let config = OxShelfConfig::load(".env")?;
    if !(arguments.is_empty() || matches!(arguments.as_slice(), [command] if command == "serve")) {
        let code = oxshelf::cli::run(
            &arguments,
            &config,
            Path::new("."),
            None,
            &mut io::BufReader::new(io::stdin()),
            &mut io::stdout(),
            &mut io::stderr(),
        )
        .await
        .map_err(io::Error::other)?;
        if code != 0 {
            std::process::exit(i32::from(code));
        }
        return Ok(());
    }
    config.validate_server_transport()?;
    let (database, _) = oxshelf::boot_database(&config).await?;
    if let Some(warning) = oxshelf::startup_mfa_warning(&config, &database).await {
        eprintln!("{warning}");
    }
    for warning in oxshelf::startup_dump_warnings(&config) {
        eprintln!("{warning}");
    }
    let root = Path::new(".");
    let services = oxshelf::Services::load(&config, root)?;
    let address = config.get("OXSHELF_LISTEN").unwrap_or("127.0.0.1:8080");
    let address = address.to_owned();
    let app = oxshelf::WebApp::new(config, database, services, root)?;
    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("OxShelf listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        oxshelf::web_router(app).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
