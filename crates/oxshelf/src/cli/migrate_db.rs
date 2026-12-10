use std::io::{self, Write};

use oxshelf_core::{
    config::OxShelfConfig,
    db::cutover::{Mode, cutover},
    references::CrossLinkParser,
    schema::TablePrefix,
};

use super::Args;

pub(super) async fn execute(
    args: &Args<'_>,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> io::Result<u8> {
    let usage = |err: &mut (dyn Write + Send), message| {
        writeln!(err, "migrate-db: {message}; see oxshelf migrate-db --help")?;
        Ok(2)
    };
    let Some(to) = args.value("to") else {
        return usage(err, "--to is required");
    };
    let from = args.value("from");
    let verify = args.has("verify");
    let verify_only = args.has("verify-only");
    let cleanup = args.has("abort-cleanup");
    let confirm_offline_source = args.has("confirm-offline-source");
    if [verify, verify_only, cleanup]
        .into_iter()
        .filter(|flag| *flag)
        .count()
        > 1
    {
        return usage(
            err,
            "choose at most one of --verify, --verify-only and --abort-cleanup",
        );
    }
    if !cleanup && from.is_none() {
        return usage(err, "--from is required");
    }
    let (Ok(from_prefix), Ok(to_prefix)) = (
        TablePrefix::new(args.value("from-prefix").unwrap_or_default()),
        TablePrefix::new(args.value("to-prefix").unwrap_or_default()),
    ) else {
        return usage(err, "invalid database table prefix");
    };
    let mode = if cleanup {
        Mode::AbortCleanup
    } else if verify_only {
        Mode::VerifyOnly
    } else {
        Mode::Copy {
            confirm_offline_source,
            verify,
        }
    };
    let parser = if matches!(mode, Mode::Copy { .. }) {
        let env_url = std::env::var("APP_URL").ok();
        if let Some(app_url) = args.value("app-url").or(env_url.as_deref()) {
            let Ok(config) = OxShelfConfig::from_pairs([("APP_URL", app_url)]) else {
                return usage(err, "invalid application URL");
            };
            CrossLinkParser::from_config(&config)
        } else {
            CrossLinkParser::default()
        }
    } else {
        CrossLinkParser::default()
    };
    match cutover(
        from.map(|url| (url, &from_prefix)),
        (to, &to_prefix),
        mode,
        &parser,
    )
    .await
    {
        Ok(report) => {
            serde_json::to_writer(&mut *out, &report)?;
            writeln!(out)?;
            if let Some(count) = report["mismatch_count"].as_u64() {
                if count == 0 {
                    writeln!(err, "migrate-db: verification passed (0 mismatches)")?;
                } else {
                    writeln!(err, "migrate-db: verification failed ({count} mismatches)")?;
                }
            }
            Ok(if report["matched"] == false { 3 } else { 0 })
        }
        Err(error) => {
            writeln!(err, "migrate-db: {error}")?;
            Ok(1)
        }
    }
}
