//! Exercises the mirror through the standalone command and its exit codes.

use std::{
    io,
    path::Path,
    process::{Command, Output},
};

use oxshelf_core::{
    db::{DbKind, DbPool},
    entities::ContainerInput,
    repository::Repository,
    schema::{self, TablePrefix},
};

fn invoke(root: &Path, args: &[&str]) -> io::Result<Output> {
    mirror_command(root, args).output()
}

fn mirror_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oxshelf"));
    command
        .args(args)
        .env("OXSHELF_DATA_DIR", root)
        .env("APP_ENV", "testing")
        .env("APP_URL", "https://wiki.example.test/docs")
        .env("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        .env("DB_CONNECTION", "sqlite")
        .env("DB_DATABASE", root.join("wiki.sqlite"))
        .env("DB_TABLE_PREFIX", "mirror_");
    command
}

#[tokio::test]
async fn mirror_command_reports_changes_and_exit_codes() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix);
    let actor = repo.user_context(1).await?;
    let manual = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Manual",
                ..Default::default()
            },
        )
        .await?;
    let occupied = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Occupied",
                ..Default::default()
            },
        )
        .await?;
    repo.create_draft_page(&actor, occupied.entity.key.id, None)
        .await?;
    let folder = tempfile::tempdir()?;
    std::fs::write(
        folder.path().join("guide.md"),
        "# Guide\n\n[A missing page](missing.md)",
    )?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    let dry = invoke(
        root.path(),
        &["mirror:markdown", path, "--book=manual", "--dry-run", "--json"],
    )?;
    assert_eq!(
        dry.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&dry.stdout)?;
    assert_eq!(report["pages"]["created"], 1);
    assert_eq!(report["unresolved"][0]["kind"], "missing");
    assert_eq!(report["changes"][0]["id"], "new-1");
    assert!(
        repo.list_visible_entities(&actor, oxshelf_core::models::EntityType::Page)
            .await?
            .iter()
            .all(|row| row.book_id != Some(manual.entity.key.id))
    );

    let run = invoke(
        root.path(),
        &["mirror:markdown", path, "--book=manual", "--id-key=slug"],
    )?;
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let text = String::from_utf8(run.stdout)?;
    assert!(text.contains("Pages: 1 created"));
    assert!(text.contains("missing.md"));
    for flags in [
        vec!["--book=unknown"],
        vec!["--book=occupied"],
        vec!["--book=manual"],
        vec!["--book=manual", "--bogus"],
    ] {
        let mut args = vec!["mirror:markdown", path];
        args.extend(flags);
        let failure = invoke(root.path(), &args)?;
        assert_eq!(
            failure.status.code(),
            Some(2),
            "{}",
            String::from_utf8_lossy(&failure.stderr)
        );
    }

    std::fs::write(folder.path().join("bad.md"), "---\nslug: [invalid]\n---\n")?;
    let bad = invoke(
        root.path(),
        &["mirror:markdown", path, "--book=manual", "--id-key=slug"],
    )?;
    assert_eq!(
        bad.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );
    assert!(String::from_utf8_lossy(&bad.stderr).contains("bad.md"));
    let detached = invoke(root.path(), &["mirror:detach", "--book=manual"])?;
    assert_eq!(
        detached.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&detached.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn mirror_reports_the_file_with_unstable_html() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix);
    let actor = repo.user_context(1).await?;
    repo.create_book(
        &actor,
        &ContainerInput {
            name: "Manual",
            ..Default::default()
        },
    )
    .await?;
    let folder = tempfile::tempdir()?;
    // Removing the comment exposes a run of leading BOM characters.
    std::fs::write(
        folder.path().join("draft.md"),
        format!("<!-- draft -->{}Read the instructions.", "\u{feff}".repeat(5)),
    )?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    let failure = invoke(root.path(), &["mirror:markdown", path, "--book=manual"])?;
    let stderr = String::from_utf8_lossy(&failure.stderr);
    assert_eq!(failure.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("draft.md: the HTML sanitizer could not produce a stable version of this page; close any unclosed tags, fix misnested ones, and split very long text, tables or raw HTML blocks"),
        "{stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn mirror_dry_run_reports_every_page_over_the_sanitizer_limits()
-> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_core::db::query_scalar;

    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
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
    std::fs::write(
        folder.path().join("guide.md"),
        "# Guide\n\nRead the instructions.",
    )?;
    // 2,097,151 bytes on disk (passes 2 MiB scan limit) renders to 2,097,158 HTML
    // bytes once wrapped in `<p>...</p>\n`, exceeding the 2 MiB sanitizer byte limit.
    std::fs::write(
        folder.path().join("bytes.md"),
        format!("{}\n", "x".repeat(2_097_150)),
    )?;
    // 65,535 `<p>x</p>` paragraphs (~524 KB on disk) exceed the 131,072 node limit.
    std::fs::write(
        folder.path().join("nodes.md"),
        format!("{}\n", "<p>x</p>".repeat(65_535)),
    )?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    let messages = [
        "bytes.md: too large for the HTML sanitizer: 2,097,158 bytes (limit 2,097,152) and about 6 HTML nodes (limit 131,072)",
        "nodes.md: too large for the HTML sanitizer: 524,281 bytes (limit 2,097,152) and about 131,074 HTML nodes (limit 131,072)",
    ];
    for (mode, args) in [
        (
            "dry run",
            ["mirror:markdown", path, "--book=manual", "--dry-run"].as_slice(),
        ),
        ("real run", ["mirror:markdown", path, "--book=manual"].as_slice()),
    ] {
        let failure = invoke(root.path(), args)?;
        let stderr = String::from_utf8_lossy(&failure.stderr);
        assert_eq!(failure.status.code(), Some(1), "{mode}: {stderr}");
        for message in messages {
            assert!(stderr.contains(message), "{mode}: {stderr}");
        }
        assert!(failure.stdout.is_empty(), "{mode}: stdout must be empty");

        let pages: i64 =
            query_scalar("SELECT COUNT(*) FROM mirror_entities WHERE type = 'page' AND book_id = ?")
                .bind(book.entity.key.id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(pages, 0, "{mode}: pages saved in the book");

        let claims: i64 = query_scalar("SELECT COUNT(*) FROM mirror_oxshelf_mirrors")
            .fetch_one(&pool)
            .await?;
        assert_eq!(claims, 0, "{mode}: mirror claims");
        let entries: i64 = query_scalar("SELECT COUNT(*) FROM mirror_oxshelf_mirror_entries")
            .fetch_one(&pool)
            .await?;
        assert_eq!(entries, 0, "{mode}: mirror entries");
    }
    Ok(())
}

#[tokio::test]
async fn mirror_dry_run_reports_phase_one_and_phase_two_oversized_pages_together()
-> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_core::db::query_scalar;

    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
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
    std::fs::write(folder.path().join("target.md"), "# Target\n\nValid page.\n")?;
    // Give phase1.md an explicit heading/ID and raw HTML so prepare() runs the
    // full sanitizer during phase one (hierarchy::build) rather than deferring
    // sanitization to phase two. File fits <= 2 MiB on disk and crosses 2 MiB
    // once `# Phase One` becomes `<span id="phase-one"></span>`.
    std::fs::write(
        folder.path().join("phase1.md"),
        format!("# Phase One\n\n<p id=\"p1\">{}</p>\n", "x".repeat(2_097_120)),
    )?;
    // Passes phase-one prepare (< 2,097,152 HTML bytes), then grows past
    // 2,097,152 HTML bytes in phase two once links to target.md expand to full
    // wiki URLs, while exercising a link to the failed phase-one file.
    const LIMIT: usize = 2 * 1024 * 1024;
    let links = concat!(
        r#"<p><a href="target.md">1</a><a href="target.md">2</a>"#,
        r#"<a href="target.md">3</a><a href="target.md">4</a>"#,
        r#"<a href="phase1.md">broken</a></p>"#,
    );
    let pad = LIMIT - links.len() - "<p></p>".len() - 4;
    let phase2_md = format!("{links}<p>{}</p>", "y".repeat(pad));
    assert!(phase2_md.len() < LIMIT);
    std::fs::write(folder.path().join("phase2.md"), &phase2_md)?;

    let index = oxshelf_core::mirror::scan::scan(folder.path())?;
    let phase1_err =
        oxshelf_core::mirror::hierarchy::build(&index, "id").expect_err("phase1.md must fail in phase one");
    let phase1_text = phase1_err.to_string();
    assert!(phase1_text.contains("phase1.md"), "{phase1_text}");
    assert!(!phase1_text.contains("phase2.md"), "{phase1_text}");

    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    for (mode, args) in [
        (
            "dry run",
            ["mirror:markdown", path, "--book=manual", "--dry-run"].as_slice(),
        ),
        ("real run", ["mirror:markdown", path, "--book=manual"].as_slice()),
    ] {
        let failure = invoke(root.path(), args)?;
        let stderr = String::from_utf8_lossy(&failure.stderr);
        assert_eq!(failure.status.code(), Some(1), "{mode}: {stderr}");
        assert!(
            stderr.contains("phase1.md: too large for the HTML sanitizer:"),
            "{mode}: missing phase1 diagnostic: {stderr}"
        );
        assert!(
            stderr.contains("phase2.md: too large for the HTML sanitizer:"),
            "{mode}: missing phase2 diagnostic: {stderr}"
        );
        assert!(failure.stdout.is_empty(), "{mode}: stdout must be empty");

        let pages: i64 =
            query_scalar("SELECT COUNT(*) FROM mirror_entities WHERE type = 'page' AND book_id = ?")
                .bind(book.entity.key.id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(pages, 0, "{mode}: pages saved in the book");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn mirror_exit_codes_distinguish_saved_changes_from_failed_runs()
-> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_core::{db::query_scalar, models::EntityType};

    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool.clone(), prefix);
    let actor = repo.user_context(1).await?;
    repo.create_book(
        &actor,
        &ContainerInput {
            name: "Manual",
            ..Default::default()
        },
    )
    .await?;
    repo.create_book(
        &actor,
        &ContainerInput {
            name: "Empty",
            ..Default::default()
        },
    )
    .await?;
    let empty = tempfile::tempdir()?;
    let empty_path = empty.path().to_str().ok_or("non-UTF-8 fixture path")?;
    let folder = tempfile::tempdir()?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    std::fs::write(
        folder.path().join("guide.md"),
        "# Guide\n\nRead the instructions.",
    )?;
    let guide = ["mirror:markdown", path, "--book=manual"];
    let broken = folder.path().join("broken.md");
    for (args, invalid_source, full, code, message, pages, mirrors) in [
        (
            vec!["mirror:markdown", path, "--book=manual", "--dry-run"],
            false,
            false,
            0,
            "",
            0,
            0,
        ),
        (guide.to_vec(), true, false, 1, "broken.md", 0, 0),
        (
            vec!["mirror:markdown", path, "--book=manual", "--dry-run"],
            false,
            true,
            1,
            "The mirror preview could not be written: No space left on device",
            0,
            0,
        ),
        (
            vec!["mirror:markdown", path, "--book=missing"],
            false,
            false,
            2,
            "",
            0,
            0,
        ),
        (
            vec!["mirror:markdown", path, "--book=manual", "--json"],
            false,
            true,
            3,
            "The mirror changes were saved, but the report could not be written: No space left on device",
            1,
            1,
        ),
        (guide.to_vec(), false, false, 0, "", 1, 1),
        (
            guide.to_vec(),
            false,
            true,
            3,
            "The book already matched the folder, but the report could not be written: No space left on device",
            1,
            1,
        ),
        (
            vec!["mirror:detach", "--book=manual"],
            false,
            true,
            3,
            "The book is detached, but the report could not be written: No space left on device",
            1,
            0,
        ),
        (
            vec!["mirror:detach", "--book=manual"],
            false,
            true,
            3,
            "The book is detached, but the report could not be written: No space left on device",
            1,
            0,
        ),
        (
            vec!["mirror:markdown", empty_path, "--book=empty"],
            false,
            true,
            3,
            "The mirror changes were saved, but the report could not be written: No space left on device",
            1,
            1,
        ),
    ] {
        if invalid_source {
            std::fs::write(&broken, "---\nid: []\n---\n")?;
        }
        let mut command = mirror_command(root.path(), &args);
        if full {
            command.stdout(std::fs::File::options().write(true).open("/dev/full")?);
        }
        let output = command.output()?;
        if invalid_source {
            std::fs::remove_file(&broken)?;
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        let stored = repo.list_visible_entities(&actor, EntityType::Page).await?;
        assert_eq!(stored.len(), pages, "{args:?}");
        if let Some(page) = stored.first() {
            assert_eq!(page.name, "Guide");
        }
        let claims: i64 = query_scalar("SELECT COUNT(*) FROM mirror_oxshelf_mirrors")
            .fetch_one(&pool)
            .await?;
        assert_eq!(claims, mirrors, "{args:?}");
    }
    Ok(())
}

#[tokio::test]
async fn mirror_domain_lock_timeout_sqlite_exits_one() -> crate::common::Result {
    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
    schema::migrate_db(&pool, &prefix).await?;
    mirror_domain_lock_timeout(&pool, &prefix, root.path(), None, "database is locked").await
}

#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn mirror_domain_lock_timeout_mariadb_exits_one() -> crate::common::Result {
    use futures_util::FutureExt;
    use std::panic::{AssertUnwindSafe, resume_unwind};

    let root = tempfile::tempdir()?;
    let url = url::Url::parse(&std::env::var("TEST_MARIADB_URL")?)?;
    let prefix = TablePrefix::new(&format!("mir_{:016x}_", rand::random::<u64>()))?;
    let fixture = crate::common::Fixture::connect(url.as_str(), prefix.clone()).await?;
    fixture.install().await?;
    let pool = DbPool::from(fixture.pool.clone());
    let result = AssertUnwindSafe(async {
        fixture.install_oxshelf().await?;
        mirror_domain_lock_timeout(
            &pool,
            &prefix,
            root.path(),
            Some(&url),
            "timed out acquiring the OxShelf domain lock",
        )
        .await
    })
    .catch_unwind()
    .await;
    let cleanup = fixture.cleanup().await;
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleanup
}

async fn mirror_domain_lock_timeout(
    pool: &DbPool,
    prefix: &TablePrefix,
    root: &Path,
    mariadb: Option<&url::Url>,
    message: &str,
) -> crate::common::Result {
    use oxshelf_core::db::query_scalar;
    use sqlx::AssertSqlSafe;
    use std::time::Duration;

    let repo = Repository::new(pool.clone(), prefix.clone());
    let actor = repo.user_context(1).await?;
    repo.create_book(
        &actor,
        &ContainerInput {
            name: "Manual",
            ..Default::default()
        },
    )
    .await?;
    let folder = tempfile::tempdir()?;
    std::fs::write(folder.path().join("guide.md"), "# Guide")?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    let command = |dry_run: bool| -> crate::common::Result<tokio::process::Command> {
        let mut command = mirror_command(root, &["mirror:markdown", path, "--book=manual"]);
        command.env("DB_TABLE_PREFIX", prefix.as_str());
        if let Some(url) = mariadb {
            let decode = |value: &str| {
                percent_encoding::percent_decode_str(value)
                    .decode_utf8()
                    .map(|value| value.into_owned())
            };
            command
                .env("DB_CONNECTION", "mariadb")
                .env_remove("DB_SOCKET")
                .env("DB_HOST", url.host_str().ok_or("missing fixture DB host")?)
                .env("DB_PORT", url.port().unwrap_or(3306).to_string())
                .env("DB_DATABASE", decode(url.path().trim_start_matches('/'))?)
                .env("DB_USERNAME", decode(url.username())?)
                .env("DB_PASSWORD", decode(url.password().unwrap_or_default())?);
        }
        if dry_run {
            command.args(["--dry-run", "--json"]);
        }
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        Ok(command)
    };
    let lock = pool.begin_domain(prefix).await?;
    // A preview under the same lock confirms that the contender can connect and plan.
    let preview = tokio::time::timeout(Duration::from_secs(30), command(true)?.output()).await??;
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&preview.stdout)?;
    assert_eq!(report["pages"]["created"], 1);

    // Keep the reservation until the CLI exhausts the database's lock wait.
    let output = tokio::time::timeout(Duration::from_secs(60), command(false)?.output()).await??;
    lock.rollback().await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(message), "{stderr}");
    assert!(output.stdout.is_empty());

    for table in ["oxshelf_mirrors", "oxshelf_mirror_entries"] {
        let table = prefix.quoted_table(pool.kind(), table);
        let count: i64 = query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(pool)
            .await?;
        assert_eq!(count, 0);
    }
    let table = prefix.quoted_table(pool.kind(), "entities");
    let count: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE type IN ('page','chapter')"
    )))
    .fetch_one(pool)
    .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn mirror_cli_skip_oversized_reports_details_and_rewrites_links_as_skipped()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("wiki.sqlite");
    let pool = DbPool::connect(DbKind::Sqlite, &format!("sqlite://{}?mode=rwc", db.display()), 2).await?;
    let prefix = TablePrefix::new("mirror_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix);
    let actor = repo.user_context(1).await?;
    repo.create_book(
        &actor,
        &ContainerInput {
            name: "Manual",
            ..Default::default()
        },
    )
    .await?;
    let folder = tempfile::tempdir()?;
    std::fs::write(
        folder.path().join("guide.md"),
        "# Guide\n\nSee [Bytes](bytes.md) and [Nodes](nodes.md).\n",
    )?;
    std::fs::write(
        folder.path().join("bytes.md"),
        format!("{}\n", "x".repeat(2_097_150)),
    )?;
    std::fs::write(
        folder.path().join("nodes.md"),
        format!("{}\n", "<p>x</p>".repeat(65_535)),
    )?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;

    // Dry-run JSON reports oversized warnings and skipped links without saving anything.
    let dry = invoke(
        root.path(),
        &[
            "mirror:markdown",
            path,
            "--book=manual",
            "--skip-oversized",
            "--dry-run",
            "--json",
        ],
    )?;
    assert_eq!(
        dry.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&dry.stdout)?;
    assert_eq!(report["pages"]["created"], 1);
    assert_eq!(report["warnings"].as_array().map(Vec::len), Some(2));
    assert_eq!(report["warnings"][0]["kind"], "oversized");
    assert_eq!(report["warnings"][0]["detail"]["path"], "bytes.md");
    assert_eq!(report["warnings"][0]["detail"]["bytes"], 2_097_158);
    assert_eq!(report["warnings"][0]["detail"]["byte_limit"], 2_097_152);
    assert_eq!(report["warnings"][0]["detail"]["limit"], "bytes");
    assert_eq!(report["warnings"][1]["kind"], "oversized");
    assert_eq!(report["warnings"][1]["detail"]["path"], "nodes.md");
    assert_eq!(report["warnings"][1]["detail"]["nodes"], 131_074);
    assert_eq!(report["warnings"][1]["detail"]["node_limit"], 131_072);
    assert_eq!(report["warnings"][1]["detail"]["limit"], "nodes");
    assert_eq!(report["unresolved"][0]["link"], "bytes.md");
    assert_eq!(report["unresolved"][0]["kind"], "skipped");
    assert_eq!(report["unresolved"][1]["link"], "nodes.md");
    assert_eq!(report["unresolved"][1]["kind"], "skipped");

    // Real text run creates guide.md and prints human-readable oversized warnings.
    let applied = invoke(
        root.path(),
        &["mirror:markdown", path, "--book=manual", "--skip-oversized"],
    )?;
    assert_eq!(
        applied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let stdout = String::from_utf8(applied.stdout)?;
    assert!(stdout.contains("Pages: 1 created"), "{stdout}");
    assert!(
        stdout.contains(
            "\"bytes.md\": skipped (too large for the HTML sanitizer: 2,097,158 bytes (limit 2,097,152) and about 6 HTML nodes (limit 131,072))"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "\"nodes.md\": skipped (too large for the HTML sanitizer: 524,281 bytes (limit 2,097,152) and about 131,074 HTML nodes (limit 131,072))"
        ),
        "{stdout}"
    );
    Ok(())
}
