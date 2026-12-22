use std::{
    collections::HashMap,
    fs::File,
    future::Future,
    io::{self, Read},
    path::{Component, Path},
    pin::Pin,
    time::Duration,
};

use dom_query::Document;
use laravel_rust_pdf_core::{MemoryResourceResolver, decode_data_uri};
use reqwest::{Client, StatusCode, header};
use rustix::fs::{CWD, Mode, OFlags, openat};
use url::{Host, Url};

use super::{HTML_CAP, PdfExportError, css, invalid_path};
use crate::{
    exports::{
        ExportFormatter,
        formatter::{app_base, app_link, data_uri},
        svg,
    },
    media::ImageService,
    ssr::{SsrUrlValidator, is_public},
};

const MAX_ASSET: u64 = 8 * 1024 * 1024;
const MAX_CSS: u64 = 1024 * 1024;
const MAX_TOTAL: u64 = 24 * 1024 * 1024;
const MAX_REQUESTS: usize = 96;
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const FILE_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const ASSET_NODES: &str = "img[src], link, style, [style]";

pub(super) struct Prepared {
    pub html: String,
    pub resolver: MemoryResourceResolver,
}

pub(super) async fn prepare(
    html: &str,
    formatter: &ExportFormatter<'_>,
    root: &Path,
    asset_root: &Path,
    inline: bool,
) -> Result<Prepared, PdfExportError> {
    let app = app_base(formatter.config).ok_or(PdfExportError::Render)?;
    let mut assets = Assets {
        app: app.clone(),
        formatter,
        root,
        asset_root,
        inline,
        validator: SsrUrlValidator::new(formatter.config.allowed_ssr_hosts(), false),
        remote: formatter.config.allow_untrusted_server_fetching() && !inline,
        resolver: MemoryResourceResolver::new(),
        cached: HashMap::new(),
        remaining: MAX_TOTAL,
        requests: MAX_REQUESTS,
    };
    let html = strip_active(html, inline);
    let jobs = collect(&html);
    if jobs.len() > 10_000 {
        return Err(PdfExportError::Limit);
    }
    let mut output_budget = HTML_CAP;
    let mut replacements = Vec::with_capacity(jobs.len());
    for job in jobs {
        let mut replacement = Replacement::default();
        if let Some(url) = job.image {
            replacement.image = assets.asset(&app, &url, Kind::Image).await;
        }
        if let Some(url) = job.stylesheet {
            replacement.stylesheet = assets.stylesheet(&app, &url, 0).await;
        }
        if let Some(css) = job.css {
            replacement.css = Some(assets.styles(&app, &css, 0).await);
        }
        if let Some(css) = job.inline_css {
            replacement.inline_css = Some(assets.styles(&app, &css, 0).await);
        }
        let additional: usize = [
            &replacement.image,
            &replacement.stylesheet,
            &replacement.css,
            &replacement.inline_css,
        ]
        .into_iter()
        .flatten()
        .map(String::len)
        .sum();
        output_budget = output_budget
            .checked_sub(additional)
            .ok_or(PdfExportError::Limit)?;
        replacements.push(replacement);
    }
    let html = apply(&html, replacements, inline);
    if html.len() > HTML_CAP {
        return Err(PdfExportError::Limit);
    }
    Ok(Prepared {
        html,
        resolver: assets.resolver,
    })
}

#[derive(Default)]
struct Job {
    image: Option<String>,
    stylesheet: Option<String>,
    css: Option<String>,
    inline_css: Option<String>,
}

#[derive(Default)]
struct Replacement {
    image: Option<String>,
    stylesheet: Option<String>,
    css: Option<String>,
    inline_css: Option<String>,
}

fn collect(html: &str) -> Vec<Job> {
    let doc = Document::from(html);
    doc.select(ASSET_NODES)
        .nodes()
        .iter()
        .map(|node| {
            let name = node.node_name();
            let attribute = |name| node.attr(name).map(|value| value.to_string());
            Job {
                image: (name.as_deref() == Some("img"))
                    .then(|| attribute("src"))
                    .flatten(),
                stylesheet: (name.as_deref() == Some("link")
                    && node.attr("rel").is_some_and(|rel| {
                        rel.split_ascii_whitespace()
                            .any(|part| part.eq_ignore_ascii_case("stylesheet"))
                    }))
                .then(|| attribute("href"))
                .flatten(),
                css: (name.as_deref() == Some("style")).then(|| node.text().to_string()),
                inline_css: attribute("style"),
            }
        })
        .collect()
}

fn apply(html: &str, replacements: Vec<Replacement>, inline: bool) -> String {
    let doc = Document::from(html);
    for (node, replacement) in doc.select(ASSET_NODES).nodes().iter().zip(replacements) {
        match node.node_name().as_deref() {
            Some("img") => {
                node.remove_attrs(&["src", "srcset"]);
                if let Some(src) = replacement.image {
                    node.set_attr("src", &src);
                }
            }
            Some("link") => {
                if let Some(css) = replacement.stylesheet {
                    let css = embed_css(&css);
                    // Preserve linked stylesheet media restrictions without copying arbitrary attributes.
                    let media = node
                        .attr("media")
                        .map(|m| crate::markdown::escape(&m))
                        .unwrap_or_default();
                    node.replace_with_html(format!(r#"<style media="{media}">{css}</style>"#));
                } else {
                    node.remove_from_parent();
                }
            }
            Some("style") => node.set_text(embed_css(&replacement.css.unwrap_or_default())),
            _ => {}
        }
        if let Some(css) = replacement.inline_css {
            node.set_attr("style", &css);
        }
    }
    if inline {
        doc.select_single("head").prepend_html(concat!(
            "<meta charset=\"utf-8\">",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"",
            "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; ",
            "img-src data:; font-src data:; base-uri 'none'; form-action 'none'\">",
        ));
    }
    crate::entities::restore_initial_line_feeds(&doc);
    doc.html().to_string()
}

fn embed_css(css: &str) -> String {
    // Style contents are HTML raw text. Prevent a loaded stylesheet from closing its element.
    css.replace('<', "\\3c ")
}

fn strip_active(html: &str, inline: bool) -> String {
    let doc = Document::from(html);
    doc.select("script, iframe, object, embed, base, template, noscript")
        .remove();
    doc.select("[background]").remove_attr("background");
    doc.select("[srcset]").remove_attr("srcset");
    if inline {
        // The command can be a full browser. Keep only the HTML elements and attributes
        // needed to print, and rebuild the few attributes which may carry resource URLs.
        for node in doc.select("*").nodes() {
            let name = node.node_name();
            let name = name.as_deref().unwrap_or_default();
            if !matches!(
                name,
                "html"
                    | "head"
                    | "title"
                    | "body"
                    | "link"
                    | "style"
                    | "div"
                    | "span"
                    | "p"
                    | "a"
                    | "img"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "main"
                    | "header"
                    | "footer"
                    | "section"
                    | "article"
                    | "nav"
                    | "aside"
                    | "hr"
                    | "br"
                    | "ul"
                    | "ol"
                    | "li"
                    | "dl"
                    | "dt"
                    | "dd"
                    | "b"
                    | "i"
                    | "small"
                    | "strong"
                    | "em"
                    | "u"
                    | "s"
                    | "sup"
                    | "sub"
                    | "kbd"
                    | "mark"
                    | "code"
                    | "pre"
                    | "blockquote"
                    | "details"
                    | "summary"
                    | "table"
                    | "caption"
                    | "thead"
                    | "tbody"
                    | "tfoot"
                    | "th"
                    | "td"
                    | "tr"
                    | "colgroup"
                    | "col"
                    | "figure"
                    | "figcaption"
                    | "bdi"
                    | "bdo"
                    | "abbr"
                    | "wbr"
                    | "ins"
                    | "del"
                    | "input"
            ) {
                node.remove_from_parent();
                continue;
            }
            for attr in node.attrs() {
                let attr = attr.name.local.as_ref();
                let allowed = matches!(
                    attr,
                    "class"
                        | "id"
                        | "title"
                        | "lang"
                        | "dir"
                        | "style"
                        | "media"
                        | "open"
                        | "width"
                        | "height"
                        | "alt"
                        | "colspan"
                        | "rowspan"
                        | "start"
                        | "value"
                        | "reversed"
                        | "type"
                        | "checked"
                        | "disabled"
                ) || matches!(
                    (name, attr),
                    ("img", "src") | ("link", "rel" | "href") | ("a", "href")
                );
                if !allowed {
                    node.remove_attr(attr);
                }
            }
            if name == "a"
                && node.attr("href").is_some_and(|href| {
                    !href.starts_with('#')
                        && !Url::parse(&href).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
                })
            {
                node.remove_attr("href");
            }
        }
    }
    crate::entities::restore_initial_line_feeds(&doc);
    doc.html().to_string()
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Image,
    CssAsset,
    Stylesheet,
}

struct Blob {
    bytes: Vec<u8>,
    mime: &'static str,
    effective_url: Url,
}

struct Assets<'a> {
    app: Url,
    formatter: &'a ExportFormatter<'a>,
    root: &'a Path,
    asset_root: &'a Path,
    inline: bool,
    remote: bool,
    validator: SsrUrlValidator,
    resolver: MemoryResourceResolver,
    cached: HashMap<(Url, Kind), Option<String>>,
    remaining: u64,
    requests: usize,
}

impl Assets<'_> {
    fn asset_url(&self, base: &Url, raw: &str) -> Option<Url> {
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with('#') || raw.contains('\\') || raw.len() > 8192 {
            return None;
        }
        let mut url = if raw.starts_with('/') && !raw.starts_with("//") && base.origin() == self.app.origin()
        {
            app_link(&self.app, raw)?
        } else {
            base.join(raw).ok()?
        };
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some()
        {
            return None;
        }
        url.set_fragment(None);
        Some(url)
    }

    async fn asset(&mut self, base: &Url, raw: &str, kind: Kind) -> Option<String> {
        if raw
            .trim()
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        {
            let payload = decode_data_uri(raw.trim(), MAX_ASSET as usize).ok()?;
            if let Some(safe) = svg::sanitize(&payload.bytes) {
                return Some(data_uri("image/svg+xml", &safe));
            }
            let mime = asset_mime(kind, &payload.bytes)?;
            return Some(data_uri(mime, &payload.bytes));
        }
        let url = self.asset_url(base, raw)?;
        let key = (url.clone(), kind);
        if let Some(cached) = self.cached.get(&key) {
            return cached.clone();
        }
        let reference = self.load(url, kind).await.map(|blob| {
            if self.inline {
                data_uri(blob.mime, &blob.bytes)
            } else {
                let suffix = match blob.mime {
                    "image/svg+xml" => "svg",
                    "font/ttf" => "ttf",
                    "font/otf" => "otf",
                    _ => "asset",
                };
                let name = format!("oxshelf-assets/{}.{suffix}", self.cached.len());
                self.resolver.insert(&name, blob.bytes);
                name
            }
        });
        if self.cached.len() < MAX_REQUESTS {
            self.cached.insert(key, reference.clone());
        }
        reference
    }

    async fn stylesheet(&mut self, base: &Url, raw: &str, depth: u8) -> Option<String> {
        if depth > 6 {
            return None;
        }
        let url = self.asset_url(base, raw)?;
        let blob = self.load(url, Kind::Stylesheet).await?;
        let body = std::str::from_utf8(&blob.bytes)
            .ok()?
            .trim_start_matches('\u{feff}');
        Some(self.styles(&blob.effective_url, body, depth).await)
    }

    fn styles<'a>(
        &'a mut self,
        base: &'a Url,
        css: &'a str,
        depth: u8,
    ) -> Pin<Box<dyn Future<Output = String> + Send + 'a>> {
        Box::pin(async move {
            if css.len() as u64 > MAX_CSS {
                return String::new();
            }
            let mut last = 0;
            let mut out = String::new();
            for (range, edit) in css::edits(css, self.inline) {
                out.push_str(&css[last..range.start]);
                match edit {
                    css::Edit::Asset(reference) => {
                        if let Some(url) = self.asset(base, &reference, Kind::CssAsset).await {
                            out.push_str(&format!(r#"url("{url}")"#));
                        } else {
                            out.push_str("none");
                        }
                    }
                    css::Edit::Import { reference, media } => {
                        if let Some(css) = self.stylesheet(base, &reference, depth + 1).await {
                            if media.is_empty() {
                                out.push_str(&css);
                            } else if media
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || " \n\r\t(),-.:/%".contains(c))
                            {
                                out.push_str(&format!("@media {media} {{ {css} }}"));
                            }
                        }
                    }
                    css::Edit::Remove => {}
                }
                if out.len() > HTML_CAP {
                    return String::new();
                }
                last = range.end;
            }
            out.push_str(&css[last..]);
            out
        })
    }

    async fn load(&mut self, url: Url, kind: Kind) -> Option<Blob> {
        if self.requests == 0 || self.remaining == 0 {
            return None;
        }
        self.requests -= 1;
        let cap = self.remaining.min(if kind == Kind::Stylesheet {
            MAX_CSS
        } else {
            MAX_ASSET
        });
        let (bytes, effective_url) = if self.formatter.disks.image_url_path(&url).is_ok() {
            if kind == Kind::Stylesheet {
                return None;
            }
            let images = ImageService::new(self.formatter.repo, self.formatter.disks);
            let (mime, bytes) = self.formatter.image_asset(&images, &url, cap).await.ok()?;
            self.remaining -= bytes.len() as u64;
            return Some(Blob {
                mime,
                bytes,
                effective_url: url,
            });
        } else if url.origin() == self.app.origin() {
            let path = url.path().strip_prefix(self.app.path())?;
            let path = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
            // Upload paths must always flow through the media service, never public/ or the network.
            if path.to_ascii_lowercase().starts_with("uploads/") {
                return None;
            }
            let path = format!("public/{path}");
            let root = self.root.to_path_buf();
            let asset_root = self.asset_root.to_path_buf();
            let bytes = tokio::task::spawn_blocking(move || match read_confined(&root, &path, cap) {
                Err(err) if err.kind() == io::ErrorKind::NotFound && asset_root != root => {
                    read_confined(&asset_root, &path, cap)
                }
                other => other,
            })
            .await
            .ok()?
            .ok()?;
            (bytes, url)
        } else if self.remote {
            tokio::time::timeout(Duration::from_secs(3), self.get(url, cap))
                .await
                .ok()??
        } else {
            return None;
        };
        self.remaining -= bytes.len() as u64;
        let (mime, bytes) = if kind != Kind::Stylesheet
            && let Some(safe) = svg::sanitize(&bytes)
        {
            ("image/svg+xml", safe)
        } else {
            (asset_mime(kind, &bytes)?, bytes)
        };
        Some(Blob {
            bytes,
            mime,
            effective_url,
        })
    }

    async fn get(&self, mut url: Url, cap: u64) -> Option<(Vec<u8>, Url)> {
        for hop in 0..=4 {
            // A redirect must never turn an arbitrary external reference into an
            // application or configured-storage request.
            if url.origin() == self.app.origin() || self.formatter.disks.image_url_path(&url).is_ok() {
                return None;
            }
            let (validated, sockets) = self.validator.validate(url.as_str()).await.ok()?;
            if sockets.iter().any(|socket| !is_public(socket.ip())) {
                return None;
            }
            let mut builder = Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(2))
                .read_timeout(Duration::from_secs(2));
            if let Some(Host::Domain(host)) = validated.host() {
                builder = builder.resolve_to_addrs(host, &sockets);
            }
            let mut response = builder.build().ok()?.get(validated.clone()).send().await.ok()?;
            let status = response.status();
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) && hop < 4
            {
                url = self.asset_url(
                    &validated,
                    response.headers().get(header::LOCATION)?.to_str().ok()?,
                )?;
                continue;
            }
            if !status.is_success() || response.content_length().is_some_and(|len| len > cap) {
                return None;
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.ok()? {
                if (bytes.len() + chunk.len()) as u64 > cap {
                    return None;
                }
                bytes.extend_from_slice(&chunk);
            }
            return Some((bytes, validated));
        }
        None
    }
}

fn asset_mime(kind: Kind, bytes: &[u8]) -> Option<&'static str> {
    if kind == Kind::Stylesheet {
        return Some("text/css");
    }
    if let Some(mime) = infer::get(bytes).map(|kind| kind.mime_type())
        && matches!(
            mime,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp" | "image/tiff"
        )
    {
        return Some(mime);
    }
    if kind != Kind::Image {
        if bytes.starts_with(b"\0\x01\0\0") {
            return Some("font/ttf");
        }
        if bytes.starts_with(b"OTTO") {
            return Some("font/otf");
        }
        if bytes.starts_with(b"wOFF") {
            return Some("font/woff");
        }
        if bytes.starts_with(b"wOF2") {
            return Some("font/woff2");
        }
    }
    None
}

pub(super) fn confined_dir(root: &Path, relative: &str) -> io::Result<File> {
    let mut dir = openat(
        CWD,
        if root.is_absolute() { "/" } else { "." },
        DIR_FLAGS,
        Mode::empty(),
    )?;
    for component in root.components() {
        match component {
            Component::Normal(name) => dir = openat(&dir, name, DIR_FLAGS, Mode::empty())?,
            Component::ParentDir => dir = openat(&dir, "..", DIR_FLAGS, Mode::empty())?,
            Component::RootDir | Component::CurDir => {}
            _ => return Err(invalid_path()),
        }
    }
    if !relative.is_empty() {
        for part in relative.split('/') {
            check_name(part)?;
            dir = openat(&dir, part, DIR_FLAGS, Mode::empty())?;
        }
    }
    Ok(File::from(dir))
}

fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', '\0']) {
        return Err(invalid_path());
    }
    Ok(())
}

pub(super) fn open_at(dir: &File, name: &str) -> io::Result<File> {
    check_name(name)?;
    let file = File::from(openat(dir, name, FILE_FLAGS, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(invalid_path());
    }
    Ok(file)
}

pub(super) fn read_at(dir: &File, name: &str, cap: u64) -> io::Result<Vec<u8>> {
    let file = open_at(dir, name)?;
    if file.metadata()?.len() > cap {
        return Err(invalid_path());
    }
    let mut out = Vec::new();
    file.take(cap + 1).read_to_end(&mut out)?;
    if out.len() as u64 > cap {
        return Err(invalid_path());
    }
    Ok(out)
}

pub(super) fn read_confined(root: &Path, path: &str, cap: u64) -> io::Result<Vec<u8>> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    read_at(&confined_dir(root, parent)?, name, cap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::OxShelfConfig, media::MediaStorage, repository::Repository, schema::TablePrefix};
    use sqlx::mysql::MySqlPoolOptions;

    #[test]
    fn public_reads_are_confined_and_bounded() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir(root.join("public"))?;
        std::fs::write(root.join("secret"), b"private")?;
        std::fs::write(root.join("public/style.css"), b"p{}")?;
        std::os::unix::fs::symlink(root.join("secret"), root.join("public/file"))?;
        std::os::unix::fs::symlink(root, root.join("public/dir"))?;
        assert_eq!(read_confined(root, "public/style.css", 3)?, b"p{}");
        for blocked in [
            "public/style.css",
            "public/file",
            "public/dir/secret",
            "public/../secret",
        ] {
            assert!(read_confined(root, blocked, 2).is_err());
        }
        assert!(read_confined(root, "public/dir/secret", 100).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn assets_and_nested_styles_are_prepared_before_command() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir_all(root.join("public/css"))?;
        // Asset classification uses the same magic-byte check for local and external resources.
        let png = b"\x89PNG\r\n\x1a\nAAAAAAAAAA";
        std::fs::write(root.join("public/dot.png"), png)?;
        std::fs::write(
            root.join("public/theme.css"),
            r#"@import "./css/nested.css" print; .style { color: red }"#,
        )?;
        std::fs::write(
            root.join("public/css/nested.css"),
            r#".nested { background-image: url('../dot.png') }"#,
        )?;
        let config = OxShelfConfig::from_pairs([("APP_URL", "https://example.test/")])?;
        let pool = MySqlPoolOptions::new().connect_lazy("mysql://unused@127.0.0.1/unused")?;
        let repo = Repository::new(pool, TablePrefix::default());
        let disks = MediaStorage::new(&config, root)?;
        let actor = crate::auth::UserContext::guest_fixture();
        let formatter = ExportFormatter::new(&repo, &actor, &disks, &config);
        let html = r#"<html><head><link rel="stylesheet" href="/theme.css"><link rel="stylesheet" href="//denied.invalid/other.css"></head><body background="file:///private"><img src="/dot.png"><img src="http://denied.invalid/remote.png"><p style="background:u\72l('file:///private');width:1px">Text</p></body></html>"#;
        for inline in [false, true] {
            let prepared = prepare(html, &formatter, root, root, inline).await?;
            for denied in ["denied.invalid", "file://", "<link"] {
                assert!(!prepared.html.contains(denied), "{denied}: {}", prepared.html);
            }
            assert!(prepared.html.contains("@media print"));
            assert!(prepared.html.contains(".nested"));
            if inline {
                assert_eq!(prepared.html.matches("data:image/png;base64,").count(), 2);
            } else {
                use laravel_rust_pdf_core::{BaseContext, EngineOptions, ResourceResolver};
                let resolve = |reference| {
                    prepared
                        .resolver
                        .resolve(reference, &BaseContext::default(), &EngineOptions::default())
                };
                assert_eq!(resolve("oxshelf-assets/0.asset")?.bytes, png);
                assert!(resolve("https://denied.invalid/remote.png").is_err());
                assert!(resolve("/etc/passwd").is_err());
            }
        }
        Ok(())
    }
}
