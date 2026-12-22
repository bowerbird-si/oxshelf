mod assets;
mod css;

use std::{io, os::unix::fs::PermissionsExt, path::Path, process::Stdio, sync::Arc, time::Duration};

use dom_query::Document as Html;
use laravel_rust_pdf_core::{Document, EngineOptions, FontRegistration, MediaType, PaperSize};
use tokio::{io::AsyncReadExt, process::Command};

use super::{ExportFormatter, formatter::app_base};
use crate::{config::ExportPageSize, markdown::escape};
use assets::{confined_dir, read_confined};

const HTML_CAP: usize = 16 * 1024 * 1024;
const PDF_CAP: u64 = 64 * 1024 * 1024;

/// Failures producing a PDF, with secrets and document content excluded from diagnostics.
///
/// ```
/// use oxshelf_core::exports::PdfExportError;
/// assert_eq!(PdfExportError::Timeout.to_string(), "PDF converter timed out");
/// ```
#[derive(Debug, thiserror::Error)]
pub enum PdfExportError {
    /// Prepared HTML or PDF exceeds its byte budget.
    #[error("PDF export exceeds its byte limit")]
    Limit,
    /// Timed out waiting for resource preparation or the external executable.
    #[error("PDF converter timed out")]
    Timeout,
    /// Process, temporary file, or rendering failure.
    #[error("PDF conversion failed")]
    Render,
    /// The external converter exited unsuccessfully.
    #[error("PDF converter exited unsuccessfully ({0})")]
    Exit(std::process::ExitStatus),
}

/// Converts contained export HTML into a PDF using the configured engine.
///
/// ```no_run
/// # async fn example(formatter: &oxshelf_core::exports::ExportFormatter<'_>) -> Result<(), oxshelf_core::exports::PdfExportError> {
/// let generator = oxshelf_core::exports::PdfGenerator::new(formatter, std::path::Path::new("."));
/// let pdf = generator.render("<h1>Notes</h1>").await?;
/// assert!(pdf.starts_with(b"%PDF-"));
/// # Ok(())
/// # }
/// ```
pub struct PdfGenerator<'a> {
    formatter: &'a ExportFormatter<'a>,
    root: &'a Path,
    asset_root: &'a Path,
}

impl<'a> PdfGenerator<'a> {
    /// Uses the project root for deployment assets, fonts and the wkhtmltopdf override.
    pub fn new(formatter: &'a ExportFormatter<'a>, root: &'a Path) -> Self {
        Self {
            formatter,
            root,
            asset_root: root,
        }
    }

    /// Reads static `public/` assets from a separate root, leaving fonts and operator tools in the data directory.
    ///
    /// ```
    /// # fn example<'a>(pdf: oxshelf_core::exports::PdfGenerator<'a>, assets: &'a std::path::Path) {
    /// let pdf = pdf.with_asset_root(assets);
    /// # }
    /// ```
    pub fn with_asset_root(mut self, root: &'a Path) -> Self {
        self.asset_root = root;
        self
    }

    /// The active BookStack engine key used by the export layout.
    pub fn engine(&self) -> &'static str {
        let config = self.formatter.config;
        if config.export_pdf_command().is_some() {
            "command"
        } else if config.allow_untrusted_server_fetching() && config.wkhtmltopdf_binary(self.root).is_some() {
            "wkhtml"
        } else {
            "dompdf"
        }
    }

    /// Renders pre-contained HTML as PDF bytes.
    pub async fn render(&self, html: &str) -> Result<Vec<u8>, PdfExportError> {
        if html.len() > HTML_CAP {
            return Err(PdfExportError::Limit);
        }
        let config = self.formatter.config;
        let size = match config.export_page_size() {
            ExportPageSize::A4 => "A4",
            ExportPageSize::Letter => "Letter",
        };
        let html = preprocess(html, app_base(config).as_ref());
        if let Some(command) = config.export_pdf_command() {
            let html = if config.allow_untrusted_server_fetching() {
                html
            } else {
                self.prepare(&html, true).await?.html
            };
            return run_external(
                Command::new(command.executable()),
                command.args(),
                html,
                config.export_pdf_command_timeout(),
            )
            .await;
        }
        if config.allow_untrusted_server_fetching()
            && let Some(binary) = config.wkhtmltopdf_binary(self.root)
        {
            let args = [
                "--print-media-type",
                "--outline",
                "--page-size",
                size,
                "{input_html_path}",
                "{output_pdf_path}",
            ]
            .map(str::to_owned);
            return run_external(
                Command::new(binary),
                &args,
                html,
                config.export_pdf_command_timeout(),
            )
            .await;
        }
        let prepared = self.prepare(&html, false).await?;
        let root = self.root.to_path_buf();
        let permit = RENDER_LIMIT.acquire().await.map_err(|_| PdfExportError::Render)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            render_builtin(prepared, &root, size)
        })
        .await
        .map_err(|_| PdfExportError::Render)?
    }

    async fn prepare(&self, html: &str, inline: bool) -> Result<assets::Prepared, PdfExportError> {
        tokio::time::timeout(
            Duration::from_secs(15),
            assets::prepare(html, self.formatter, self.root, self.asset_root, inline),
        )
        .await
        .map_err(|_| PdfExportError::Timeout)?
    }
}

static RENDER_LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn preprocess(html: &str, base: Option<&url::Url>) -> String {
    let doc = Html::from(html);
    doc.select("details").set_attr("open", "open");
    for iframe in doc.select("iframe").nodes() {
        let raw = iframe.attr("src");
        let raw = raw.as_deref().map(str::trim).unwrap_or_default();
        let url = if raw.starts_with("//") {
            url::Url::parse(&format!("https:{raw}")).ok()
        } else if raw.is_empty() {
            None
        } else {
            url::Url::parse(raw)
                .ok()
                .or_else(|| base.and_then(|base| base.join(raw).ok()))
        };
        if let Some(url) = url.filter(|url| matches!(url.scheme(), "http" | "https")) {
            let link = escape(url.as_str());
            iframe.replace_with_html(format!(r#"<p><a href="{link}">{link}</a></p>"#));
        } else {
            iframe.remove_from_parent();
        }
    }
    crate::entities::restore_initial_line_feeds(&doc);
    doc.html().to_string()
}

fn render_builtin(prepared: assets::Prepared, root: &Path, size: &str) -> Result<Vec<u8>, PdfExportError> {
    let mut options = EngineOptions::default();
    options.default_font = "DejaVu Sans".into();
    options.default_media_type = MediaType::Print;
    options.default_paper_size = PaperSize::named(size.to_ascii_lowercase());
    register_fonts(&mut options, root);
    let mut doc = Document::with_options(options).with_resolver(Arc::new(prepared.resolver));
    doc.load_html(prepared.html);
    doc.output().map_err(|error| {
        // The library may put document-derived data in diagnostics. Leave it out of application logs.
        if matches!(error, laravel_rust_pdf_core::PdfError::LimitExceeded(_)) {
            PdfExportError::Limit
        } else {
            PdfExportError::Render
        }
    })
}

fn register_fonts(options: &mut EngineOptions, root: &Path) {
    for (name, bold, italic) in [
        ("DejaVuSans.ttf", false, false),
        ("DejaVuSans-Bold.ttf", true, false),
        ("DejaVuSans-Oblique.ttf", false, true),
        ("DejaVuSans-BoldOblique.ttf", true, true),
    ] {
        if let Ok(bytes) = read_confined(
            Path::new("/usr/share/fonts/truetype/dejavu"),
            name,
            8 * 1024 * 1024,
        ) {
            options.registered_fonts.push(
                FontRegistration::new("DejaVu Sans", bytes)
                    .with_bold(bold)
                    .with_italic(italic),
            );
        }
    }
    let Ok(dir) = confined_dir(root, "storage/fonts/dompdf") else {
        return;
    };
    let Ok(entries) = rustix::fs::Dir::read_from(&dir) else {
        return;
    };
    let mut budget = 32 * 1024 * 1024;
    let mut names = entries
        .take(128)
        .filter_map(Result::ok)
        .filter_map(|entry| Some(entry.file_name().to_str().ok()?.to_owned()))
        .filter(|name| name.ends_with(".ttf"))
        .collect::<Vec<_>>();
    names.sort();
    for name in names {
        let Some((family, bold, italic)) = font_face(&name) else {
            continue;
        };
        let Ok(bytes) = assets::read_at(&dir, &name, budget.min(8 * 1024 * 1024)) else {
            continue;
        };
        budget -= bytes.len() as u64;
        options
            .registered_fonts
            .retain(|f| !f.family.eq_ignore_ascii_case(&family) || f.bold != bold || f.italic != italic);
        options.registered_fonts.push(
            FontRegistration::new(family, bytes)
                .with_bold(bold)
                .with_italic(italic),
        );
    }
}

fn font_face(name: &str) -> Option<(String, bool, bool)> {
    let mut parts = name.strip_suffix(".ttf")?.split('-');
    let mut family = String::new();
    for c in parts.next()?.chars() {
        if c.is_ascii_uppercase() {
            family.push(' ');
        }
        family.extend(c.to_lowercase());
    }
    let variant = match parts.next().unwrap_or("Normal") {
        "Regular" => "normal".to_owned(),
        variant => variant.to_ascii_lowercase(),
    };
    Some((
        family.trim().to_owned(),
        variant.contains("bold"),
        variant.contains("italic") || variant.contains("oblique"),
    ))
}

async fn run_external(
    mut command: Command,
    args: &[String],
    html: String,
    timeout: Duration,
) -> Result<Vec<u8>, PdfExportError> {
    let dir = tempfile::Builder::new()
        .prefix("oxshelf-pdf-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|_| PdfExportError::Render)?;
    let input = dir.path().join("input.html");
    let output = dir.path().join("output.pdf");
    tokio::fs::write(&input, html)
        .await
        .map_err(|_| PdfExportError::Render)?;
    let mut child = command
        .args(args.iter().map(|arg| {
            arg.replace("{input_html_path}", &input.to_string_lossy())
                .replace("{output_pdf_path}", &output.to_string_lossy())
        }))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| PdfExportError::Render)?;
    let mut group = ProcessGroup(
        child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
    );
    let result = tokio::time::timeout(timeout, async {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                status = child.wait() => {
                    let status = status.map_err(|_| PdfExportError::Render)?;
                    return if status.success() { Ok(()) } else { Err(PdfExportError::Exit(status)) };
                }
                _ = interval.tick() => {
                    if tokio::fs::symlink_metadata(&output).await.is_ok_and(|m| m.len() > PDF_CAP) {
                        return Err(PdfExportError::Limit);
                    }
                }
            }
        }
    })
    .await;
    // A renderer or wrapper can exit before its workers. Kill that group even when the
    // leader reported success, before interpreting or opening its output.
    group.terminate();
    match result {
        Ok(Ok(())) => {}
        other => {
            let _ = child.wait().await;
            other.map_err(|_| PdfExportError::Timeout)??;
        }
    }
    let (parent, name) = (dir.path(), "output.pdf");
    let file = assets::open_at(
        &confined_dir(parent, "").map_err(|_| PdfExportError::Render)?,
        name,
    )
    .map_err(|_| PdfExportError::Render)?;
    let mut bytes = Vec::new();
    tokio::fs::File::from_std(file)
        .take(PDF_CAP + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| PdfExportError::Render)?;
    if bytes.len() as u64 > PDF_CAP {
        return Err(PdfExportError::Limit);
    }
    if !bytes.starts_with(b"%PDF-") {
        return Err(PdfExportError::Render);
    }
    Ok(bytes)
}

struct ProcessGroup(Option<rustix::process::Pid>);

impl ProcessGroup {
    fn terminate(&mut self) {
        if let Some(group) = self.0.take() {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // On cancellation Tokio's kill-on-drop child handling also queues the leader for reaping.
        self.terminate();
    }
}

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid export asset path")
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel_rust_pdf_core::MemoryResourceResolver;

    #[test]
    fn iframe_links_and_details_are_prepared() {
        let html = preprocess(
            r#"<iframe src="//example.test/embed?a=1&amp;b=2"></iframe><iframe src="jAvAsCrIpT:bad"></iframe><iframe src="file:///private"></iframe><details><summary>More</summary></details>"#,
            None,
        );
        assert!(html.contains(r#"<p><a href="https://example.test/embed?a=1&amp;b=2">"#));
        assert!(html.contains(r#"<details open="open">"#));
        for removed in ["iframe", "private", "bad"] {
            assert!(!html.contains(removed));
        }
    }

    #[test]
    fn builtin_outputs_pdf_17() -> Result<(), PdfExportError> {
        let pdf = render_builtin(
            assets::Prepared {
                html: "<h1>PDF test</h1>".into(),
                resolver: MemoryResourceResolver::new(),
            },
            Path::new("."),
            "A4",
        )?;
        assert!(pdf.starts_with(b"%PDF-1.7"));
        Ok(())
    }

    #[test]
    fn builtin_embeds_css_background_from_the_resolver() -> Result<(), Box<dyn std::error::Error>> {
        let mut resolver = MemoryResourceResolver::new();
        resolver.insert(
            "background.png",
            laravel_rust_image::Image::create(6, 6)?.to_png()?.into_bytes(),
        );
        let pdf = render_builtin(
            assets::Prepared {
                html: "<div style='width:40px;height:40px;background-image:url(background.png)'>Proof</div>"
                    .into(),
                resolver,
            },
            Path::new("."),
            "A4",
        )?;
        assert!(
            pdf.windows(b"/Subtype /Image".len())
                .any(|part| part == b"/Subtype /Image")
        );
        Ok(())
    }

    #[test]
    fn font_filename_selects_bookstack_family_and_face() {
        assert_eq!(
            font_face("MyCustomFont-BoldItalic.ttf"),
            Some(("my custom font".into(), true, true))
        );
        assert_eq!(
            font_face("MyCustomFont-Regular.ttf"),
            Some(("my custom font".into(), false, false))
        );
    }
}
