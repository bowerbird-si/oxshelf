//! OxShelf command-line entrypoint.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod theme_migrate;

use oxshelf_core::config::OxShelfConfig;
use std::{io, path::Path};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if let [command, rest @ ..] = arguments.as_slice()
        && command == "theme-migrate"
    {
        if !theme_migrate::run(rest, io::stdout().lock())? {
            std::process::exit(1);
        }
        return Ok(());
    }
    let command = match arguments.as_slice() {
        [] => "serve",
        [command] if matches!(command.as_str(), "migrate" | "serve" | "reindex-search") => command,
        _ => {
            return Err(io::Error::other(
                "usage: oxshelf [serve|migrate|reindex-search|theme-migrate --preflight [path] [--json]]",
            )
            .into());
        }
    };
    let config = OxShelfConfig::load(".env")?;
    if command == "migrate" {
        let (_, baseline) = oxshelf::boot_database(&config).await?;
        println!("{baseline:?}");
        return Ok(());
    }

    if command == "serve" {
        config.validate_server_transport()?;
    }
    let (database, _) = oxshelf::boot_database(&config).await?;
    if command == "reindex-search" {
        oxshelf_core::search::SearchIndex::backfill(&database).await?;
        println!("Search index rebuilt.");
        return Ok(());
    }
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
