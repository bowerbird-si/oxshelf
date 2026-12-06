//! BookStack view rendering, icon resolution and public assets for OxShelf.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod constants;
mod files;
mod helpers;
mod icons;

pub use files::{PublicAsset, resolve_public_asset};
pub use icons::IconRegistry;
use oxblade::{
    compile::Program,
    engine::{Environment, Limits, Options, RequestContext},
    lexer::DirectiveTable,
    loader::{FilesystemLoader, Loader},
    span::FileId,
    value::{Value, ValueMap},
};
use oxshelf_lang::Catalogs;
use serde_json::{Map, Value as Json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

/// Request metadata supplied by the controller, never copied directly from a request body.
///
/// ```
/// let request = oxshelf_views::RenderRequestContext {
///     app_url: "https://example.test/kb".into(),
///     ..Default::default()
/// };
/// assert_eq!(request.app_url, "https://example.test/kb");
/// ```
#[derive(Clone, Default)]
pub struct RenderRequestContext {
    /// Canonical APP_URL including any mount path, or a root-relative mount path.
    /// For example, `"/kb"` keeps links on the current origin.
    pub app_url: String,
    /// Current URL for canonical and return links, for example `"/kb/books"`.
    pub current_url: String,
    /// Policy-generated script nonce, for example `"abc123"`.
    pub csp_nonce: String,
    /// Session CSRF token, for example `"session-token"`.
    pub csrf_token: String,
    /// Active locale (defaults to English), for example `"de"`.
    pub locale: String,
    /// Asset cache version, for example `"v26.09.3"`.
    pub asset_version: String,
    /// Session values and flash messages, for example `{"success": "Saved"}`.
    pub session: Map<String, Json>,
    /// Previously submitted fields, for example `{"name": "Guide"}`.
    pub old_input: Map<String, Json>,
    /// Named validation bags, for example `{"default": {"name": ["Required"]}}`.
    pub errors: Map<String, Json>,
    /// User summary fields, for example `{"id": 42, "name": "Sam"}`.
    /// `None` renders as a guest.
    pub user: Option<Map<String, Json>>,
    /// Preauthorized abilities, for example `{"settings-manage": true}`.
    /// Missing entries are denied. Entity keys are `ability:entity_type:id`.
    pub permissions: BTreeMap<String, bool>,
    /// Application settings, for example `{"app-name": "OxShelf"}`.
    pub settings: Map<String, Json>,
    /// Configuration values used by views, for example `{"auth.method": "standard"}`.
    pub config: Map<String, Json>,
    /// Current-user view preferences, for example `{"dark-mode-enabled": true}`.
    pub preferences: Map<String, Json>,
    /// Filtered URL query values, for example `{"term": "guide"}`.
    pub query: Map<String, Json>,
    /// Current route name, for example `"settings.category"`.
    pub route_name: String,
    /// Trusted theme output keyed by hook name, for example `{"head": "<meta ...>"}`.
    pub theme: BTreeMap<String, String>,
}

/// Errors arising from loading or rendering views.
///
/// ```
/// let error = oxshelf_views::ViewError::Data;
/// assert!(error.to_string().contains("JSON object"));
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ViewError {
    /// Invalid top-level view data, for example a JSON array.
    #[error("view data must be a JSON object")]
    Data,
    /// Deployment file error, for example a missing view directory.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// Template error, for example a malformed directive.
    #[error(transparent)]
    Blade(#[from] Box<oxblade::error::Error>),
    /// Invalid icon configuration, for example a duplicate icon set.
    #[error(transparent)]
    Icon(#[from] oxblade_icons::Error),
    /// A template could not compile, with its path and engine diagnostic.
    #[error("{0}")]
    Compile(String),
}

impl From<oxblade::error::Error> for ViewError {
    fn from(error: oxblade::error::Error) -> Self {
        Self::Blade(Box::new(error))
    }
}

/// A reusable renderer for BookStack layouts, partials and pages.
///
/// ```no_run
/// let engine = oxshelf_views::ViewEngine::new(".", None)?;
/// assert!(engine.compile_all()? > 0);
/// # Ok::<(), oxshelf_views::ViewError>(())
/// ```
pub struct ViewEngine {
    environment: Environment<FilesystemLoader>,
    roots: Vec<PathBuf>,
    editor_strings: Json,
}

fn values(fields: &Map<String, Json>) -> ValueMap<'_> {
    fields
        .iter()
        .map(|(key, value)| (key.clone(), Value::Json(value)))
        .collect()
}

impl ViewEngine {
    /// Loads the deployment's `resources/views`, `resources/icons` and `lang`.
    /// A trusted theme directory may provide `views`, `icons` and `lang` overrides.
    ///
    /// ```no_run
    /// let engine = oxshelf_views::ViewEngine::new(".", Some(std::path::Path::new("themes/custom")))?;
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn new(root: impl AsRef<Path>, theme: Option<&Path>) -> Result<Self, ViewError> {
        let root = root.as_ref();
        let base = root.join("resources/views");
        let theme_dir = |name| theme.map(|root| root.join(name)).filter(|dir| dir.is_dir());
        let (loader, roots) = match theme_dir("views") {
            Some(theme) => (FilesystemLoader::new(&theme).root(&base), vec![base, theme]),
            None => (FilesystemLoader::new(&base), vec![base]),
        };
        let icons = IconRegistry::new(root.join("resources/icons"), theme_dir("icons").as_deref())?;
        let editor_strings =
            serde_json::from_slice(&fs::read(root.join("lang/en/editor.json"))?).map_err(io::Error::other)?;
        let catalogs = Catalogs::load(root.join("lang"), theme_dir("lang").as_deref(), "en")?;
        let builder = Environment::builder(loader)
            .options(Options {
                limits: Limits {
                    depth: 32,
                    output: 4 * 1024 * 1024,
                    iterations: 20_000,
                    expansion: 20_000,
                },
                double_encode: true,
            })
            .work_limit(32 * 1024 * 1024)
            .translator(catalogs);
        Ok(Self {
            environment: helpers::register(builder, icons)?.build(),
            roots,
            editor_strings,
        })
    }

    /// Renders a dotted template name with JSON presentation data and immutable request state.
    /// Values passed to raw HTML slots must be sanitized or otherwise trusted before rendering.
    ///
    /// ```no_run
    /// # let engine = oxshelf_views::ViewEngine::new(".", None)?;
    /// let request = oxshelf_views::RenderRequestContext { csrf_token: "token".into(), ..Default::default() };
    /// let html = engine.render("errors.404", serde_json::json!({}), &request)?;
    /// assert!(html.contains("Page Not Found"));
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn render(&self, view: &str, data: Json, req: &RenderRequestContext) -> Result<String, ViewError> {
        let data = data.as_object().ok_or(ViewError::Data)?;
        let locale = if req.locale.is_empty() {
            "en"
        } else {
            req.locale.as_str()
        };
        let locale_data = serde_json::json!({ "app_locale": locale, "html_lang": constants::html_language(locale), "html_direction": if matches!(locale, "ar" | "fa" | "he") { "rtl" } else { "ltr" } });
        let mut user = req.user.as_ref().map(values).unwrap_or_default();
        user.insert("is_guest".into(), Value::Bool(req.user.is_none()));
        user.entry("has_app_access".into()).or_insert_with(|| {
            Value::Bool(req.user.is_some() || req.settings.get("app-public") == Some(&Json::Bool(true)))
        });
        let app_url = req.app_url.trim_end_matches('/');
        let mut context = ValueMap::new();
        for (key, map) in [
            ("settings", &req.settings),
            ("config", &req.config),
            ("preferences", &req.preferences),
            ("query", &req.query),
        ] {
            context.insert(key.into(), Value::Map(values(map)));
        }
        let user = Value::Map(user);
        context.insert("user".into(), user.clone());
        context.insert(
            "theme".into(),
            Value::Map(
                req.theme
                    .iter()
                    .map(|(key, html)| (key.clone(), Value::string(html.as_str())))
                    .collect(),
            ),
        );
        context.insert(
            "permissions".into(),
            Value::Map(
                req.permissions
                    .iter()
                    .map(|(key, allowed)| (key.clone(), Value::Bool(*allowed)))
                    .collect(),
            ),
        );
        for (key, value) in [
            ("app_url", app_url),
            ("current_url", req.current_url.as_str()),
            ("asset_version", req.asset_version.as_str()),
            ("route_name", req.route_name.as_str()),
        ] {
            context.insert(key.into(), Value::string(value));
        }
        context.insert("has_old_input".into(), Value::Bool(!req.old_input.is_empty()));
        let mut session = values(&req.session);
        session.insert("_token".into(), Value::string(req.csrf_token.as_str()));
        let request = RequestContext {
            locale: Some(locale.to_owned()),
            session,
            old_input: values(&req.old_input),
            errors: values(&req.errors),
            context,
            user: req.user.as_ref().map(|_| user),
            abilities: req
                .permissions
                .iter()
                .map(|(key, allowed)| (key.clone(), *allowed))
                .collect(),
            ..Default::default()
        };
        let mut metadata = ValueMap::new();
        metadata.insert("csp_nonce".into(), Value::string(req.csp_nonce.as_str()));
        metadata.insert("locale".into(), Value::Json(&locale_data));
        metadata.insert("editor_strings".into(), Value::Json(&self.editor_strings));
        Ok(self
            .environment
            .render_layers(view, [values(data), metadata], &request, None)?)
    }

    /// Compiles all base and override templates, including base templates shadowed by a theme.
    /// Reports every malformed file and rejects unresolved migration placeholders.
    ///
    /// ```no_run
    /// # let engine = oxshelf_views::ViewEngine::new(".", None)?;
    /// println!("Compiled {} views", engine.compile_all()?);
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn compile_all(&self) -> Result<usize, ViewError> {
        fn walk(
            loader: &FilesystemLoader,
            dir: &Path,
            prefix: &str,
            errors: &mut Vec<String>,
        ) -> io::Result<usize> {
            let mut count = 0;
            let mut directives = DirectiveTable::new();
            directives.register_directive("icon", false);
            for item in fs::read_dir(dir)? {
                let item = item?;
                let kind = item.file_type()?;
                let filename = item.file_name();
                let Some(filename) = filename.to_str() else {
                    continue;
                };
                if kind.is_dir() {
                    count += walk(loader, &item.path(), &format!("{prefix}{filename}."), errors)?;
                } else if kind.is_file()
                    && let Some(name) = filename.strip_suffix(".blade.html")
                {
                    let result = loader.load(&format!("{prefix}{name}")).and_then(|source| {
                        if source.text.contains("RUST-BLADE-TODO") || source.text.contains("todo(") {
                            return Err(helpers::fault("unresolved migration placeholder"));
                        }
                        Program::compile(FileId(0), &source.text, &directives)?;
                        Ok(())
                    });
                    if let Err(error) = result {
                        errors.push(format!("{}: {error}", item.path().display()));
                    }
                    count += 1;
                }
            }
            Ok(count)
        }
        let mut count = 0;
        let mut errors = Vec::new();
        for root in &self.roots {
            count += walk(&FilesystemLoader::new(root), root, "", &mut errors)?;
        }
        if !errors.is_empty() {
            errors.sort();
            return Err(ViewError::Compile(errors.join("\n")));
        }
        Ok(count)
    }
}
