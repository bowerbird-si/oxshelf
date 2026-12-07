//! M3c resolver policy, inherited watches and persistent queue behavior.

mod common;

use common::{Result, live};
use oxshelf_core::{
    entities::ContainerInput,
    jobs::{JobQueue, JobWorker},
    models::{EntityKey, EntityType},
    notifications::EntityWatchers,
    ssr::{SsrError, SsrUrlValidator},
};
use oxshelf_mail::{
    ArrayTransport, EmailMessage, LogTransport, MailConfig, MailError, MailTransport, SendFuture,
};
use sqlx::AssertSqlSafe;

#[tokio::test]
async fn resolver_rules_allow_explicit_hosts_and_deny_nonpublic_addresses() -> Result {
    let wildcard = SsrUrlValidator::new("*", false);
    for host in [
        "127.1.2.3",
        "10.1.2.3",
        "172.31.0.1",
        "192.168.3.4",
        "169.254.1.2",
        "100.64.5.6",
        "0.1.2.3",
        "192.0.0.9",
        "192.0.2.1",
        "198.18.1.2",
        "198.51.100.1",
        "203.0.113.1",
        "224.1.2.3",
        "255.255.255.255",
        "[::1]",
        "[::]",
        "[fc00::3]",
        "[fe80::4]",
        "[ff00::1]",
        "[2001:db8::1]",
        "[::ffff:127.0.0.1]",
        "[::127.0.0.1]",
    ] {
        assert!(
            matches!(
                wildcard.validate(&format!("http://{host}/hook")).await,
                Err(SsrError::Address)
            ),
            "{host}"
        );
    }
    assert!(matches!(
        wildcard.validate("http://x%2Fy/a").await,
        Err(SsrError::Url)
    ));
    assert!(matches!(
        wildcard.validate("file:///etc/hosts").await,
        Err(SsrError::Url)
    ));
    let validator = SsrUrlValidator::new("HTTP://127.*:8080/hooks/ http://127.0.0.1:8080/allowed/*", false);
    assert!(matches!(
        validator.validate("http://127.0.0.1:8080/hooks/sink").await,
        Err(SsrError::Address)
    ));
    assert!(matches!(
        validator
            .validate("http://127.0.0.1:8080/hooks_other?x=/hooks")
            .await,
        Err(SsrError::Pattern)
    ));
    let (_, addresses) = validator
        .validate("http://example.test:user@127.0.0.1:8080/allowed/x?foo=/bar#x")
        .await?;
    assert_eq!(addresses, ["127.0.0.1:8080".parse()?]);
    let (_, addresses) = SsrUrlValidator::new("*", true)
        .validate("http://localhost:4321/")
        .await?;
    assert!(!addresses.is_empty());
    assert!(
        addresses
            .iter()
            .all(|addr| addr.ip().is_loopback() && addr.port() == 4321)
    );
    let (_, addresses) = wildcard.validate("https://8.8.8.8/").await?;
    assert_eq!(addresses, ["8.8.8.8:443".parse()?]);
    Ok(())
}

#[tokio::test]
async fn watches_override_ancestors_and_reenable_after_parent_ignore() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Book",
                    ..Default::default()
                },
            )
            .await?;
        let chapter = f
            .repo
            .create_chapter(
                &admin,
                book.entity.key.id,
                &ContainerInput {
                    name: "Chapter",
                    ..Default::default()
                },
            )
            .await?;
        let page = f
            .repo
            .create_page(
                &admin,
                book.entity.key.id,
                Some(chapter.entity.key.id),
                &oxshelf_core::revisions::PageInput {
                    name: Some("Page"),
                    ..Default::default()
                },
            )
            .await?;
        let watches = f.table("watches");
        for (user, key, level) in [
            (21, book.entity.key, 3),
            (21, chapter.entity.key, 2),
            (21, page.entity.key, 0),
            (22, book.entity.key, 0),
            (22, page.entity.key, 3),
            (23, book.entity.key, 3),
            (23, chapter.entity.key, 2),
        ] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {watches} (user_id,watchable_id,watchable_type,level) VALUES (?,?,?,?)"
            )))
            .bind(user)
            .bind(key.id)
            .bind(key.kind.as_str())
            .bind(level)
            .execute(&f.pool)
            .await?;
        }
        let entity = f
            .repo
            .entity(EntityKey::new(page.entity.key.id, EntityType::Page))
            .await?
            .ok_or("page")?;
        let watchers = EntityWatchers::load(&f.repo, &entity).await?;
        assert!(watchers.is_ignoring(21));
        assert!(!watchers.is_ignoring(22));
        assert_eq!(watchers.watcher_ids(2).collect::<Vec<_>>(), [22, 23]);
        assert_eq!(watchers.watcher_ids(3).collect::<Vec<_>>(), [22]);
        Ok(())
    })
    .await
}

struct Reject;
impl MailTransport for Reject {
    fn send(&self, _: EmailMessage) -> SendFuture<'_> {
        Box::pin(async { Err(MailError::Delivery) })
    }
}

#[tokio::test]
async fn queue_reserves_once_and_retries_until_terminal_failure() -> Result {
    live(|f| async move {
        let config = MailConfig::from_env(|key| (key == "MAIL_DRIVER").then_some("array"))?;
        let message = config.message("reader@example.test", "Test subject", "Test body".to_owned())?;
        let queue = JobQueue::new(&f.repo);
        queue.enqueue_mail(message.clone()).await?;
        let dest = ArrayTransport::default();
        let validator = SsrUrlValidator::new("*", false);
        let worker = JobWorker::new(&f.repo, &validator, &dest);
        let (one, two) = tokio::join!(worker.run_next(), worker.run_next());
        assert_ne!(one?, two?);
        assert!(dest.take()? == [message.clone()]);
        assert_eq!(worker.drain(10).await?, 0);

        let bad = JobWorker::new(&f.repo, &validator, &Reject);
        let jobs = f.table("jobs");
        let failed = f.table("failed_jobs");
        let id = queue.enqueue_mail(message).await?;
        for attempt in 1..=3u8 {
            assert!(bad.run_next().await?);
            assert!(!bad.run_next().await?);
            if attempt < 3 {
                let row: (u8, Option<u32>, bool) = sqlx::query_as(AssertSqlSafe(format!(
                    "SELECT attempts,reserved_at,available_at>UNIX_TIMESTAMP() FROM {jobs} WHERE id=?"
                )))
                .bind(id)
                .fetch_one(&f.pool)
                .await?;
                assert_eq!(row, (attempt, None, true));
                sqlx::query(AssertSqlSafe(format!(
                    "UPDATE {jobs} SET available_at=0 WHERE id=?"
                )))
                .bind(id)
                .execute(&f.pool)
                .await?;
            }
        }
        let record: (String, String) =
            sqlx::query_as(AssertSqlSafe(format!("SELECT payload,exception FROM {failed}")))
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&record.0)?["kind"],
            "mail"
        );
        assert_eq!(record.1, "Notification mail delivery failed");
        let queue = JobQueue::new(&f.repo);
        queue
            .enqueue_webhook(u32::MAX, serde_json::json!({"event":"page_create"}))
            .await?;
        assert_eq!(
            JobWorker::new(&f.repo, &validator, &LogTransport)
                .drain(10)
                .await?,
            1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pinned_hostname_redirect_cannot_reach_unlisted_internal_address() -> Result {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let origin = format!("http://localhost:{}", addr.port());
    let server = tokio::spawn(async move {
        let (client, _) = listener.accept().await?;
        let mut client = BufReader::new(client);
        loop {
            let mut line = String::new();
            if client.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
        }
        let mut body = [0; 2];
        client.read_exact(&mut body).await?;
        assert_eq!(&body, b"{}");
        client.get_mut().write_all(format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{addr}/blocked\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ).as_bytes()).await
    });
    let config = oxshelf_core::config::OxShelfConfig::from_pairs([(
        "ALLOWED_SSR_HOSTS",
        format!("{origin} *").as_str(),
    )])?;
    let validator = SsrUrlValidator::from_config(&config);
    let (_, sockets) = validator.validate(&origin).await?;
    assert!(sockets.contains(&addr));
    assert!(matches!(
        validator.post_json(&origin, b"{}".to_vec(), 3).await,
        Err(SsrError::Address)
    ));
    server.await??;
    let config = oxshelf_core::config::OxShelfConfig::from_pairs([("OXSHELF_ALLOW_INTERNAL_SSR", "true")])?;
    assert!(
        SsrUrlValidator::from_config(&config)
            .validate(&format!("http://{addr}"))
            .await
            .is_ok()
    );
    Ok(())
}
