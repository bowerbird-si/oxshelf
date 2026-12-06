//! OxShelf command-line entrypoint.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oxshelf_core::config::OxShelfConfig;
use std::{io, path::Path};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let command = match arguments.as_slice() {
        [] => "serve",
        [command] if matches!(command.as_str(), "migrate" | "serve") => command,
        _ => return Err(io::Error::other("usage: oxshelf [serve|migrate]").into()),
    };
    let config = OxShelfConfig::load(".env")?;
    if command == "migrate" {
        let (_, baseline) = oxshelf::boot_database(&config).await?;
        println!("{baseline:?}");
        return Ok(());
    }

    let _database = oxshelf::boot_database(&config).await?;
    let _services = oxshelf::Services::load(&config, Path::new("."))?;
    let app = oxshelf::application(&config)?;
    app.boot()
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let address = config.get("OXSHELF_LISTEN").unwrap_or("127.0.0.1:8080");
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("OxShelf listening on {}", listener.local_addr()?);
    axum::serve(listener, app.into_router()).await?;
    Ok(())
}
