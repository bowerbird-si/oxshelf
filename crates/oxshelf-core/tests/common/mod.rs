pub mod fixture;
mod mysql;

pub use fixture::{Fixture, Result};

/// Runs a test in an isolated namespace with the current OxShelf schema.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
/// let admin = repo.user_context(1).await?;
/// # Ok(())
/// # }
/// ```
#[allow(dead_code)]
pub async fn live<T, Fut>(test: T) -> Result
where
    T: FnOnce(std::sync::Arc<Fixture>) -> Fut,
    Fut: std::future::Future<Output = Result> + Send + 'static,
{
    in_namespace(true, test).await
}

// Migration rehearsals deliberately start with the pinned PHP schema.
#[allow(dead_code)]
pub(super) async fn live_bookstack<T, Fut>(test: T) -> Result
where
    T: FnOnce(std::sync::Arc<Fixture>) -> Fut,
    Fut: std::future::Future<Output = Result> + Send + 'static,
{
    in_namespace(false, test).await
}

async fn in_namespace<T, Fut>(oxshelf: bool, test: T) -> Result
where
    T: FnOnce(std::sync::Arc<Fixture>) -> Fut,
    Fut: std::future::Future<Output = Result> + Send + 'static,
{
    let Some(url) = mysql::test_url()? else {
        return Ok(());
    };
    let fixture = Fixture::connect(&url, mysql::unique_prefix()?).await?;
    fixture.install().await?;
    if oxshelf && let Err(error) = fixture.install_oxshelf().await {
        fixture.cleanup().await?;
        return Err(error);
    }
    let fixture = std::sync::Arc::new(fixture);
    // A panic in an assertion must still drop this fixture's tables.
    let result = tokio::spawn(test(fixture.clone())).await;
    fixture.cleanup().await?;
    result?
}
