//! Permission-checked global command palette component (`ox-cmd-palette`).

use super::{WireHost, framework_error};
use oxshelf_core::{
    collaboration::TagRepo,
    entities::ListingSort,
    models::EntityType,
    permissions::Permission,
    search::{SearchOptions, SearchRunner, SearchScope},
};
use oxwire::{Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

async fn content_guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    let has_actor = cx
        .request()
        .extension::<WireHost>()
        .and_then(|host| host.actor.as_ref())
        .is_some();
    if has_actor {
        Ok(())
    } else {
        Err(laravel::abort(403))
    }
}

#[oxwire::component(
    name = "ox-cmd-palette",
    view = "oxshelf-wire::cmd-palette",
    script = "src/web/wire-views/cmd-palette.js",
    guard = content_guard
)]
#[derive(Default, Deserialize, Serialize)]
struct CmdPalette {
    query: String,
    #[locked]
    last_seq: u64,
    #[locked]
    page_id: Option<u64>,
    #[locked]
    page_headings_json: String,
    #[locked]
    edit_url: String,
    #[locked]
    new_url: String,
    #[locked]
    new_label: String,
    #[locked]
    export_pdf_url: String,
    #[locked]
    is_page: bool,
    #[locked]
    can_navigate: bool,
}

impl oxwire::Hooks for CmdPalette {
    fn updated(&mut self, path: &oxwire::Path<'_>, _: &mut Cx) -> oxwire::Result<()> {
        if matches!(path.segments(), ["query"]) {
            self.query = self.query.chars().take(200).collect();
        }
        Ok(())
    }
}

#[oxwire::actions]
impl CmdPalette {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let _ = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if let Some(shell) = host.v2_shell.as_ref() {
            self.can_navigate = host.app.uses_v2_shell() && host.app.scripts_filtered();
            self.is_page = matches!(shell.screen, super::v2::V2Screen::Page(_));
            self.page_id = shell.page_id;
            self.edit_url = shell.edit_url.clone().unwrap_or_default();
            self.new_url = shell.new_url.clone().unwrap_or_default();
            self.new_label = shell.new_label.clone();
            self.export_pdf_url = shell.export_pdf_url.clone().unwrap_or_default();
            self.page_headings_json =
                serde_json::to_string(&shell.page_headings).unwrap_or_else(|_| "[]".to_owned());
        }
        Ok(())
    }

    pub fn set_query(&mut self, query: String) {
        self.last_seq = self.last_seq.saturating_add(1);
        self.query = query.chars().take(200).collect();
    }

    pub fn set_query_seq(&mut self, query: String, seq: u64) {
        if seq <= self.last_seq {
            return;
        }
        self.last_seq = seq;
        self.query = query.chars().take(200).collect();
    }

    pub fn clear(&mut self) {
        self.last_seq = self.last_seq.saturating_add(1);
        self.query.clear();
    }

    pub async fn refresh_page(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let Some(page_id) = self.page_id else {
            return Ok(());
        };
        let Some(link) = host
            .app
            .repo
            .resolve_link(actor, page_id)
            .await
            .map_err(|err| framework_error(err.into()))?
        else {
            self.page_headings_json = "[]".to_owned();
            self.edit_url.clear();
            self.export_pdf_url.clear();
            return Ok(());
        };
        let headings = crate::web::wiki::v2_page_headings_for_actor(&host.app, actor, &link.page)
            .await
            .map_err(framework_error)?;
        self.page_headings_json = serde_json::to_string(&headings).unwrap_or_else(|_| "[]".to_owned());
        let page_base_path = crate::web::wiki::url(&link.page.entity, &link.book_slug, false);
        let can_edit = oxshelf_core::permissions::PermissionApplicator::new(&host.app.repo, actor)
            .check_ownable_user_access(&link.page.entity, Permission::PageUpdate)
            .await
            .map_err(|err| framework_error(err.into()))?;
        self.edit_url = if can_edit {
            host.app.location(&format!("{page_base_path}/edit"))
        } else {
            String::new()
        };
        self.export_pdf_url = host.app.location(&format!("{page_base_path}/export/pdf"));
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let repo = &host.app.repo;
        let term = self.query.trim();
        let needle = term.to_lowercase();
        let can_navigate = self.can_navigate && host.app.uses_v2_shell() && host.app.scripts_filtered();

        let mut results = Vec::new();
        let mut recent = Vec::new();
        if !term.is_empty() {
            let options = SearchOptions::parse(term, !actor.is_guest());
            let page = SearchRunner::new(repo, actor)
                .with_embeddings(host.app.embedding_provider())
                .run(&options, SearchScope::All, 1, 10)
                .await
                .map_err(|err| framework_error(err.into()))?;
            for item in page.results {
                let mut url = match item.entity.key.kind {
                    EntityType::Shelf => host.app.location(&format!("/shelves/{}", item.entity.slug)),
                    EntityType::Book => host.app.location(&format!("/books/{}", item.entity.slug)),
                    EntityType::Chapter => {
                        let book = item.book_slug.as_deref().unwrap_or_default();
                        host.app
                            .location(&format!("/books/{book}/chapter/{}", item.entity.slug))
                    }
                    EntityType::Page => {
                        let book = item.book_slug.as_deref().unwrap_or_default();
                        host.app
                            .location(&format!("/books/{book}/page/{}", item.entity.slug))
                    }
                };
                if item.entity.key.kind == EntityType::Page
                    && let Some(ref anchor) = item.matched_anchor
                {
                    url.push('#');
                    url.push_str(anchor);
                }
                let base_sub = item.book_name.or(item.book_slug).unwrap_or_default();
                let subtitle = match item.matched_heading.as_deref() {
                    Some(heading) if !base_sub.is_empty() => format!("{base_sub} · § {heading}"),
                    Some(heading) => format!("§ {heading}"),
                    None => base_sub,
                };
                results.push(json!({
                    "id": item.entity.key.id,
                    "kind": item.entity.key.kind.as_str(),
                    "name": item.entity.name,
                    "subtitle": subtitle,
                    "matched_anchor": item.matched_anchor,
                    "url": url,
                }));
            }
        } else {
            let latest = repo
                .visible_entities_page(actor, EntityType::Page, (ListingSort::Updated, true), 6, 0)
                .await
                .map_err(|err| framework_error(err.into()))?;
            for item in latest {
                if item.draft {
                    continue;
                }
                let book = item.book_slug.as_deref().unwrap_or_default();
                recent.push(json!({
                    "id": item.entity.key.id,
                    "kind": "page",
                    "name": item.entity.name,
                    "subtitle": book,
                    "url": host.app.location(&format!("/books/{book}/page/{}", item.entity.slug)),
                }));
            }
        }

        let headings: Vec<Value> = serde_json::from_str::<Vec<Value>>(&self.page_headings_json)
            .unwrap_or_default()
            .into_iter()
            .filter(|h| {
                let text = h.get("text").and_then(Value::as_str).unwrap_or_default();
                let id = h.get("id").and_then(Value::as_str).unwrap_or_default();
                !id.is_empty() && (needle.is_empty() || text.to_lowercase().contains(&needle))
            })
            .take(8)
            .collect();

        let tag_rows = TagRepo::new(repo)
            .list_navigable_with_counts(actor, term, "", true, true, 0)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let tags: Vec<Value> = tag_rows
            .into_iter()
            .take(5)
            .map(|row| {
                let label = match row.value.as_deref().filter(|v| !v.is_empty()) {
                    Some(val) => format!("{}: {}", row.name, val),
                    None => row.name.clone(),
                };
                let filter = match row.value.as_deref().filter(|v| !v.is_empty()) {
                    Some(val) => format!("[{}={}]", row.name, val),
                    None => format!("[{}]", row.name),
                };
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("term", &filter)
                    .finish();
                json!({
                    "key": format!("{}-{}", row.name, row.value.as_deref().unwrap_or("")),
                    "label": label,
                    "usages": row.usages,
                    "url": host.app.location(&format!("/search?{query}")),
                })
            })
            .collect();

        let settings_dest = super::v2::settings_destination(actor);
        let mut actions = Vec::new();
        if !self.edit_url.is_empty() {
            actions.push(json!({
                "id": "edit",
                "label": "Edit this page",
                "keywords": "write modify edit",
                "href": self.edit_url,
                "ox": "",
                "kbd": "E",
                "navigable": false,
            }));
        }
        if !self.new_url.is_empty() {
            let label = if self.new_label.is_empty() {
                "New page".to_owned()
            } else {
                self.new_label.clone()
            };
            actions.push(json!({
                "id": "new",
                "label": label,
                "keywords": "create add new",
                "href": self.new_url,
                "ox": "",
                "kbd": "C",
                "navigable": false,
            }));
        }
        actions.push(json!({
            "id": "theme",
            "label": "Toggle dark mode",
            "keywords": "light dark theme appearance",
            "href": "",
            "ox": "theme",
            "kbd": "D",
            "navigable": false,
        }));
        if self.is_page {
            actions.push(json!({
                "id": "wide",
                "label": "Toggle wide mode",
                "keywords": "full width table diagram wide",
                "href": "",
                "ox": "wide",
                "kbd": "W",
                "navigable": false,
            }));
            actions.push(json!({
                "id": "copylink",
                "label": "Copy page link",
                "keywords": "copy share link url",
                "href": "",
                "ox": "copylink",
                "kbd": "",
                "navigable": false,
            }));
        }
        if !self.export_pdf_url.is_empty() && actor.has(Permission::ContentExport) {
            actions.push(json!({
                "id": "export-pdf",
                "label": "Export PDF",
                "keywords": "download print pdf export",
                "href": self.export_pdf_url,
                "ox": "",
                "kbd": "",
                "navigable": false,
            }));
        }
        actions.push(json!({
            "id": "library",
            "label": "Open Library",
            "keywords": "books shelves library browse",
            "href": host.app.location("/books"),
            "ox": "",
            "kbd": "",
            "navigable": can_navigate,
        }));
        if let Some(dest) = settings_dest {
            actions.push(json!({
                "id": "settings",
                "label": "Open Settings",
                "keywords": "admin settings preferences",
                "href": host.app.location(dest),
                "ox": "",
                "kbd": "",
                "navigable": false,
            }));
        }
        let filtered_actions: Vec<Value> = actions
            .into_iter()
            .filter(|a| {
                if needle.is_empty() {
                    return true;
                }
                let label = a.get("label").and_then(Value::as_str).unwrap_or_default();
                let kw = a.get("keywords").and_then(Value::as_str).unwrap_or_default();
                label.to_lowercase().contains(&needle) || kw.contains(&needle)
            })
            .collect();

        Ok(json!({
            "query": self.query,
            "has_query": !term.is_empty(),
            "last_seq": self.last_seq,
            "results": results,
            "results_count": results.len(),
            "recent": recent,
            "headings": headings,
            "tags": tags,
            "actions": filtered_actions,
            "can_navigate": can_navigate,
        }))
    }
}
