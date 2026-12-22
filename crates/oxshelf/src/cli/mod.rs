//! Operator commands. Maintenance commands never implicitly install a database.

mod database;
mod migrate_db;
mod module;
mod upgrade;

use oxshelf_core::db::{DbBackend, DbPool, query, query_scalar};
use oxshelf_core::{
    auth::UserContext,
    config::OxShelfConfig,
    media::{ImageService, MediaStorage},
    notifications::{DigestCadence, NotificationManager},
    permissions::{JointPermissionBuilder, PermissionsUpdater},
    references::{CrossLinkParser, ReferenceStore},
    repository::Repository,
    schema,
    search::{EmbeddingIndex, HttpEmbeddingProvider, SearchIndex},
    sorting::{BookSorter, SortRules},
};
use rand::distr::{Alphanumeric, SampleString};
use sqlx::{AssertSqlSafe, MySqlPool};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    path::Path,
};

type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;

const COMMANDS: &[(&str, &str, usize, usize)] = &[
    ("serve", "", 0, 0),
    ("migrate", "", 0, 0),
    (
        "migrate-db",
        "--to=<url> [--from=<url>] [--from-prefix=<pfx>] [--to-prefix=<pfx>] [--app-url=<url>] [--confirm-offline-source] [--verify|--verify-only|--abort-cleanup]",
        0,
        0,
    ),
    ("reindex-search", "", 0, 0),
    (
        "mirror:markdown",
        "<folder> --book=<slug> [--user=<email>] [--id-key=<key>] [--files-url=<url>] [--images-url=<url>] [--allow-restricted-removal] [--skip-oversized] [--dry-run] [--json]",
        1,
        1,
    ),
    ("mirror:detach", "--book=<slug>", 0, 0),
    (
        "search:reindex-embeddings",
        "[--batch-size=<n>] [-f] [--json]",
        0,
        0,
    ),
    (
        "notifications:send-digests",
        "--cadence=<hourly|daily> [--json]",
        0,
        0,
    ),
    ("theme-migrate", "--preflight [path] [--json]", 0, 1),
    (
        "bookstack:assign-sort-rule",
        "[sort-rule-id] [--all-books|--books-without-sort|--books-with-sort=<id>] [-n] [-f]",
        0,
        1,
    ),
    ("bookstack:cleanup-images", "[-a] [-f] [-v] [-n]", 0, 0),
    ("bookstack:clear-activity", "[-n]", 0, 0),
    ("bookstack:clear-revisions", "[-a] [-n]", 0, 0),
    ("bookstack:clear-views", "[-n]", 0, 0),
    (
        "bookstack:copy-shelf-permissions",
        "[-a|--slug=<slug>] [-n] [-f]",
        0,
        0,
    ),
    (
        "bookstack:create-admin",
        "[--email=<email>] [--name=<name>] [--password=<password>] [--external-auth-id=<id>] [--generate-password] [--initial] [-n]",
        0,
        0,
    ),
    ("bookstack:delete-users", "[-n] [-f]", 0, 0),
    (
        "bookstack:install-module",
        "<location> [--replace|--alongside] [-n]",
        1,
        1,
    ),
    (
        "bookstack:refresh-avatar",
        "[--id=<id>|--email=<email>|--users-without-avatars|-a] [-f] [-n]",
        0,
        0,
    ),
    (
        "bookstack:regenerate-permissions",
        "[--database=<connection>] [-n]",
        0,
        0,
    ),
    (
        "bookstack:regenerate-references",
        "[--database=<connection>] [-n]",
        0,
        0,
    ),
    (
        "bookstack:regenerate-search",
        "[--database=<connection>] [-n]",
        0,
        0,
    ),
    (
        "bookstack:reset-mfa",
        "[--id=<id>|--email=<email>] [-f] [-n]",
        0,
        0,
    ),
    ("bookstack:update-url", "<oldUrl> <newUrl> [-f] [-n]", 2, 2),
    ("bookstack:db-utf8mb4", "[--database=<connection>] [-n]", 0, 0),
    ("oxshelf:sign-in-code", "--id=<id>|--email=<email>", 0, 0),
    (
        "oxshelf:migrate-from-bookstack",
        "[--dry-run|--apply] [--json] [--rebuild-indexes] [--theme-path=<path>]",
        0,
        0,
    ),
];

fn invalid(message: &'static str) -> Error {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}

struct Args<'a> {
    flags: BTreeMap<&'a str, &'a str>,
    pos: Vec<&'a str>,
}

impl<'a> Args<'a> {
    fn parse(spec: &(&str, &str, usize, usize), args: &'a [String]) -> Result<Self> {
        let (_, syntax, min, max) = *spec;
        let mut flags = BTreeMap::new();
        let mut pos = Vec::new();
        let mut items = args.iter();
        let mut positional = false;
        while let Some(arg) = items.next().map(String::as_str) {
            if positional || !arg.starts_with('-') {
                pos.push(arg);
                continue;
            }
            if arg == "--" {
                positional = true;
                continue;
            }
            let (flag, value) = arg
                .split_once('=')
                .map_or((arg, None), |(key, value)| (key, Some(value)));
            let (key, short) = match flag {
                "-a" | "--all" => ("all", "-a"),
                "-f" | "--force" => ("force", "-f"),
                "-v" | "--verbose" => ("verbose", "-v"),
                "-n" | "--no-interaction" => ("no-interaction", "-n"),
                "-s" | "--slug" => ("slug", ""),
                flag => (
                    flag.strip_prefix("--")
                        .ok_or_else(|| invalid("unknown command option"))?,
                    "",
                ),
            };
            let long = format!("--{key}");
            let entry = syntax
                .split([' ', '[', '|', ']'])
                .find(|item| {
                    *item == long
                        || (!short.is_empty() && *item == short)
                        || item.split_once('=').is_some_and(|(name, _)| name == long)
                })
                .ok_or_else(|| invalid("unknown command option"))?;
            let value = if entry.contains('=') {
                value
                    .or_else(|| items.next().map(String::as_str).filter(|s| !s.starts_with("--")))
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("option requires a value"))?
            } else {
                if value.is_some() {
                    return Err(invalid("option does not accept a value"));
                }
                ""
            };
            if flags.insert(key, value).is_some() {
                return Err(invalid("duplicate command option"));
            }
        }
        if !(min..=max).contains(&pos.len()) {
            return Err(invalid("wrong number of positional arguments"));
        }
        Ok(Self { flags, pos })
    }

    fn has(&self, key: &str) -> bool {
        self.flags.contains_key(key)
    }
    fn value(&self, key: &str) -> Option<&'a str> {
        self.flags.get(key).copied()
    }
    fn selector(&self, keys: &[&'static str]) -> Result<&'static str> {
        let mut selected = keys.iter().copied().filter(|key| self.has(key));
        let key = selected
            .next()
            .ok_or_else(|| invalid("specify one target selector"))?;
        if selected.next().is_some() {
            return Err(invalid("specify only one target selector"));
        }
        Ok(key)
    }
}

/// Prints global help without loading configuration or opening a database.
///
/// ```
/// let mut output = Vec::new();
/// oxshelf::cli::help(&mut output)?;
/// assert!(String::from_utf8_lossy(&output).contains("bookstack:create-admin"));
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn help(mut out: impl Write) -> io::Result<()> {
    writeln!(
        out,
        "Usage: oxshelf <command> [options]\n\nOptions:\n  --version, -V   Print the version\n  --healthcheck   Probe the local server's /status endpoint\n\nCommands:"
    )?;
    for (name, syntax, ..) in COMMANDS {
        writeln!(out, "  {name} {syntax}")?;
    }
    writeln!(
        out,
        "\nShort options: -a (--all), -f (--force), -n (--no-interaction), -s (--slug), -v (--verbose)"
    )
}

/// Runs the standalone theme scanner without a database or configuration for an explicit path.
///
/// ```no_run
/// let ready = oxshelf::cli::theme_preflight(
///     &["--preflight".into(), "themes/example".into()],
///     std::path::Path::new("."),
///     std::io::stdout(),
/// )?;
/// # Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
/// ```
pub fn theme_preflight(args: &[String], root: &Path, out: impl Write) -> Result<bool> {
    crate::theme_migrate::run(args, None, root, out)
}

/// Runs the database cutover command independently of the server configuration.
///
/// Returns zero for success, one for operational failures, two for usage errors,
/// and three for verification mismatches.
///
/// ```no_run
/// # async fn example() -> std::io::Result<()> {
/// let code = oxshelf::cli::run_migrate_db(&["--help".into()], &mut std::io::stdout(), &mut std::io::stderr()).await?;
/// assert_eq!(code, 0);
/// # Ok(())
/// # }
/// ```
pub async fn run_migrate_db(
    arguments: &[String],
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> io::Result<u8> {
    let Some(spec) = COMMANDS.iter().find(|row| row.0 == "migrate-db") else {
        return Err(io::Error::other("missing migrate-db command specification"));
    };
    if matches!(arguments, [flag] if matches!(flag.as_str(), "--help" | "-h")) {
        writeln!(out, "Usage: oxshelf {} {}", spec.0, spec.1)?;
        writeln!(
            out,
            "Copy requires --from and --confirm-offline-source. Keep both applications offline."
        )?;
        return Ok(0);
    }
    match Args::parse(spec, arguments) {
        Ok(args) => migrate_db::execute(&args, out, err).await,
        Err(error) => {
            writeln!(err, "migrate-db: {error}; see oxshelf migrate-db --help")?;
            Ok(2)
        }
    }
}

struct Console<'a> {
    input: &'a mut (dyn BufRead + Send),
    terminal_stdin: bool,
    out: &'a mut (dyn Write + Send),
    err: &'a mut (dyn Write + Send),
}

impl Console<'_> {
    fn prompt(&mut self, label: &str) -> Result<String> {
        writeln!(self.err, "{label}")?;
        self.err.flush()?;
        let mut answer = String::new();
        self.input.read_line(&mut answer)?;
        Ok(answer.trim_end_matches(['\r', '\n']).to_owned())
    }

    async fn read_password(
        &mut self,
        prompt: &str,
        #[cfg(unix)] signals: Option<&mut UnixSignals>,
    ) -> Result<PasswordRead> {
        if !self.terminal_stdin {
            return Ok(PasswordRead::Entered(self.prompt(prompt)?));
        }
        #[cfg(unix)]
        {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut local_signals;
            let signals = match signals {
                Some(signals) => signals,
                None => {
                    local_signals = UnixSignals::install()?;
                    &mut local_signals
                }
            };
            let mut echo = TerminalEcho::disable()?;
            writeln!(self.err, "{prompt}")?;
            self.err.flush()?;
            let mut reader = BufReader::new(tokio::io::stdin());
            let mut answer = String::new();
            let result = tokio::select! {
                line = reader.read_line(&mut answer) => {
                    match line {
                        Ok(_) => {
                            echo.keep_input();
                            Ok(PasswordRead::Entered(answer.trim_end_matches(['\r', '\n']).to_owned()))
                        }
                        Err(error) => Err(error),
                    }
                }
                code = signals.interrupted() => Ok(PasswordRead::Interrupted(code)),
            };
            drop(echo);
            let _ = writeln!(self.err);
            let _ = self.err.flush();
            Ok(result?)
        }
        #[cfg(not(unix))]
        Err(invalid(
            "hidden terminal input is unsupported; pass a password non-interactively",
        ))
    }

    fn confirm(&mut self, args: &Args<'_>, prompt: &str) -> Result<bool> {
        Ok(args.has("force") || args.has("no-interaction") || self.ask_confirmation(prompt)?)
    }

    fn ask_confirmation(&mut self, prompt: &str) -> Result<bool> {
        Ok(matches!(
            self.prompt(prompt)?.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }
}

enum PasswordRead {
    Entered(String),
    #[cfg(unix)]
    Interrupted(u8),
}

#[cfg(unix)]
struct UnixSignals {
    sigint: tokio::signal::unix::Signal,
    sigterm: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl UnixSignals {
    fn install() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            sigint: signal(SignalKind::interrupt())?,
            sigterm: signal(SignalKind::terminate())?,
        })
    }

    async fn interrupted(&mut self) -> u8 {
        tokio::select! {
            _ = self.sigint.recv() => 130,
            _ = self.sigterm.recv() => 143,
        }
    }
}

#[cfg(unix)]
struct TerminalEcho {
    original: rustix::termios::Termios,
    flush_input: bool,
}

#[cfg(unix)]
impl TerminalEcho {
    fn disable() -> io::Result<Self> {
        use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
        let stdin = io::stdin();
        let original = tcgetattr(&stdin)?;
        let mut hidden = original.clone();
        hidden.local_modes.remove(LocalModes::ECHO | LocalModes::ECHONL);
        tcsetattr(&stdin, OptionalActions::Now, &hidden)?;
        Ok(Self {
            original,
            flush_input: true,
        })
    }

    fn keep_input(&mut self) {
        self.flush_input = false;
    }
}

#[cfg(unix)]
impl Drop for TerminalEcho {
    fn drop(&mut self) {
        use rustix::termios::{OptionalActions, tcsetattr};
        let action = if self.flush_input {
            // Discard any partially typed password queued in the TTY input buffer.
            OptionalActions::Flush
        } else {
            OptionalActions::Now
        };
        // Retry on a signal interrupt so even an early I/O error restores echo.
        while tcsetattr(io::stdin(), action, &self.original) == Err(rustix::io::Errno::INTR) {}
    }
}

struct Context<'a> {
    config: &'a OxShelfConfig,
    root: &'a Path,
    pool: &'a DbPool,
    repo: Repository,
}

impl Context<'_> {
    fn table(&self, name: &str) -> String {
        self.config.table_prefix().quoted_table(self.pool.kind(), name)
    }

    fn mysql_pool(&self) -> Result<&MySqlPool> {
        match self.pool.backend() {
            DbBackend::MySql(pool) | DbBackend::MariaDb(pool) => Ok(pool),
            _ => Err(invalid(
                "this BookStack maintenance command requires MySQL or MariaDB",
            )),
        }
    }

    async fn admin(&self) -> Result<UserContext> {
        let (roles, users, pivot) = (self.table("roles"), self.table("users"), self.table("role_user"));
        let id: u32 = query_scalar(AssertSqlSafe(format!(
            "SELECT u.id FROM {users} u JOIN {pivot} p ON p.user_id=u.id JOIN {roles} r ON r.id=p.role_id
             WHERE r.system_name='admin' AND u.system_name IS NULL ORDER BY u.id LIMIT 1"
        )))
        .fetch_optional(self.pool)
        .await?
        .ok_or_else(|| invalid("no administrator found; run bookstack:create-admin"))?;
        let admin = self.repo.user_context(id).await?;
        if !admin.is_admin() {
            return Err(invalid("administrator membership changed; retry the command"));
        }
        Ok(admin)
    }

    async fn single_user(&self, args: &Args<'_>) -> Result<u32> {
        let filter = args.selector(&["id", "email"])?;
        let users = self.table("users");
        let value = args.value(filter).unwrap_or_default();
        let id: Option<u32> = if filter == "id" {
            query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {users} WHERE id=? AND system_name IS NULL"
            )))
            .bind(parse_id(value)?)
            .fetch_optional(self.pool)
            .await?
        } else {
            query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {users} WHERE email=? AND system_name IS NULL"
            )))
            .bind(value)
            .fetch_optional(self.pool)
            .await?
        };
        id.ok_or_else(|| invalid("user not found"))
    }

    fn check_connection(&self, args: &Args<'_>) -> Result<()> {
        if let Some(name) = args.value("database")
            && name != self.config.get("DB_CONNECTION").unwrap_or("mysql")
        {
            return Err(invalid("--database must name the configured connection"));
        }
        Ok(())
    }
}

fn parse_id(value: &str) -> Result<u32> {
    value
        .parse()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| invalid("expected a positive numeric ID"))
}

/// Runs a command with injected streams, configuration and optional database pool.
///
/// Pass a pool for maintenance commands to test the same runner against an isolated
/// namespace. Without one, maintenance commands connect without migrating anything.
/// Returns the command exit code. Argument, I/O, and database failures return errors.
///
/// ```no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
/// let cfg = oxshelf_core::config::OxShelfConfig::load(".env")?;
/// let code = oxshelf::cli::run(&["--help".into()], &cfg, std::path::Path::new("."), None,
///     &mut std::io::empty(), &mut std::io::stdout(), &mut std::io::stderr()).await?;
/// # Ok(())
/// # }
/// ```
pub async fn run(
    arguments: &[String],
    config: &OxShelfConfig,
    root: &Path,
    pool: Option<&DbPool>,
    input: &mut (dyn BufRead + Send),
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> Result<u8> {
    run_console(
        arguments,
        config,
        root,
        pool,
        Console {
            input,
            out,
            err,
            terminal_stdin: false,
        },
    )
    .await
}

/// Runs a maintenance command using standard streams, hiding interactive passwords on Unix terminals.
///
/// ```no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
/// let cfg = oxshelf_core::config::OxShelfConfig::load(".env")?;
/// oxshelf::cli::run_stdio(&["bookstack:create-admin".into()], &cfg, std::path::Path::new(".")).await?;
/// # Ok(())
/// # }
/// ```
pub async fn run_stdio(arguments: &[String], config: &OxShelfConfig, root: &Path) -> Result<u8> {
    use std::io::IsTerminal as _;
    let stdin = io::stdin();
    let terminal_stdin = stdin.is_terminal();
    run_console(
        arguments,
        config,
        root,
        None,
        Console {
            input: &mut io::BufReader::new(stdin),
            out: &mut io::stdout(),
            err: &mut io::stderr(),
            terminal_stdin,
        },
    )
    .await
}

async fn run_console(
    arguments: &[String],
    config: &OxShelfConfig,
    root: &Path,
    pool: Option<&DbPool>,
    mut console: Console<'_>,
) -> Result<u8> {
    let (command, rest) = arguments
        .split_first()
        .map_or(("serve", &[][..]), |(command, rest)| (command.as_str(), rest));
    if matches!(command, "help" | "--help" | "-h") && rest.is_empty() {
        help(&mut console.out)?;
        return Ok(0);
    }
    if command == "migrate-db" {
        return Ok(run_migrate_db(rest, console.out, console.err).await?);
    }
    let spec = COMMANDS
        .iter()
        .find(|row| row.0 == command)
        .ok_or_else(|| invalid("unknown command; run oxshelf --help"))?;
    if matches!(rest, [flag] if matches!(flag.as_str(), "--help" | "-h")) {
        writeln!(console.out, "Usage: oxshelf {} {}", spec.0, spec.1)?;
        return Ok(0);
    }
    if command == "theme-migrate" {
        return Ok(u8::from(!crate::theme_migrate::run(
            rest,
            Some(config),
            root,
            &mut console.out,
        )?));
    }
    let is_mirror = matches!(command, "mirror:markdown" | "mirror:detach");
    let args = match Args::parse(spec, rest) {
        Ok(args) => args,
        Err(error) if is_mirror => {
            writeln!(console.err, "{error}")?;
            return Ok(2);
        }
        Err(error) => return Err(error),
    };
    if is_mirror && !args.has("book") {
        writeln!(console.err, "--book is required")?;
        return Ok(2);
    }
    if command == "bookstack:install-module" {
        return module::install(config, root, &args, &mut console).await;
    }
    if command == "serve" {
        return Err(invalid("invoke the oxshelf executable to serve HTTP"));
    }
    if command == "oxshelf:sign-in-code" {
        if config.app_key().is_none() {
            return Err(invalid("APP_KEY is required to issue a sign-in code"));
        }
        if !config.social().github_login_only() {
            return Err(invalid(
                "GITHUB_LOGIN_ONLY must be enabled to issue a sign-in code",
            ));
        }
    }
    let owned;
    let pool = if let Some(pool) = pool {
        pool
    } else {
        owned = config.database().connect(4).await?;
        &owned
    };
    let repo = crate::domain_repository::configure(
        Repository::new(pool.clone(), config.table_prefix().clone()),
        config,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            HttpEmbeddingProvider::from_config(config.embeddings()).is_some(),
        )),
    );
    let ctx = Context {
        config,
        root,
        pool,
        repo,
    };

    match command {
        "mirror:markdown" | "mirror:detach" => return mirror(&ctx, command, &args, &mut console).await,
        "migrate" | "reindex-search" => {
            let baseline = schema::migrate_db(pool, config.table_prefix()).await?;
            if command == "migrate" {
                writeln!(console.out, "{baseline:?}")?;
            } else {
                SearchIndex::backfill(&ctx.repo).await?;
                writeln!(console.out, "Search index rebuilt.")?;
            }
        }
        "search:reindex-embeddings" => {
            let Some(provider) = HttpEmbeddingProvider::from_config(config.embeddings()) else {
                return Err(invalid(
                    "embeddings are disabled (set EMBEDDINGS_PROVIDER=openai_compatible or ollama)",
                ));
            };
            let batch_size = match args.value("batch-size") {
                Some(raw) => raw
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=250).contains(n))
                    .ok_or_else(|| invalid("--batch-size must be between 1 and 250"))?,
                None => 50,
            };
            let force = args.has("force");
            let json_out = args.has("json");
            let summary =
                EmbeddingIndex::reindex_all(&ctx.repo, &provider, batch_size, force, |_| Ok(())).await?;
            if json_out {
                writeln!(
                    console.out,
                    "{}",
                    serde_json::to_string(&summary).map_err(|_| invalid("json encode failed"))?
                )?;
            } else {
                writeln!(
                    console.out,
                    "Embeddings reindexed: {} embedded, {} skipped, {} chunks written, {} orphan(s) pruned ({} scanned).",
                    summary.pages_embedded,
                    summary.pages_skipped,
                    summary.chunks_written,
                    summary.orphans_pruned,
                    summary.pages_scanned,
                )?;
            }
        }
        "notifications:send-digests" => {
            let raw_cadence = args
                .value("cadence")
                .ok_or_else(|| invalid("--cadence=<hourly|daily> is required"))?;
            let cadence = match DigestCadence::parse(raw_cadence) {
                Some(cadence @ (DigestCadence::Hourly | DigestCadence::Daily)) => cadence,
                _ => return Err(invalid("--cadence must be hourly or daily")),
            };
            let mail_cfg = oxshelf_mail::MailConfig::from_env(|key| config.get(key))
                .map_err(|_| invalid("mail configuration is invalid or incomplete"))?;
            let transport = mail_cfg
                .transport()
                .map_err(|_| invalid("mail transport could not be initialized"))?;
            let assets = crate::RuntimeAssets::resolve(root)?;
            let locale = config.get("APP_LANG").unwrap_or("en");
            let catalogs = oxshelf_lang::Catalogs::load(assets.root().join("lang"), None, locale)?;
            let translate = |lang: &str, key: &str| {
                use oxshelf_lang::Translator as _;
                catalogs.translate(&format!("notifications.{key}"), &[], Some(lang))
            };
            let manager = NotificationManager::new(&ctx.repo, config, &mail_cfg);
            let (summary, prune_error) = manager
                .flush_digests_with_report(cadence, &translate, transport.as_ref())
                .await?;
            if args.has("json") {
                let mut payload =
                    serde_json::to_value(&summary).map_err(|_| invalid("json encode failed"))?;
                if let Some(ref err) = prune_error
                    && let Some(obj) = payload.as_object_mut()
                {
                    obj.insert("prune_error".into(), serde_json::Value::String(err.clone()));
                }
                writeln!(
                    console.out,
                    "{}",
                    serde_json::to_string(&payload).map_err(|_| invalid("json encode failed"))?
                )?;
            } else {
                writeln!(
                    console.out,
                    "Watch digests ({}): {} email(s) sent ({} item(s)), {} dropped, {} delivery failure(s).",
                    summary.cadence,
                    summary.emails_sent,
                    summary.items_sent,
                    summary.items_dropped,
                    summary.delivery_failures,
                )?;
            }
            if let Some(ref err) = prune_error {
                writeln!(
                    console.err,
                    "Watch digest retention cleanup failed (deliveries remain acknowledged): {err}"
                )?;
            }
            if summary.delivery_failures > 0 || prune_error.is_some() {
                return Ok(1);
            }
        }
        "oxshelf:migrate-from-bookstack" => return upgrade::run(&ctx, &args, &mut console).await,
        "bookstack:assign-sort-rule" => return assign_sort(&ctx, &args, &mut console).await,
        "bookstack:cleanup-images" => {
            if args.has("force")
                && !args.has("no-interaction")
                && !console.ask_confirmation("Delete unused images? Ensure you have a backup. [y/N]")?
            {
                return Ok(0);
            }
            let disks = MediaStorage::new(config, root)?;
            let images = ImageService::new(&ctx.repo, &disks);
            let paths = images
                .cleanup_unused_images(!args.has("all"), !args.has("force"))
                .await?;
            if args.has("verbose") {
                for path in &paths {
                    writeln!(console.out, "{path:?}")?;
                }
            }
            if args.has("force") {
                writeln!(console.out, "{} image(s) deleted.", paths.len())?;
            } else {
                writeln!(
                    console.out,
                    "Dry run. {} unused image(s). Run with --force to delete.",
                    paths.len()
                )?;
            }
        }
        "bookstack:clear-activity" | "bookstack:clear-revisions" | "bookstack:clear-views" => {
            database::clear(&ctx, command, args.has("all"), console.out).await?;
        }
        "bookstack:copy-shelf-permissions" => return copy_shelves(&ctx, &args, &mut console).await,
        "bookstack:create-admin" => return create_admin(&ctx, &args, &mut console).await,
        "bookstack:delete-users" => {
            if !console.confirm(&args, "Delete all non-admin, non-system users? [y/N]")? {
                return Ok(0);
            }
            let admin = ctx.admin().await?;
            let users = ctx.table("users");
            let mut last = 0u32;
            let mut count = 0;
            loop {
                let ids: Vec<u32> = query_scalar(AssertSqlSafe(format!(
                    "SELECT id FROM {users} WHERE id>? AND system_name IS NULL ORDER BY id LIMIT 100"
                )))
                .bind(last)
                .fetch_all(pool)
                .await?;
                let final_batch = ids.len() < 100;
                for id in ids {
                    if ctx.repo.delete_non_admin_user(&admin, id).await? {
                        count += 1;
                    }
                    last = id;
                }
                if final_batch {
                    break;
                }
            }
            writeln!(console.out, "Deleted {count} user(s).")?;
        }
        "bookstack:refresh-avatar" => return refresh_avatar(&ctx, &args, &mut console).await,
        "bookstack:reset-mfa" => {
            let id = ctx.single_user(&args).await?;
            if !console.confirm(&args, &format!("Reset all MFA methods for user {id}? [y/N]"))? {
                return Ok(1);
            }
            ctx.repo.reset_user_mfa(&ctx.admin().await?, id).await?;
            crate::web::invalidate_file_sessions(config, root, id)?;
            writeln!(console.out, "User MFA methods have been reset.")?;
        }
        "oxshelf:sign-in-code" => {
            use oxshelf_core::access::sign_in_code;
            use time::{OffsetDateTime, format_description::well_known::Rfc3339};

            let key = config
                .app_key()
                .ok_or_else(|| invalid("APP_KEY is required to issue a sign-in code"))?;
            let id = ctx.single_user(&args).await?;
            let user = ctx
                .repo
                .external_session_candidate(id, None)
                .await?
                .ok_or_else(|| invalid("user not found"))?;
            let now = u64::try_from(OffsetDateTime::now_utc().unix_timestamp())?;
            let code = sign_in_code::issue(key.as_bytes(), id, user.security_epoch(), now)?;
            let expiry = sign_in_code::verify(key.as_bytes(), &code, now)?.expires_at();
            let expiry = OffsetDateTime::from_unix_timestamp(i64::try_from(expiry)?)?.format(&Rfc3339)?;
            let url = config.url(&["login", "code"])?;
            writeln!(
                console.out,
                "Sign-in code for user {id} ({}), valid for 15 minutes, until {expiry}. It works once:",
                user.user().email,
            )?;
            writeln!(console.out, "{code}")?;
            writeln!(
                console.out,
                "Enter it at {url}. Using it signs this user out everywhere else. MFA still applies."
            )?;
        }
        "bookstack:update-url" => return database::update_url(&ctx, &args, &mut console).await,
        "bookstack:db-utf8mb4" => {
            ctx.check_connection(&args)?;
            database::encoding_sql(&ctx, console.out).await?;
        }
        _ if command.starts_with("bookstack:regenerate-") => {
            ctx.check_connection(&args)?;
            rebuild(
                &ctx,
                command.trim_start_matches("bookstack:regenerate-"),
                console.out,
            )
            .await?;
        }
        _ => return Err(invalid("unknown command")),
    }
    Ok(0)
}

async fn mirror(ctx: &Context<'_>, command: &str, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    use oxshelf_core::mirror::apply::{self, Options};

    let slug = args.value("book").ok_or_else(|| invalid("--book is required"))?;
    let actor = if let Some(email) = args.value("user") {
        let table = ctx.table("users");
        let user: Option<u32> = query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE email=? AND system_name IS NULL"
        )))
        .bind(email)
        .fetch_optional(ctx.pool)
        .await?;
        let Some(id) = user else {
            writeln!(console.err, "Unknown --user account")?;
            return Ok(2);
        };
        ctx.repo.user_context(id).await?
    } else {
        ctx.admin().await?
    };
    let result = if command == "mirror:detach" {
        apply::detach(&ctx.repo, &actor, slug).await.map(|()| None)
    } else {
        let options = Options::default()
            .with_id_key(args.value("id-key").unwrap_or("id"))
            .with_files_url(args.value("files-url"))
            .with_images_url(args.value("images-url"))
            .with_allow_restricted_removal(args.has("allow-restricted-removal"))
            .with_skip_oversized(args.has("skip-oversized"))
            .with_dry_run(args.has("dry-run"));
        let folder = args.pos.first().ok_or_else(|| invalid("a folder is required"))?;
        apply::run(&ctx.repo, &actor, slug, Path::new(folder), &options)
            .await
            .map(Some)
    };
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            writeln!(console.err, "{error}")?;
            return Ok(if error.is_usage() { 2 } else { 1 });
        }
    };
    let written = match &report {
        Some(report) if args.has("json") => serde_json::to_writer(&mut console.out, report)
            .map_err(io::Error::from)
            .and_then(|()| writeln!(console.out)),
        Some(report) => write!(console.out, "{report}"),
        None => writeln!(console.out, "Mirror detached."),
    }
    .and_then(|()| console.out.flush());
    if let Err(error) = written {
        if args.has("dry-run") {
            let _ = writeln!(console.err, "The mirror preview could not be written: {error}");
            return Ok(1);
        }
        let status = match report {
            None => "The book is detached",
            Some(report) if report.has_changes() => "The mirror changes were saved",
            Some(_) => "The book already matched the folder",
        };
        let _ = writeln!(
            console.err,
            "{status}, but the report could not be written: {error}"
        );
        return Ok(3);
    }
    Ok(0)
}

async fn rebuild(ctx: &Context<'_>, index: &str, out: &mut (dyn Write + Send)) -> Result<()> {
    writeln!(out, "Rebuilding {index}…")?;
    out.flush()?;
    match index {
        "permissions" => JointPermissionBuilder::new(&ctx.repo).rebuild_for_all().await?,
        "references" => {
            ReferenceStore::new(&ctx.repo)
                .regenerate(&ctx.admin().await?, &CrossLinkParser::from_config(ctx.config))
                .await?
        }
        "search" => {
            SearchIndex::backfill_with_progress(&ctx.repo, |processed| {
                writeln!(out, "Processed {processed} entities.")?;
                out.flush()
            })
            .await?
        }
        _ => return Err(invalid("unknown index")),
    }
    writeln!(out, "Rebuilt {index}.")?;
    Ok(())
}

async fn create_admin(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let initial = args.has("initial");
    let generate = args.has("generate-password");
    if generate && args.has("password") {
        return Err(invalid(
            "--password and --generate-password are mutually exclusive",
        ));
    }
    let mut detail = |key, initial_default: Option<&str>, query| -> Result<String> {
        if let Some(value) = args.value(key).or(initial_default) {
            return Ok(value.to_owned());
        }
        if args.has("no-interaction") {
            return Err(invalid("required administrator details are missing"));
        }
        console.prompt(query)
    };
    let email = detail(
        "email",
        initial.then_some("admin@example.com"),
        "Email address for the new admin:",
    )?;
    let name = detail("name", initial.then_some("Admin"), "Name for the new admin:")?;
    let external = args.value("external-auth-id");
    #[cfg(unix)]
    let mut signals = if console.terminal_stdin
        && !generate
        && args.value("password").is_none()
        && external.is_none()
        && !args.has("no-interaction")
    {
        // Keep SIGINT/SIGTERM handling active from password entry through DB commit
        // because tokio's Unix signal handlers remain installed for process lifetime.
        Some(UnixSignals::install()?)
    } else {
        None
    };
    let password = if generate {
        Some(Alphanumeric.sample_string(&mut rand::rng(), 32))
    } else if let Some(password) = args.value("password") {
        Some(password.to_owned())
    } else if external.is_some() {
        None
    } else if args.has("no-interaction") {
        return Err(invalid("required administrator details are missing"));
    } else {
        match console
            .read_password(
                "Password for the new admin (at least 8 characters, at most 71 UTF-8 bytes):",
                #[cfg(unix)]
                signals.as_mut(),
            )
            .await?
        {
            PasswordRead::Entered(value) => Some(value),
            #[cfg(unix)]
            PasswordRead::Interrupted(code) => return Ok(code),
        }
    };
    if name.trim().chars().count() < 2 || email.trim().chars().count() < 5 {
        return Err(invalid(
            "provide an email address and a name of at least two characters",
        ));
    }
    let provisioned = {
        #[cfg(unix)]
        if let Some(signals) = signals.as_mut() {
            // Allow interruption during hashing, lock waits, and pre-commit queries,
            // then check once more before committing and await COMMIT without cancelling.
            let prepared = tokio::select! {
                result = ctx.repo.prepare_provision_admin(&name, &email, password.as_deref(), external, initial) => result?,
                code = signals.interrupted() => return Ok(code),
            };
            tokio::select! {
                biased;
                code = signals.interrupted() => {
                    let _ = prepared.rollback().await;
                    return Ok(code);
                }
                _ = std::future::ready(()) => {}
            }
            prepared.commit().await?
        } else {
            ctx.repo
                .provision_admin(&name, &email, password.as_deref(), external, initial)
                .await?
        }
        #[cfg(not(unix))]
        ctx.repo
            .provision_admin(&name, &email, password.as_deref(), external, initial)
            .await?
    };
    if provisioned.is_none() {
        writeln!(
            console.err,
            "Non-default admin already exists. Skipping account creation."
        )?;
        return Ok(2);
    }
    if generate {
        writeln!(console.out, "{}", password.as_deref().unwrap_or_default())?;
    } else {
        writeln!(console.out, "Admin account configured.")?;
    }
    Ok(0)
}

async fn assign_sort(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let rules = SortRules::new(&ctx.repo);
    let id = args.pos.first().copied().unwrap_or("0");
    if id == "0" {
        writeln!(console.out, "Available sort rules:")?;
        for rule in rules.list().await? {
            writeln!(console.out, "{}: {}", rule.id, rule.name)?;
        }
        return Ok(1);
    }
    let rule = rules.get(parse_id(id)?).await?;
    let selector = args.selector(&["all-books", "books-without-sort", "books-with-sort"])?;
    let existing = args.value("books-with-sort").map(parse_id).transpose()?;
    if !console.confirm(
        args,
        &format!("Assign sort rule {} to the selected books? [y/N]", rule.id),
    )? {
        return Ok(1);
    }
    let admin = ctx.admin().await?;
    let entities = ctx.table("entities");
    let containers = ctx.table("entity_container_data");
    let sorter = BookSorter::new(&ctx.repo);
    let mut last = 0u64;
    let mut count = 0;
    loop {
        let ids: Vec<u64> = query_scalar(AssertSqlSafe(format!(
            "SELECT e.id FROM {entities} e JOIN {containers} c ON c.entity_id=e.id AND c.entity_type=e.type
             WHERE e.type='book' AND e.deleted_at IS NULL AND e.id>? AND
             (? OR (? AND c.sort_rule_id IS NULL) OR c.sort_rule_id=?) ORDER BY e.id LIMIT 10"
        )))
        .bind(last)
        .bind(selector == "all-books")
        .bind(selector == "books-without-sort")
        .bind(existing)
        .fetch_all(ctx.pool)
        .await?;
        if ids.is_empty() {
            break;
        }
        for book in ids {
            sorter.update(&admin, book, &[], Some(rule.id)).await?;
            last = book;
            count += 1;
        }
    }
    writeln!(console.out, "Sort applied to {count} book(s).")?;
    Ok(0)
}

async fn copy_shelves(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let selector = args.selector(&["slug", "all"])?;
    if selector == "all" && !console.confirm(args, "Copy permissions from all shelves? Books on multiple shelves take the last shelf's permissions. [y/N]")? { return Ok(0); }
    let admin = ctx.admin().await?;
    let updater = PermissionsUpdater::new(&ctx.repo);
    let entities = ctx.table("entities");
    let ids: Vec<u64> = query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {entities} WHERE type='bookshelf' AND deleted_at IS NULL AND (? OR LOWER(slug)=LOWER(?)) ORDER BY id"
    ))).bind(selector == "all").bind(args.value("slug")).fetch_all(ctx.pool).await?;
    for &id in &ids {
        updater.copy_shelf_permissions_to_books(&admin, id).await?;
    }
    writeln!(console.out, "Permissions copied for {} shelf/shelves.", ids.len())?;
    Ok(0)
}

async fn refresh_avatar(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let template = ctx
        .config
        .avatar_url()
        .ok_or_else(|| invalid("avatar fetching is disabled"))?;
    let selector = args.selector(&["id", "email", "all", "users-without-avatars"])?;
    let users = ctx.table("users");
    let images = ctx.table("images");
    let selected = match selector {
        "id" | "email" => Some(ctx.single_user(args).await?),
        _ => None,
    };
    let records = query(AssertSqlSafe(format!(
        "SELECT u.id,u.email FROM {users} u LEFT JOIN {images} i ON i.id=u.image_id AND i.type='user'
         WHERE u.system_name IS NULL AND (? OR (? AND i.id IS NULL) OR u.id=?) ORDER BY u.id"
    )))
    .bind(selector == "all")
    .bind(selector == "users-without-avatars")
    .bind(selected)
    .fetch_all(ctx.pool)
    .await?;
    let records = records
        .iter()
        .map(|row| Ok((row.try_get::<u32, _>(0)?, row.try_get::<String, _>(1)?)))
        .collect::<sqlx::Result<Vec<_>>>()?;
    writeln!(
        console.out,
        "{} user(s) found to update avatars for.",
        records.len()
    )?;
    if !args.has("force") {
        writeln!(
            console.out,
            "Dry run. Run with --force to fetch and replace avatars."
        )?;
        return Ok(0);
    }
    if !records.is_empty()
        && !args.has("no-interaction")
        && !console.ask_confirmation("Fetch and replace avatars for the selected users? [y/N]")?
    {
        return Ok(0);
    }
    let disks = MediaStorage::new(ctx.config, ctx.root)?;
    let service = ImageService::new(&ctx.repo, &disks);
    let mut failed = false;
    for (id, email) in records {
        match service
            .refresh_user_avatar(ctx.config, template, id, &email)
            .await
        {
            Ok(pending) => {
                writeln!(console.out, "Updated avatar for user {id}.")?;
                if pending {
                    writeln!(
                        console.err,
                        "Old avatar cleanup pending for user {id}. Retry with bookstack:cleanup-images --force."
                    )?;
                }
            }
            Err(_) => {
                writeln!(console.err, "Avatar not updated for user {id}.")?;
                failed = true;
            }
        }
    }
    Ok(u8::from(failed))
}
