pub mod fixture;
mod mysql;

pub use fixture::{Fixture, Result};

pub async fn live<T, Fut>(test: T) -> Result
where
    T: FnOnce(std::sync::Arc<Fixture>) -> Fut,
    Fut: std::future::Future<Output = Result> + Send + 'static,
{
    let Some(url) = mysql::test_url()? else {
        return Ok(());
    };
    let fixture = Fixture::connect(&url, mysql::unique_prefix()?).await?;
    fixture.install().await?;
    let fixture = std::sync::Arc::new(fixture);
    // A panic in an assertion must still drop this fixture's tables.
    let result = tokio::spawn(test(fixture.clone())).await;
    fixture.cleanup().await?;
    result?
}
