//! Configures OxShelf and shows the health URL without opening a DB connection.

use oxshelf_core::config::OxShelfConfig;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test/kb")])?;
    println!("OxShelf {} at {}", oxshelf::version(), config.url(&["status"])?);
    Ok(())
}
