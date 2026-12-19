//! BookStack view rendering, icon resolution and public assets for OxShelf.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod constants;
mod files;
mod helpers;
mod icons;
mod loader;
mod theme_views;

pub use theme_views::ThemeViews;

pub use files::{PublicAsset, confined_file, resolve_public_asset, resolve_theme_asset};
pub use icons::IconRegistry;
use loader::{ConfinedLoader, EntryKind};
use oxblade::{
    compile::Program,
    engine::{Environment, Limits, Options, RequestContext},
    lexer::DirectiveTable,
    span::FileId,
    value::{Value, ValueMap},
};
use oxshelf_lang::{Catalogs, LocaleManager};
use serde_json::{Map, Value as Json};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

const DEFAULT_ASSET_VERSION: &str = "v26.09.3";

/// Previously submitted form fields with credential fields discarded on construction.
///
/// ```
/// use oxshelf_views::OldInput;
/// use serde_json::json;
/// let fields = [("email".into(), json!("sam@example.test"))];
/// let input: OldInput = fields.into_iter().collect();
/// ```
#[derive(Clone, Default)]
pub struct OldInput(Map<String, Json>);

impl FromIterator<(String, Json)> for OldInput {
    fn from_iter<T: IntoIterator<Item = (String, Json)>>(fields: T) -> Self {
        Self(
            fields
                .into_iter()
                .filter(|(key, _)| {
                    !["password", "password_confirmation", "current_password"]
                        .iter()
                        .any(|name| key.eq_ignore_ascii_case(name))
                })
                .collect(),
        )
    }
}

impl OldInput {
    /// Returns the filtered form fields as a JSON map.
    pub fn as_map(&self) -> &Map<String, Json> {
        &self.0
    }
}

impl From<Map<String, Json>> for OldInput {
    fn from(fields: Map<String, Json>) -> Self {
        fields.into_iter().collect()
    }
}

/// Request metadata supplied by the controller, never copied directly from a request body.
///
/// ```
/// let request = oxshelf_views::RenderRequestContext {
///     app_url: "https://example.test/kb".into(),
///     ..Default::default()
/// };
/// assert_eq!(request.app_url, "https://example.test/kb");
/// ```
#[derive(Clone)]
pub struct RenderRequestContext {
    /// Canonical APP_URL including any mount path, or a root-relative mount path.
    /// Internal links use only the mount path and stay on the current origin.
    pub app_url: String,
    /// Absolute application base for the JavaScript HTTP client, for example `"https://wiki.example/kb"`.
    pub base_url: String,
    /// Current root-relative URL for canonical and return links, for example `"/kb/books"`.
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
    pub old_input: OldInput,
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

impl Default for RenderRequestContext {
    fn default() -> Self {
        Self {
            app_url: Default::default(),
            base_url: Default::default(),
            current_url: Default::default(),
            csp_nonce: Default::default(),
            csrf_token: Default::default(),
            locale: Default::default(),
            asset_version: DEFAULT_ASSET_VERSION.into(),
            session: Default::default(),
            old_input: Default::default(),
            errors: Default::default(),
            user: Default::default(),
            permissions: Default::default(),
            settings: Default::default(),
            config: Default::default(),
            preferences: Default::default(),
            query: Default::default(),
            route_name: Default::default(),
            theme: Default::default(),
        }
    }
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

/// Compiles a migrated template using the same template directives as the runtime.
pub fn check_theme_template(source: &str) -> Result<(), ViewError> {
    if source.contains("RUST-BLADE-TODO") {
        return Err(helpers::fault("unresolved migration placeholder").into());
    }
    let mut directives = DirectiveTable::new();
    directives.register_directive("icon", false);
    Program::compile(FileId(0), source, &directives)?;
    let template = oxblade::parser::parse(FileId(0), source, &directives).template;
    let mut sources = oxblade::span::SourceMap::default();
    let _ = sources.add("theme template", source);
    let checker = oxblade::check::Checker::new(&TEMPLATE_TYPES, &sources, &PreflightHelpers);
    if let Some(error) = checker
        .check(&template, &oxblade::check::Scope::default())
        .diagnostics
        .into_iter()
        .find(|item| matches!(item.code, "unknown-helper" | "unknown-method"))
    {
        return Err(helpers::fault(error.message).into());
    }
    Ok(())
}

static TEMPLATE_TYPES: std::sync::LazyLock<oxblade::shape::TypeRegistry> =
    std::sync::LazyLock::new(oxblade::shape::TypeRegistry::default);

struct PreflightHelpers;

impl oxblade::check::Resolver for PreflightHelpers {
    fn include(&self, _: &str) -> Option<&oxblade::ast::Template> {
        None
    }

    fn component(&self, _: &str) -> Option<oxblade::check::ComponentDefinition<'_>> {
        None
    }

    fn framework_helper_available(&self, name: &str) -> bool {
        matches!(name, "old" | "csrf_token" | "error" | "@auth" | "@can")
    }

    fn has_helper(&self, name: &str) -> bool {
        // Keep this in sync with the app helpers registered in helpers::register.
        matches!(
            name,
            "icon"
                | "url"
                | "external_url"
                | "versioned_asset"
                | "setting"
                | "preference"
                | "integer_setting"
                | "permission"
                | "supported_editor"
                | "page_editor_type"
                | "is_empty"
                | "first_key"
                | "append_items"
                | "matches"
                | "matches_or_contains"
                | "config"
                | "current_user"
                | "trusted_html"
                | "css_url"
                | "theme"
                | "user_can"
                | "method_field"
                | "title"
                | "limit"
                | "entity_url"
                | "flash_html"
        )
    }
}

fn theme_loader(
    base: PathBuf,
    theme: Option<&Path>,
    modules: &[PathBuf],
    adjacent: ThemeViews,
) -> Result<ConfinedLoader, ViewError> {
    let mut loader = ConfinedLoader {
        roots: Vec::new(),
        adjacent,
    };
    loader.prepend_location(base)?;
    for module in modules {
        loader.prepend_location(module.join("views"))?;
    }
    if let Some(theme) = theme {
        loader.prepend_location(theme.join("views"))?;
        loader.prepend_location(theme.to_path_buf())?;
    }
    loader.adjacent.validate(|name| {
        ConfinedLoader::find_in_roots(&loader.roots, name)
            .map_err(io::Error::other)?
            .map(|_| ())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("registered template {name:?} not found"),
                )
            })
    })?;
    Ok(loader)
}

/// Validates the merged theme registry and its template references without loading an app.
/// The deployment root supplies the same built-in fallback views used by the renderer.
pub fn validate_theme_registry(root: &Path, theme: &Path, modules: &[PathBuf]) -> Result<(), ViewError> {
    let adjacent = ThemeViews::load(modules.iter().map(PathBuf::as_path).chain([theme]))?;
    theme_loader(root.join("resources/views"), Some(theme), modules, adjacent)?;
    Ok(())
}

/// A reusable renderer for BookStack layouts, partials and pages.
///
/// ```no_run
/// let engine = oxshelf_views::ViewEngine::new("crates/oxshelf", None)?;
/// assert!(engine.compile_all()? > 0);
/// # Ok::<(), oxshelf_views::ViewError>(())
/// ```
pub struct ViewEngine {
    environment: Environment<ConfinedLoader>,
    roots: Vec<PathBuf>,
    theme_root: Option<PathBuf>,
    english_editor: Map<String, Json>,
    editors: BTreeMap<&'static str, Map<String, Json>>,
    language_options: BTreeMap<&'static str, Json>,
    blocks: oxshelf_core::theming::ViewBlockManager,
}

fn values(fields: &Map<String, Json>) -> ValueMap<'_> {
    fields
        .iter()
        .map(|(key, value)| (key.clone(), Value::Json(value)))
        .collect()
}

fn read_catalog(root: &Path, locale: &str, group: &str) -> io::Result<Option<Map<String, Json>>> {
    let relative = format!("{locale}/{group}.json");
    match files::confined_file(root, &relative) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn editor_translations(english: &Map<String, Json>, local: Option<&Map<String, Json>>) -> Map<String, Json> {
    english
        .iter()
        .filter_map(|(key, phrase)| {
            let phrase = phrase.as_str()?;
            let translation = local
                .and_then(|catalog| catalog.get(key))
                .and_then(Json::as_str)
                .unwrap_or(phrase);
            Some((phrase.to_owned(), Json::String(translation.to_owned())))
        })
        .collect()
}

impl ViewEngine {
    /// Loads the deployment's `resources/views`, `resources/icons` and `lang`.
    /// A trusted theme directory may provide `views`, `icons` and `lang` overrides.
    /// View and icon loading uses descriptor-relative `O_NOFOLLOW` opens on Unix.
    /// On other platforms it uses metadata checks and requires an application-owned,
    /// read-only deployment tree to prevent concurrent changes between check and open.
    ///
    /// ```no_run
    /// let engine = oxshelf_views::ViewEngine::new("crates/oxshelf", Some(std::path::Path::new("themes/custom")))?;
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn new(root: impl AsRef<Path>, theme: Option<&Path>) -> Result<Self, ViewError> {
        Self::with_theme_modules(root, theme, &[])
    }

    /// Loads views, icons and catalogs using enabled module roots in folder order.
    /// Reads optional `oxshelf-theme.json` at the theme root. Entries target partials
    /// loaded via `@include`. A missing priority defaults to 50.
    ///
    /// ```json
    /// {
    ///   "render_before": [
    ///     {"target_view": "layouts.parts.custom-head", "local_view": "overrides.notice", "priority": 10}
    ///   ],
    ///   "render_after": [],
    ///   "view_blocks": [
    ///     {"id": "theme-notice", "location": "home-default", "default_position": "left",
    ///      "label": "Notices", "template": "overrides.notice"}
    ///   ]
    /// }
    /// ```
    ///
    /// ```no_run
    /// use std::path::{Path, PathBuf};
    /// let theme = Path::new("themes/example");
    /// let modules: Vec<PathBuf> = vec![theme.join("modules/extra")];
    /// let views = oxshelf_views::ViewEngine::with_theme_modules(".", Some(theme), &modules)?;
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn with_theme_modules(
        root: impl AsRef<Path>,
        theme: Option<&Path>,
        modules: &[PathBuf],
    ) -> Result<Self, ViewError> {
        Self::with_theme_views(
            root,
            theme,
            modules,
            ThemeViews::load(modules.iter().map(PathBuf::as_path).chain(theme))?,
        )
    }

    /// Builds the renderer with a Rust-configured adjacent-include registry instead of a manifest.
    ///
    /// ```no_run
    /// let views = oxshelf_views::ViewEngine::with_theme_views("crates/oxshelf", None, &[], Default::default())?;
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn with_theme_views(
        root: impl AsRef<Path>,
        theme: Option<&Path>,
        modules: &[PathBuf],
        adjacent: ThemeViews,
    ) -> Result<Self, ViewError> {
        let root = root.as_ref();
        let base = root.join("resources/views");
        loader::validate_root(&base)?;
        let loader = theme_loader(base, theme, modules, adjacent)?;
        let roots = loader.roots.clone();
        let icon_roots: Vec<_> = theme
            .into_iter()
            .chain(modules.iter().map(PathBuf::as_path))
            .map(|path| path.join("icons"))
            .collect();
        let icons = IconRegistry::with_overrides(
            root.join("resources/icons"),
            icon_roots.iter().map(PathBuf::as_path),
        )?;
        let lang = root.join("lang");
        let lang_overrides: Vec<_> = modules
            .iter()
            .map(PathBuf::as_path)
            .chain(theme)
            .map(|path| path.join("lang"))
            .collect();
        for path in &lang_overrides {
            match loader::validate_root(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut editors = BTreeMap::new();
        for &(locale, _) in LocaleManager::locale_map() {
            let base = read_catalog(&lang, locale, "editor")?;
            if locale == "en" && base.is_none() {
                return Err(io::Error::new(io::ErrorKind::NotFound, "missing English editor catalog").into());
            }
            let mut messages = base.unwrap_or_default();
            for path in &lang_overrides {
                if let Some(overrides) = read_catalog(path, locale, "editor")? {
                    messages.extend(overrides);
                }
            }
            editors.insert(locale, messages);
        }
        let english_editor = editors.remove("en").unwrap_or_default();
        let mut keys = Map::new();
        // Keep the English catalogue's established option order, then add any locale-only entries.
        for locale in std::iter::once("en").chain(
            LocaleManager::locale_map()
                .iter()
                .map(|&(locale, _)| locale)
                .filter(|locale| *locale != "en"),
        ) {
            for path in std::iter::once(&lang).chain(&lang_overrides) {
                if let Some(table) = read_catalog(path, locale, "settings")?
                    && let Some(labels) = table.get("language_select").and_then(Json::as_object)
                {
                    keys.extend(labels.keys().map(|key| (key.clone(), Json::Null)));
                }
            }
        }
        keys.entry("en").or_insert(Json::Null);
        let catalogs = Catalogs::load_layered(&lang, lang_overrides.iter().map(PathBuf::as_path), "en")?;
        let language_options = LocaleManager::locale_map()
            .iter()
            .map(|&(locale, _)| {
                use oxshelf_lang::Translator;
                let labels: Map<String, Json> = keys
                    .keys()
                    .filter_map(|code| {
                        let key = format!("settings.language_select.{code}");
                        let label = catalogs.translate(&key, &[], Some(locale));
                        (label != key).then(|| (code.clone(), Json::String(label)))
                    })
                    .collect();
                let labels = if labels.is_empty() {
                    serde_json::json!({"en":"English"})
                } else {
                    Json::Object(labels)
                };
                (locale, labels)
            })
            .collect();
        let blocks = loader.adjacent.blocks.clone();
        let builder = Environment::builder(loader)
            .options(
                Options::default()
                    .with_limits(
                        Limits::default()
                            .with_depth(32)
                            // Layout sections and includes each charge their rendered bytes.
                            // Allow a 2 MiB page body to pass through the export layout.
                            .with_output(12 * 1024 * 1024)
                            .with_iterations(20_000)
                            .with_expansion(20_000),
                    )
                    .with_double_encode(true),
            )
            .work_limit(32 * 1024 * 1024)
            .translator(catalogs);
        let builder = oxblade_basecoat::register(builder)?;
        Ok(Self {
            environment: helpers::register(builder, icons)?.build(),
            roots,
            theme_root: theme.map(Path::to_owned),
            english_editor,
            editors,
            language_options,
            blocks,
        })
    }

    /// Checks for a view using the same confined roots and precedence as rendering.
    pub fn has_view(&self, name: &str) -> Result<bool, ViewError> {
        Ok(ConfinedLoader::find_in_roots(&self.roots, name)?.is_some())
    }

    /// Returns the layout blocks declared by the active theme and modules.
    pub fn view_blocks(&self) -> &oxshelf_core::theming::ViewBlockManager {
        &self.blocks
    }

    /// Renders a dotted template name with JSON presentation data and immutable request state.
    /// Values passed to raw HTML slots must be sanitized or otherwise trusted before rendering.
    ///
    /// ```no_run
    /// # let engine = oxshelf_views::ViewEngine::new("crates/oxshelf", None)?;
    /// let request = oxshelf_views::RenderRequestContext { csrf_token: "token".into(), ..Default::default() };
    /// let html = engine.render("errors.404", serde_json::json!({}), &request)?;
    /// assert!(html.contains("Page Not Found"));
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn render(&self, view: &str, data: Json, req: &RenderRequestContext) -> Result<String, ViewError> {
        self.render_view(view, data, req, None)
    }

    /// Renders a named Blade fragment with the same theme, translations and request state as a page.
    ///
    /// ```no_run
    /// # let engine = oxshelf_views::ViewEngine::new(".", None)?;
    /// let request = oxshelf_views::RenderRequestContext::default();
    /// let data = serde_json::json!({"filters": {}, "activities": [], "activity_types": [],
    ///     "list_options": {"sort_control": {"options": {"created_at": "Date"}}}});
    /// let card = engine.render_fragment("settings.audit", "audit-log", data, &request)?;
    /// assert!(card.contains("item-list"));
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn render_fragment(
        &self,
        view: &str,
        fragment: &str,
        data: Json,
        req: &RenderRequestContext,
    ) -> Result<String, ViewError> {
        self.render_view(view, data, req, Some(fragment))
    }

    fn render_view(
        &self,
        view: &str,
        data: Json,
        req: &RenderRequestContext,
        fragment: Option<&str>,
    ) -> Result<String, ViewError> {
        let data = data.as_object().ok_or(ViewError::Data)?;
        let locale = if req.locale.is_empty() {
            "en"
        } else {
            req.locale.as_str()
        };
        let translations = Json::Object(editor_translations(
            &self.english_editor,
            self.editors.get(locale),
        ));
        let locale_data = serde_json::json!({ "app_locale": locale, "html_lang": constants::html_language(locale), "html_direction": if LocaleManager::is_rtl(locale) { "rtl" } else { "ltr" } });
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
            (
                "base_url",
                if req.base_url.is_empty() {
                    app_url
                } else {
                    req.base_url.trim_end_matches('/')
                },
            ),
            ("current_url", req.current_url.as_str()),
            ("asset_version", req.asset_version.as_str()),
            ("route_name", req.route_name.as_str()),
        ] {
            context.insert(key.into(), Value::string(value));
        }
        context.insert("has_old_input".into(), Value::Bool(!req.old_input.0.is_empty()));
        let mut session = values(&req.session);
        session.insert("_token".into(), Value::string(req.csrf_token.as_str()));
        let mut request = RequestContext::default()
            .with_locale(locale)
            .with_session(session)
            .with_old_input(values(&req.old_input.0))
            .with_errors(values(&req.errors))
            .with_context(context)
            .with_abilities(
                req.permissions
                    .iter()
                    .map(|(key, allowed)| (key.clone(), *allowed))
                    .collect(),
            );
        if req.user.is_some() {
            request = request.with_user(user);
        }
        let mut metadata = ValueMap::new();
        metadata.insert("csp_nonce".into(), Value::string(req.csp_nonce.as_str()));
        metadata.insert("locale".into(), Value::Json(&locale_data));
        metadata.insert("editor_translations".into(), Value::Json(&translations));
        let options = self
            .language_options
            .get(locale)
            .or_else(|| self.language_options.get("en"));
        if let Some(options) = options {
            metadata.insert("language_options".into(), Value::Json(options));
        }
        Ok(self.environment.render_layers(
            &format!("{}{view}", theme_views::UNWRAPPED),
            [values(data), metadata],
            &request,
            fragment,
        )?)
    }

    /// Compiles all base and override templates, including base templates shadowed by a theme.
    /// Reports every malformed file and rejects unresolved migration placeholders.
    ///
    /// ```no_run
    /// # let engine = oxshelf_views::ViewEngine::new("crates/oxshelf", None)?;
    /// println!("Compiled {} views", engine.compile_all()?);
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn compile_all(&self) -> Result<usize, ViewError> {
        fn walk(root: &Path, prefix: &str, theme: bool, errors: &mut Vec<String>) -> io::Result<usize> {
            let mut count = 0;
            for (name, kind) in loader::entries(&root.join(prefix))? {
                if theme
                    && prefix.is_empty()
                    && matches!(name.as_str(), "views" | "modules" | "icons" | "lang" | "public")
                {
                    continue;
                }
                let relative = format!("{prefix}{name}");
                match kind {
                    EntryKind::Directory => count += walk(root, &format!("{relative}/"), theme, errors)?,
                    EntryKind::Symlink => errors.push(format!(
                        "{}: symlinks are not allowed in view directories",
                        root.join(relative).display()
                    )),
                    EntryKind::File if name.ends_with(".blade.html") => {
                        let result = (|| -> Result<(), ViewError> {
                            let source = ConfinedLoader::read(root, &relative)?;
                            if source.text.contains("RUST-BLADE-TODO") {
                                return Err(helpers::fault("unresolved migration placeholder").into());
                            }
                            let mut directives = DirectiveTable::new();
                            directives.register_directive("icon", false);
                            Program::compile(FileId(0), &source.text, &directives)?;
                            Ok(())
                        })();
                        if let Err(error) = result {
                            errors.push(format!("{}: {error}", root.join(relative).display()));
                        }
                        count += 1;
                    }
                    _ => {}
                }
            }
            Ok(count)
        }
        let mut count = 0;
        let mut errors = Vec::new();
        for root in &self.roots {
            count += walk(root, "", self.theme_root.as_ref() == Some(root), &mut errors)?;
        }
        if !errors.is_empty() {
            errors.sort();
            return Err(ViewError::Compile(errors.join("\n")));
        }
        Ok(count)
    }
}
