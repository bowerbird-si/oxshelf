//! Exercises the standalone binary without loading a server configuration.

use std::{
    io,
    process::{Command, Output},
};

use oxshelf_core::{
    db::{DbKind, DbPool, Sql},
    schema::{self, TablePrefix},
};

fn invoke(args: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_oxshelf"))
        .arg("migrate-db")
        .args(args)
        .env("OXSHELF_DATA_DIR", "/does-not-exist")
        .env_remove("APP_URL")
        .output()
}

#[test]
fn help_usage_and_redacted_operational_errors() -> io::Result<()> {
    let help = invoke(&["--help"])?;
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("--verify-only"));
    let bad = "postgres://example:fixture-secret@127.0.0.1:0/wiki?sslmode=not-a-mode";
    for (args, code, message) in [
        (
            vec!["--from", bad, "--to", bad, "--secret=fixture-secret"],
            2,
            "unknown command option",
        ),
        (vec!["--from", bad, "--to", bad], 1, "--confirm-offline-source"),
        (
            vec!["--verify-only", "--from", bad, "--to", bad],
            1,
            "URL redacted",
        ),
    ] {
        let out = invoke(&args)?;
        assert_eq!(out.status.code(), Some(code));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(!stderr.contains("fixture-secret"));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("fixture-secret"));
    }
    Ok(())
}

#[tokio::test]
async fn verifies_copied_sqlite_and_returns_nonzero_on_mismatch() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let old = format!("sqlite://{}/old.db?mode=rwc", root.path().display());
    let new = format!("sqlite://{}/new.db?mode=rwc", root.path().display());
    let pool = DbPool::connect(DbKind::Sqlite, &old, 4).await?;
    schema::migrate_db(&pool, &TablePrefix::new("source_")?).await?;
    let args = [
        "--to",
        &new,
        "--from",
        &old,
        "--from-prefix",
        "source_",
        "--to-prefix",
        "target_",
    ];
    let copied = invoke(&[args.as_slice(), &["--confirm-offline-source", "--verify"]].concat())?;
    assert_eq!(
        copied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&copied.stdout)?;
    assert_eq!(report["matched"], true);
    let target = DbPool::connect(DbKind::Sqlite, &new, 4).await?;
    target
        .acquire()
        .await?
        .execute(Sql::new(
            "UPDATE target_settings SET value='tampered' WHERE setting_key='instance-id'",
        ))
        .await?;
    let verify = invoke(&[args.as_slice(), &["--verify-only"]].concat())?;
    assert_eq!(
        verify.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&verify.stdout)?;
    assert_eq!(report["mismatches"], serde_json::json!(["settings"]));
    let abort = invoke(&["--to", &new, "--to-prefix", "target_", "--abort-cleanup"])?;
    assert_eq!(abort.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&abort.stderr).contains("unmarked namespace"));
    Ok(())
}
