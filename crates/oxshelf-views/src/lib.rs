//! BookStack view rendering, icon resolution and public assets for OxShelf.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod constants;
mod files;
mod helpers;
mod icons;
mod loader;

pub use files::{PublicAsset, resolve_public_asset};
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
    fs, io,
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

/// A reusable renderer for BookStack layouts, partials and pages.
///
/// ```no_run
/// let engine = oxshelf_views::ViewEngine::new(".", None)?;
/// assert!(engine.compile_all()? > 0);
/// # Ok::<(), oxshelf_views::ViewError>(())
/// ```
pub struct ViewEngine {
    environment: Environment<ConfinedLoader>,
    roots: Vec<PathBuf>,
    english_editor: Map<String, Json>,
    editors: BTreeMap<&'static str, Map<String, Json>>,
    language_options: Json,
}

fn values(fields: &Map<String, Json>) -> ValueMap<'_> {
    fields
        .iter()
        .map(|(key, value)| (key.clone(), Value::Json(value)))
        .collect()
}

fn read_editor(root: &Path, locale: &str) -> io::Result<Option<Map<String, Json>>> {
    let relative = format!("{locale}/editor.json");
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
    /// let engine = oxshelf_views::ViewEngine::new(".", Some(std::path::Path::new("themes/custom")))?;
    /// # Ok::<(), oxshelf_views::ViewError>(())
    /// ```
    pub fn new(root: impl AsRef<Path>, theme: Option<&Path>) -> Result<Self, ViewError> {
        let root = root.as_ref();
        let base = root.join("resources/views");
        let theme_dir = |name| theme.map(|root| root.join(name)).filter(|dir| dir.is_dir());
        loader::validate_root(&base)?;
        let mut roots = vec![base];
        if let Some(overrides) = theme.map(|path| path.join("views")) {
            match loader::validate_root(&overrides) {
                Ok(()) => roots.insert(0, overrides),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let loader = ConfinedLoader { roots: roots.clone() };
        let icons = IconRegistry::new(root.join("resources/icons"), theme_dir("icons").as_deref())?;
        let lang = root.join("lang");
        let theme_lang = theme_dir("lang");
        let mut english_editor = read_editor(&lang, "en")?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing English editor catalog"))?;
        if let Some(theme_lang) = &theme_lang
            && let Some(overrides) = read_editor(theme_lang, "en")?
        {
            english_editor.extend(overrides);
        }
        let mut editors = BTreeMap::new();
        for &(locale, _) in LocaleManager::locale_map() {
            if locale == "en" {
                // English is the phrase catalog and the fallback for every locale.
                continue;
            }
            let mut messages = read_editor(&lang, locale)?.unwrap_or_default();
            if let Some(theme_lang) = &theme_lang
                && let Some(overrides) = read_editor(theme_lang, locale)?
            {
                messages.extend(overrides);
            }
            editors.insert(locale, messages);
        }
        let language_settings: Json = serde_json::from_slice(&fs::read(root.join("lang/en/settings.json"))?)
            .map_err(io::Error::other)?;
        let language_options = language_settings
            .get("language_select")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({"en":"English"}));
        let catalogs = Catalogs::load(&lang, theme_lang.as_deref(), "en")?;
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
            english_editor,
            editors,
            language_options,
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
        let request = RequestContext {
            locale: Some(locale.to_owned()),
            session,
            old_input: values(&req.old_input.0),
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
        metadata.insert("editor_translations".into(), Value::Json(&translations));
        metadata.insert("language_options".into(), Value::Json(&self.language_options));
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
        fn walk(root: &Path, prefix: &str, errors: &mut Vec<String>) -> io::Result<usize> {
            let mut count = 0;
            let mut directives = DirectiveTable::new();
            directives.register_directive("icon", false);
            for (name, kind) in loader::entries(&root.join(prefix))? {
                let relative = format!("{prefix}{name}");
                match kind {
                    EntryKind::Directory => count += walk(root, &format!("{relative}/"), errors)?,
                    EntryKind::Symlink => errors.push(format!(
                        "{}: symlinks are not allowed in view directories",
                        root.join(relative).display()
                    )),
                    EntryKind::File if name.ends_with(".blade.html") => {
                        let result = (|| -> Result<(), ViewError> {
                            let source = ConfinedLoader::read(root, &relative)?;
                            if source.text.contains("RUST-BLADE-TODO") || source.text.contains("todo(") {
                                return Err(helpers::fault("unresolved migration placeholder").into());
                            }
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
            count += walk(root, "", &mut errors)?;
        }
        if !errors.is_empty() {
            errors.sort();
            return Err(ViewError::Compile(errors.join("\n")));
        }
        Ok(count)
    }
}
