use super::*;
use crate::{
    db::{DbKind, DbPool},
    entities::ContainerInput,
    schema,
};
use futures_util::FutureExt;
use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::Arc,
};
use tokio::sync::Notify;

mod multi_engine {
    use crate as oxshelf_core;
    include!("../../tests/common/multi_engine.rs");
}

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

tokio::task_local! {
    pub(super) static AFTER_CLAIM_READ: std::cell::RefCell<Option<(Arc<Notify>, Arc<Notify>)>>;
}

async fn torn(kind: DbKind) -> Result {
    let ns = multi_engine::Namespace::create_with_prefix(kind).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 4).await?;
    let result = AssertUnwindSafe(async {
        let prefix = ns.prefix("reviewread_")?;
        schema::migrate_db(&pool, &prefix).await?;
        let repo = Repository::new(pool.clone(), prefix);
        let actor = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &actor,
                &ContainerInput {
                    name: "Manual",
                    ..Default::default()
                },
            )
            .await?;
        let folder = tempfile::tempdir()?;
        std::fs::write(folder.path().join("page.md"), "# Page")?;
        let opts = Options::default();
        let mirror = || run(&repo, &actor, &book.entity.slug, folder.path(), &opts);
        let observed = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let (second, first) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(
                AFTER_CLAIM_READ.scope(
                    std::cell::RefCell::new(Some((observed.clone(), resume.clone()))),
                    mirror()
                ),
                async {
                    observed.notified().await;
                    let first = mirror().await;
                    resume.notify_one();
                    first
                }
            )
        })
        .await?;
        assert!(first?.claimed);
        assert!(second.is_ok(), "same-key repeat should converge, got {second:?}");
        let second = second?;
        assert!(!second.claimed);
        assert_eq!(second.pages.unchanged, 1);
        Ok(())
    })
    .catch_unwind()
    .await;
    multi_engine::close(&pool).await;
    ns.clean().await?;
    result.unwrap_or_else(|p| resume_unwind(p))
}
#[tokio::test]
async fn mixed_sqlite() -> Result {
    torn(DbKind::Sqlite).await
}
#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn mixed_postgres() -> Result {
    torn(DbKind::Postgres).await
}
#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn mixed_mariadb() -> Result {
    torn(DbKind::MariaDb).await
}
