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
async fn mirror_rejects_a_large_block_whose_wrapper_is_removed() -> Result<(), Box<dyn std::error::Error>> {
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
    std::fs::write(
        folder.path().join("invalid.md"),
        format!("<form>{}</form>", "<p>Cell</p>".repeat(4_200)),
    )?;
    let path = folder.path().to_str().ok_or("non-UTF-8 fixture path")?;
    let failure = invoke(root.path(), &["mirror:markdown", path, "--book=manual"])?;
    let stderr = String::from_utf8_lossy(&failure.stderr);
    assert_eq!(failure.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("invalid.md: part of this page is too large or too deeply nested for the HTML sanitizer, even after splitting; split long tables, lists or raw HTML blocks into smaller ones"),
        "{stderr}"
    );
    assert!(
        repo.list_visible_entities(&actor, oxshelf_core::models::EntityType::Page)
            .await?
            .iter()
            .all(|row| row.book_id != Some(book.entity.key.id))
    );
    let claims: i64 = oxshelf_core::db::query_scalar("SELECT COUNT(*) FROM mirror_oxshelf_mirrors")
        .fetch_one(&pool)
        .await?;
    assert_eq!(claims, 0);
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
