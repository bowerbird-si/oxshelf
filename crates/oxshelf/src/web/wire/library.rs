//! Reactive dense Library view (`ox-library`) for `/books` and `/shelves`.

use super::{
    WireHost, framework_error,
    v2::{V2Screen, all_visible_entities, hue_class, initials, safe_image_url},
};
use crate::web::{
    graph::{status, status_choices, status_label},
    wiki::relative_activity_time,
};
use oxshelf_core::{
    collaboration::TagRepo,
    entities::ListingSort,
    knowledge_graph::WorkflowStatus,
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    settings::SettingsRepo,
    trash::TrashCan,
};
use oxwire::{Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_SELECTED: usize = 1000;
const MAX_COLLAPSED: usize = 64;
const DEFAULT_LIBRARY_PAGE_SIZE: i64 = 18;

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
    name = "ox-library",
    view = "oxshelf-wire::library",
    script = "src/web/wire-views/library.js",
    guard = content_guard
)]
#[derive(Default, Deserialize, Serialize)]
struct Library {
    #[url(raw, history, except = "")]
    tab: String,
    #[url(raw, history, except = "")]
    q: String,
    #[url(raw, history, except = "")]
    tag: String,
    #[url(raw, history, except = "")]
    owner: String,
    #[url(raw, history, except = "")]
    status: String,
    #[url(raw, history, except = "")]
    sort: String,
    #[url(raw, history, except = "")]
    order: String,
    #[url(raw, history, except = "")]
    view: String,
    #[url(raw, history, except = "")]
    group: String,
    #[url(raw, history, except = "")]
    page: String,
    #[locked]
    default_tab: String,
    #[locked]
    is_home: bool,
    #[locked]
    selected_books: Vec<u64>,
    #[locked]
    collapsed_shelves: Vec<u64>,
    #[locked]
    can_navigate: bool,
}

impl oxwire::Hooks for Library {
    fn updated(&mut self, path: &oxwire::Path<'_>, _: &mut Cx) -> oxwire::Result<()> {
        match path.segments() {
            ["q"] => {
                self.q = self.q.chars().take(200).collect();
                self.page.clear();
            }
            ["tag"] => {
                self.tag = self.tag.chars().take(1024).collect();
                self.page.clear();
            }
            ["owner"] => {
                self.owner = self.owner.chars().take(24).collect();
                self.page.clear();
            }
            ["status"] => {
                self.set_status(self.status.clone());
            }
            ["tab"] => {
                if !matches!(self.tab.as_str(), "books" | "shelves") || self.tab == self.default_tab {
                    self.tab.clear();
                }
                self.page.clear();
            }
            ["view"] if self.view != "grid" => self.view.clear(),
            ["group"] => {
                if self.group != "0" {
                    self.group.clear();
                }
                self.page.clear();
            }
            ["sort"] => {
                if !matches!(
                    self.sort.as_str(),
                    "" | "updated" | "updated_at" | "name" | "pages" | "created" | "created_at"
                ) {
                    self.sort.clear();
                }
                self.page.clear();
            }
            ["order"] => {
                if !matches!(self.order.as_str(), "" | "asc" | "desc") {
                    self.order.clear();
                }
                self.page.clear();
            }
            ["page"] => {
                let parsed = self.page.trim().parse::<usize>().ok().filter(|n| *n > 1);
                self.page = parsed.map(|n| n.min(1_000_000).to_string()).unwrap_or_default();
            }
            _ => {}
        }
        Ok(())
    }
}

#[oxwire::actions]
impl Library {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let _ = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if status(&self.status).is_none() {
            self.status.clear();
        }
        self.tag = self.tag.chars().take(1024).collect();
        self.can_navigate = host.app.uses_v2_shell() && host.app.scripts_filtered();
        if self.sort.is_empty()
            && let Some(pref_sort) = host.view.preferences.get("books_sort").and_then(Value::as_str)
        {
            match pref_sort {
                "name" => self.sort = "name".to_owned(),
                "created_at" | "created" => self.sort = "created".to_owned(),
                "updated_at" | "updated" => self.sort = "updated".to_owned(),
                _ => {}
            }
        }
        if self.order.is_empty()
            && let Some(pref_order) = host
                .view
                .preferences
                .get("books_sort_order")
                .and_then(Value::as_str)
            && matches!(pref_order, "asc" | "desc")
        {
            self.order = pref_order.to_owned();
        }
        if let Some(shell) = host.v2_shell.as_ref()
            && let V2Screen::Library {
                initial_tab,
                initial_view,
                is_home,
            } = &shell.screen
        {
            self.default_tab = if initial_tab == "shelves" {
                "shelves".to_owned()
            } else {
                "books".to_owned()
            };
            self.is_home = *is_home;
            if !matches!(self.tab.as_str(), "books" | "shelves") || self.tab == self.default_tab {
                self.tab.clear();
            }
            if self.view.is_empty() && initial_view == "grid" {
                self.view = "grid".to_owned();
            }
        }
        Ok(())
    }

    pub async fn switch_tab(&mut self, tab: String, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let target = if tab == "shelves" { "shelves" } else { "books" };
        let default_tab = if self.default_tab == "shelves" {
            "shelves"
        } else {
            "books"
        };
        if target == default_tab {
            self.tab.clear();
        } else {
            self.tab = target.to_owned();
        }
        self.page.clear();
        self.selected_books.clear();

        let (breadcrumb, title, new_url, new_label) = self.tab_header_meta(&host, actor, target);
        cx.dispatch("ox-library-tab").with(json!({
            "tab": target,
            "breadcrumb": breadcrumb,
            "title": title,
            "new_url": new_url,
            "new_label": new_label,
        }));
        Ok(())
    }

    pub fn set_query(&mut self, q: String) {
        self.q = q.chars().take(200).collect();
        self.page.clear();
    }

    pub fn toggle_tag(&mut self, tag: String) {
        let clean: String = tag.chars().take(1024).collect();
        if self.tag.eq_ignore_ascii_case(&clean) {
            self.tag.clear();
        } else {
            self.tag = clean;
        }
        self.page.clear();
    }

    pub fn toggle_owner(&mut self, owner: String) {
        let clean: String = owner.chars().take(24).collect();
        if self.owner == clean {
            self.owner.clear();
        } else {
            self.owner = clean;
        }
        self.page.clear();
    }

    /// Filters the catalogue by an editorial workflow status, or clears the facet.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::WorkflowStatus::Verified.as_str(), "verified");
    /// ```
    pub fn set_status(&mut self, value: String) {
        self.status = status(&value).map(|s| s.as_str().to_owned()).unwrap_or_default();
        self.page.clear();
        self.selected_books.clear();
    }

    pub fn reset_filters(&mut self) {
        self.q.clear();
        self.tag.clear();
        self.owner.clear();
        self.status.clear();
        self.page.clear();
    }

    pub fn sort_by(&mut self, field: String) {
        let normalized = match field.as_str() {
            "name" | "title" => "name",
            "pages" => "pages",
            "created" => "created",
            _ => "updated",
        };
        let current = self.effective_sort();
        if current == normalized {
            self.order = if self.effective_desc() {
                "asc".to_owned()
            } else {
                "desc".to_owned()
            };
        } else {
            self.sort = normalized.to_owned();
            self.order = if normalized == "name" {
                "asc".to_owned()
            } else {
                "desc".to_owned()
            };
        }
        self.page.clear();
    }

    pub fn set_view(&mut self, view: String) {
        self.view = if view == "grid" {
            "grid".to_owned()
        } else {
            String::new()
        };
    }

    pub fn toggle_group(&mut self) {
        self.group = if self.group == "0" {
            String::new()
        } else {
            "0".to_owned()
        };
        self.page.clear();
    }

    pub fn go_to_page(&mut self, page: u64) {
        if page <= 1 {
            self.page.clear();
        } else {
            self.page = page.min(1_000_000).to_string();
        }
    }

    pub fn toggle_shelf_group(&mut self, shelf_id: u64) {
        if let Some(pos) = self.collapsed_shelves.iter().position(|id| *id == shelf_id) {
            self.collapsed_shelves.remove(pos);
        } else if self.collapsed_shelves.len() < MAX_COLLAPSED {
            self.collapsed_shelves.push(shelf_id);
        }
    }

    pub fn toggle_select(&mut self, book_id: u64) {
        if let Some(pos) = self.selected_books.iter().position(|id| *id == book_id) {
            self.selected_books.remove(pos);
        } else if self.selected_books.len() < MAX_SELECTED {
            self.selected_books.push(book_id);
        }
    }

    pub async fn toggle_select_all(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let snapshot = self.load_snapshot(&host, actor).await?;
        let grouped = self.group != "0";
        let ordered = snapshot.ordered_filtered_books(grouped);
        let per_page = library_page_size(&host.app.repo, "lists-page-count-books").await?;
        let (_, _, page_slice) = paginate_slice(&ordered, self.current_page(), per_page);
        let visible_ids: Vec<u64> = page_slice.iter().map(|b| b.id).collect();
        let all_selected =
            !visible_ids.is_empty() && visible_ids.iter().all(|id| self.selected_books.contains(id));
        let capped_and_partially_selected = self.selected_books.len() >= MAX_SELECTED
            && visible_ids.iter().any(|id| self.selected_books.contains(id));
        if all_selected || capped_and_partially_selected {
            self.selected_books.retain(|id| !visible_ids.contains(id));
        } else {
            let mut hit_cap = false;
            for id in visible_ids {
                if self.selected_books.contains(&id) {
                    continue;
                }
                if self.selected_books.len() < MAX_SELECTED {
                    self.selected_books.push(id);
                } else {
                    hit_cap = true;
                }
            }
            if hit_cap {
                cx.dispatch("toast").with(json!({
                    "title": format!("Selection limited to {MAX_SELECTED} books"),
                    "description": "Clear existing selections on other pages to select more.",
                    "category": "warning",
                }));
            }
        }
        Ok(())
    }

    pub fn clear_selection(&mut self) {
        self.selected_books.clear();
    }

    pub async fn bulk_move_to_shelf(&mut self, shelf_id: u64, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let repo = &host.app.repo;
        let Some(shelf) = repo
            .visible_entity(actor, EntityKey::new(shelf_id, EntityType::Shelf))
            .await
            .map_err(|err| framework_error(err.into()))?
        else {
            cx.dispatch("toast").with(json!({
                "title": "Shelf not found",
                "description": "You do not have access to that shelf.",
                "category": "error",
            }));
            return Ok(());
        };
        let can_update_shelf = PermissionApplicator::new(repo, actor)
            .check_ownable_user_access(&shelf, Permission::BookshelfUpdate)
            .await
            .map_err(|err| framework_error(err.into()))?;
        if !can_update_shelf {
            cx.dispatch("toast").with(json!({
                "title": "Permission denied",
                "description": "You cannot add books to this shelf.",
                "category": "error",
            }));
            return Ok(());
        }
        let mut moved = 0usize;
        let mut skipped = 0usize;
        for &book_id in &self.selected_books {
            match repo.attach_shelf_book(actor, shelf_id, book_id).await {
                Ok(()) => moved += 1,
                Err(_) => skipped += 1,
            }
        }
        self.selected_books.clear();
        let title = if moved > 0 {
            format!(
                "Added {moved} book{} to {}",
                if moved == 1 { "" } else { "s" },
                shelf.name
            )
        } else {
            "No books moved".to_owned()
        };
        let description = if skipped > 0 {
            format!("{skipped} skipped due to permissions or missing book.")
        } else {
            String::new()
        };
        cx.dispatch("toast").with(json!({
            "title": title,
            "description": description,
            "category": if moved > 0 { "success" } else { "warning" },
        }));
        Ok(())
    }

    pub async fn bulk_delete(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let trash = TrashCan::new(&host.app.repo);
        let mut deleted = 0usize;
        let mut skipped = 0usize;
        for &book_id in &self.selected_books {
            match trash.soft_destroy_book(actor, book_id).await {
                Ok(_) => deleted += 1,
                Err(_) => skipped += 1,
            }
        }
        self.selected_books.clear();
        let title = if deleted > 0 {
            format!(
                "Moved {deleted} book{} to recycle bin",
                if deleted == 1 { "" } else { "s" }
            )
        } else {
            "No books deleted".to_owned()
        };
        let description = if skipped > 0 {
            format!("{skipped} skipped due to permissions.")
        } else {
            String::new()
        };
        cx.dispatch("toast").with(json!({
            "title": title,
            "description": description,
            "category": if deleted > 0 { "success" } else { "warning" },
        }));
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let repo = &host.app.repo;
        let perm = PermissionApplicator::new(repo, actor);
        let snapshot = self.load_snapshot(&host, actor).await?;
        let can_navigate = self.can_navigate && host.app.uses_v2_shell() && host.app.scripts_filtered();
        let grouped = self.group != "0";
        let view_mode = if self.view == "grid" { "grid" } else { "table" };
        let active_tab = match self.tab.as_str() {
            "books" => "books",
            "shelves" => "shelves",
            _ if self.default_tab == "shelves" => "shelves",
            _ => "books",
        };
        let sort_field = self.effective_sort();
        let sort_desc = self.effective_desc();

        let visible_book_ids: BTreeSet<u64> = snapshot.books.iter().map(|b| b.id).collect();
        let selected: BTreeSet<u64> = self
            .selected_books
            .iter()
            .copied()
            .filter(|id| visible_book_ids.contains(id))
            .collect();
        let collapsed: BTreeSet<u64> = self.collapsed_shelves.iter().copied().collect();

        let ordered = snapshot.ordered_filtered_books(grouped);
        let filtered_count = ordered.len();
        let books_per_page = library_page_size(repo, "lists-page-count-books").await?;
        let (book_page, book_page_count, page_books) =
            paginate_slice(&ordered, self.current_page(), books_per_page);
        let all_selected = !page_books.is_empty() && page_books.iter().all(|b| selected.contains(&b.id));

        let page_keys: Vec<EntityKey> = page_books.iter().map(|b| b.entity.key).collect();
        let covers = repo
            .entity_cover_paths(&page_keys)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let page_entities: Vec<Entity> = page_books.iter().map(|b| b.entity.clone()).collect();
        let page_perms = perm
            .check_ownable_user_access_batch(
                &page_entities,
                &[
                    Permission::BookUpdate,
                    Permission::BookDelete,
                    Permission::RestrictionsManage,
                ],
            )
            .await
            .map_err(|err| framework_error(err.into()))?;
        let can_export = actor.has(Permission::ContentExport);
        let mut page_book_meta: HashMap<u64, PageBookMeta> = HashMap::with_capacity(page_books.len());
        for b in page_books {
            let flags = page_perms.get(&b.entity.key).map(Vec::as_slice).unwrap_or(&[]);
            let can_update = flags.first().copied().unwrap_or(false);
            let can_delete = flags.get(1).copied().unwrap_or(false);
            let can_permissions = flags.get(2).copied().unwrap_or(false);
            let cover_url = covers
                .get(&b.entity.key)
                .and_then(|path| safe_image_url(&host.app, path))
                .unwrap_or_default();
            page_book_meta.insert(
                b.id,
                PageBookMeta {
                    cover_url,
                    can_update,
                    can_delete,
                    can_permissions,
                    can_export,
                },
            );
        }

        let mut shelf_filtered_totals: HashMap<u64, (usize, usize)> = HashMap::new();
        for b in &ordered {
            shelf_filtered_totals
                .entry(b.shelf_id)
                .and_modify(|(bc, pc)| {
                    *bc += 1;
                    *pc += b.page_count;
                })
                .or_insert((1, b.page_count));
        }

        let groups = build_groups(
            &snapshot.shelves,
            page_books,
            &shelf_filtered_totals,
            &page_book_meta,
            grouped,
            &selected,
            &collapsed,
        );

        let shelves_per_page = library_page_size(repo, "lists-page-count-shelves").await?;
        let (shelf_page, shelf_page_count, page_shelves) =
            paginate_slice(&snapshot.shelves, self.current_page(), shelves_per_page);
        let shelf_rows: Vec<Value> = page_shelves
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "name": s.name,
                    "description": s.description,
                    "url": s.url,
                    "book_count": s.book_count,
                    "page_count": s.page_count,
                    "owner_name": s.owner_name,
                    "owner_initials": s.owner_initials,
                    "owner_hue": s.owner_hue,
                    "owner_avatar": s.owner_avatar,
                    "updated_relative": s.updated_relative,
                    "can_update": s.can_update,
                })
            })
            .collect();
        let writable_shelves: Vec<Value> = snapshot
            .shelves
            .iter()
            .filter(|s| s.can_update)
            .map(|s| json!({ "id": s.id, "name": s.name }))
            .collect();

        let has_filters = !self.q.trim().is_empty()
            || !self.tag.is_empty()
            || !self.owner.is_empty()
            || !self.status.is_empty();
        let owner_label = snapshot
            .owner_facets
            .iter()
            .find(|o| o.get("id").and_then(Value::as_str) == Some(self.owner.as_str()))
            .and_then(|o| o.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        let (shell_crumb, shell_title, shell_new_url, shell_new_label) =
            self.tab_header_meta(&host, actor, active_tab);

        let mut status_facets =
            vec![json!({"key":"","label":"Any status","selected":self.status.is_empty()})];
        status_facets.extend(status_choices().map(|value| {
            json!({
                "key":value.as_str(), "label":status_label(value), "selected":self.status == value.as_str(),
            })
        }));
        let active_tag_label = tag_display_label(&self.tag);
        let mut view = json!({
            "active_tab": active_tab,
            "q": self.q,
            "active_tag": active_tag_label,
            "active_status_label": status(&self.status).map(status_label).unwrap_or_default(),
            "status_facets": status_facets,
            "active_owner": self.owner,
            "active_owner_label": owner_label,
            "has_filters": has_filters,
            "sort": sort_field,
            "sort_dir": if sort_desc { "descending" } else { "ascending" },
            "view_mode": view_mode,
            "grouped": grouped,
            "total_books": snapshot.books.len(),
            "total_pages": snapshot.total_pages,
            "total_shelves": snapshot.shelves.len(),
            "filtered_count": filtered_count,
            "showing_books": page_books.len(),
            "book_page": book_page,
            "book_page_count": book_page_count,
            "book_has_prev": book_page > 1,
            "book_has_next": book_page < book_page_count,
            "book_prev_page": book_page.saturating_sub(1),
            "book_next_page": book_page + 1,
            "shelf_page": shelf_page,
            "shelf_page_count": shelf_page_count,
            "shelf_has_prev": shelf_page > 1,
            "shelf_has_next": shelf_page < shelf_page_count,
            "shelf_prev_page": shelf_page.saturating_sub(1),
            "shelf_next_page": shelf_page + 1,
            "selected_count": selected.len(),
            "all_selected": all_selected,
            "groups": groups,
            "shelves": shelf_rows,
            "writable_shelves": writable_shelves,
            "tag_facets": snapshot.tag_facets,
            "owner_facets": snapshot.owner_facets,
            "can_navigate": can_navigate,
            "can_create_book": actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn),
            "can_create_shelf": actor.has(Permission::BookshelfCreateAll) || actor.has(Permission::BookshelfCreateOwn),
            "create_book_url": host.app.location("/create-book"),
            "create_shelf_url": host.app.location("/create-shelf"),
        });
        if let Some(map) = view.as_object_mut() {
            map.insert("shell_crumb".to_owned(), json!(shell_crumb));
            map.insert("shell_title".to_owned(), json!(shell_title));
            map.insert("shell_new_url".to_owned(), json!(shell_new_url));
            map.insert("shell_new_label".to_owned(), json!(shell_new_label));
        }
        Ok(view)
    }

    fn tab_header_meta(
        &self,
        host: &WireHost,
        actor: &oxshelf_core::auth::UserContext,
        active_tab: &str,
    ) -> (&'static str, String, String, &'static str) {
        let is_shelves = active_tab == "shelves";
        let can_create = if is_shelves {
            actor.has(Permission::BookshelfCreateAll) || actor.has(Permission::BookshelfCreateOwn)
        } else {
            actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn)
        };
        let (new_url, new_label) = if can_create {
            if is_shelves {
                (host.app.location("/create-shelf"), "New shelf")
            } else {
                (host.app.location("/create-book"), "New book")
            }
        } else {
            (String::new(), "")
        };
        let app_name = host
            .view
            .settings
            .get("app-name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("OxShelf");
        let breadcrumb = if is_shelves { "Shelves" } else { "Books" };
        let title = if self.is_home {
            app_name.to_owned()
        } else {
            format!("{breadcrumb} | {app_name}")
        };
        (breadcrumb, title, new_url, new_label)
    }

    fn current_page(&self) -> usize {
        self.page
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n >= 1)
            .unwrap_or(1)
            .min(1_000_000)
    }

    fn effective_sort(&self) -> &'static str {
        match self.sort.as_str() {
            "updated" | "updated_at" => "updated",
            "pages" => "pages",
            "created" | "created_at" => "created",
            _ => "name",
        }
    }

    fn effective_desc(&self) -> bool {
        match self.order.as_str() {
            "asc" => false,
            "desc" => true,
            _ => self.effective_sort() != "name",
        }
    }

    async fn load_snapshot(
        &self,
        host: &WireHost,
        actor: &oxshelf_core::auth::UserContext,
    ) -> oxwire::Result<LibrarySnapshot> {
        let repo = &host.app.repo;
        let now = jiff::ZonedDateTime::now();
        let locale = if host.view.locale.is_empty() {
            "en"
        } else {
            host.view.locale.as_str()
        };
        let perm = PermissionApplicator::new(repo, actor);

        let shelf_rows =
            all_visible_entities(repo, actor, EntityType::Shelf, (ListingSort::Name, false)).await?;
        let book_rows =
            all_visible_entities(repo, actor, EntityType::Book, (ListingSort::Updated, true)).await?;

        let mut owner_ids: BTreeSet<u32> = BTreeSet::new();
        for b in &book_rows {
            if let Some(id) = b.entity.owned_by.or(b.entity.created_by) {
                owner_ids.insert(id);
            }
        }
        for s in &shelf_rows {
            if let Some(id) = s.entity.owned_by.or(s.entity.created_by) {
                owner_ids.insert(id);
            }
        }
        let owner_id_vec: Vec<u32> = owner_ids.into_iter().collect();
        let profiles = repo
            .user_profiles_by_ids(&owner_id_vec)
            .await
            .map_err(|err| framework_error(err.into()))?;

        let shelf_ids: Vec<u64> = shelf_rows.iter().map(|s| s.entity.key.id).collect();
        let shelf_members = repo
            .visible_shelf_book_links(actor, &shelf_ids)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let mut book_primary_shelf: HashMap<u64, (u64, String)> = HashMap::new();
        for s in &shelf_rows {
            let sid = s.entity.key.id;
            if let Some(ids) = shelf_members.get(&sid) {
                for &bid in ids {
                    book_primary_shelf
                        .entry(bid)
                        .or_insert_with(|| (sid, s.entity.name.clone()));
                }
            }
        }

        let book_ids: Vec<u64> = book_rows.iter().map(|b| b.entity.key.id).collect();
        let book_page_counts = repo
            .visible_book_published_page_counts(actor, &book_ids)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let mut workflow_counts = repo
            .book_workflow_counts(actor)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let mut tags_by_book = TagRepo::new(repo)
            .for_entities(actor, EntityType::Book, &book_ids)
            .await
            .map_err(|err| framework_error(err.into()))?;

        let mut books = Vec::with_capacity(book_rows.len());
        let mut tag_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut owner_map: BTreeMap<u32, (String, usize)> = BTreeMap::new();
        let mut total_pages = 0usize;

        for b in &book_rows {
            let bid = b.entity.key.id;
            let page_count = book_page_counts.get(&bid).copied().unwrap_or(0);
            total_pages += page_count;

            let entity_tags = tags_by_book.remove(&bid).unwrap_or_default();
            let mut tag_labels = Vec::new();
            let mut tag_pairs = Vec::new();
            for t in entity_tags {
                let label = format_tag_label(&t.name, &t.value);
                *tag_counts
                    .entry((t.name.clone(), t.value.clone()))
                    .or_insert(0) += 1;
                tag_pairs.push((t.name, t.value));
                tag_labels.push(label);
            }

            let owner_id = b.entity.owned_by.or(b.entity.created_by).unwrap_or(0);
            let (owner_name, owner_avatar) = profiles.get(&owner_id).map_or_else(
                || ("Unknown".to_owned(), String::new()),
                |info| {
                    let avatar = info
                        .avatar_path
                        .as_deref()
                        .filter(|p| p.trim() != "/user_avatar.png")
                        .and_then(|p| safe_image_url(&host.app, p))
                        .unwrap_or_default();
                    (info.name.clone(), avatar)
                },
            );
            if owner_id != 0 {
                owner_map
                    .entry(owner_id)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (owner_name.clone(), 1));
            }

            let (shelf_id, shelf_name) = book_primary_shelf
                .get(&bid)
                .cloned()
                .unwrap_or((0, "Unshelved".to_owned()));
            let updated_ts = b
                .entity
                .updated_at
                .or(b.entity.created_at)
                .map_or(0, |t| t.unix_timestamp());
            let created_ts = b.entity.created_at.map_or(0, |t| t.unix_timestamp());
            let updated_relative = b
                .entity
                .updated_at
                .or(b.entity.created_at)
                .and_then(|t| relative_activity_time(t, &now, locale))
                .unwrap_or_else(|| "recently".to_owned());
            let base = host.app.location(&format!("/books/{}", b.entity.slug));

            books.push(BookRow {
                id: bid,
                workflow: workflow_counts.remove(&bid).unwrap_or_default(),
                entity: b.entity.clone(),
                name: b.entity.name.clone(),
                monogram: initials(&b.entity.name),
                description: b.excerpt.clone(),
                url: base.clone(),
                edit_url: format!("{base}/edit"),
                permissions_url: format!("{base}/permissions"),
                export_pdf_url: format!("{base}/export/pdf"),
                delete_url: format!("{base}/delete"),
                shelf_id,
                shelf_name,
                hue: hue_class(if shelf_id != 0 { shelf_id } else { bid }),
                tags: tag_labels,
                tag_pairs,
                page_count,
                owner_id,
                owner_name: owner_name.clone(),
                owner_initials: initials(&owner_name),
                owner_hue: hue_class(u64::from(owner_id)),
                owner_avatar,
                updated_ts,
                created_ts,
                updated_relative,
            });
        }

        let shelf_entities: Vec<Entity> = shelf_rows.iter().map(|s| s.entity.clone()).collect();
        let shelf_perms = perm
            .check_ownable_user_access_batch(&shelf_entities, &[Permission::BookshelfUpdate])
            .await
            .map_err(|err| framework_error(err.into()))?;
        let mut shelves = Vec::with_capacity(shelf_rows.len());
        for s in &shelf_rows {
            let sid = s.entity.key.id;
            let member_ids = shelf_members.get(&sid).map(Vec::as_slice).unwrap_or(&[]);
            let page_count: usize = member_ids
                .iter()
                .map(|bid| book_page_counts.get(bid).copied().unwrap_or(0))
                .sum();
            let owner_id = s.entity.owned_by.or(s.entity.created_by).unwrap_or(0);
            let (owner_name, owner_avatar) = profiles.get(&owner_id).map_or_else(
                || ("Unknown".to_owned(), String::new()),
                |info| {
                    let avatar = info
                        .avatar_path
                        .as_deref()
                        .filter(|p| p.trim() != "/user_avatar.png")
                        .and_then(|p| safe_image_url(&host.app, p))
                        .unwrap_or_default();
                    (info.name.clone(), avatar)
                },
            );
            let updated_relative = s
                .entity
                .updated_at
                .or(s.entity.created_at)
                .and_then(|t| relative_activity_time(t, &now, locale))
                .unwrap_or_else(|| "recently".to_owned());
            let can_update = shelf_perms
                .get(&s.entity.key)
                .and_then(|flags| flags.first().copied())
                .unwrap_or(false);
            shelves.push(ShelfRow {
                id: sid,
                name: s.entity.name.clone(),
                description: s.excerpt.clone(),
                url: host.app.location(&format!("/shelves/{}", s.entity.slug)),
                book_count: member_ids.len(),
                page_count,
                owner_name: owner_name.clone(),
                owner_initials: initials(&owner_name),
                owner_hue: hue_class(u64::from(owner_id)),
                owner_avatar,
                updated_relative,
                can_update,
            });
        }

        let active_tag_filter = parse_tag_filter(&self.tag);
        let tag_facets: Vec<Value> = tag_counts
            .into_iter()
            .take(24)
            .map(|((name, value), count)| {
                let label = format_tag_label(&name, &value);
                let key = encode_tag_key(&name, &value);
                let checked = active_tag_filter
                    .as_ref()
                    .is_some_and(|filter| filter.matches(&name, &value));
                json!({
                    "key": key,
                    "label": label,
                    "count": count,
                    "checked": checked,
                })
            })
            .collect();
        let owner_facets: Vec<Value> = owner_map
            .into_iter()
            .take(24)
            .map(|(id, (name, count))| {
                let id_str = id.to_string();
                json!({
                    "id": id_str,
                    "name": name,
                    "count": count,
                    "checked": self.owner == id_str,
                })
            })
            .collect();

        Ok(LibrarySnapshot {
            books,
            shelves,
            total_pages,
            tag_facets,
            owner_facets,
            query: self.q.trim().to_lowercase(),
            active_tag: active_tag_filter,
            active_owner: self.owner.parse::<u32>().ok(),
            active_status: status(&self.status),
            sort: self.effective_sort(),
            desc: self.effective_desc(),
        })
    }
}

async fn library_page_size(repo: &oxshelf_core::repository::Repository, key: &str) -> oxwire::Result<usize> {
    let count = SettingsRepo::new(repo)
        .get_integer(key, DEFAULT_LIBRARY_PAGE_SIZE, 1, 1000)
        .await
        .map_err(|err| framework_error(err.into()))?;
    Ok(usize::try_from(count).unwrap_or(DEFAULT_LIBRARY_PAGE_SIZE as usize))
}

fn paginate_slice<T>(items: &[T], requested_page: usize, per_page: usize) -> (usize, usize, &[T]) {
    let per_page = per_page.max(1);
    let page_count = items.len().div_ceil(per_page).max(1);
    let page = requested_page.clamp(1, page_count);
    let start = (page - 1).saturating_mul(per_page).min(items.len());
    let end = start.saturating_add(per_page).min(items.len());
    (page, page_count, &items[start..end])
}

struct PageBookMeta {
    cover_url: String,
    can_update: bool,
    can_delete: bool,
    can_permissions: bool,
    can_export: bool,
}

struct BookRow {
    id: u64,
    workflow: Vec<(WorkflowStatus, i64)>,
    entity: Entity,
    name: String,
    monogram: String,
    description: String,
    url: String,
    edit_url: String,
    permissions_url: String,
    export_pdf_url: String,
    delete_url: String,
    shelf_id: u64,
    shelf_name: String,
    hue: &'static str,
    tags: Vec<String>,
    tag_pairs: Vec<(String, String)>,
    page_count: usize,
    owner_id: u32,
    owner_name: String,
    owner_initials: String,
    owner_hue: &'static str,
    owner_avatar: String,
    updated_ts: i64,
    created_ts: i64,
    updated_relative: String,
}

struct ShelfRow {
    id: u64,
    name: String,
    description: String,
    url: String,
    book_count: usize,
    page_count: usize,
    owner_name: String,
    owner_initials: String,
    owner_hue: &'static str,
    owner_avatar: String,
    updated_relative: String,
    can_update: bool,
}

struct LibrarySnapshot {
    books: Vec<BookRow>,
    shelves: Vec<ShelfRow>,
    total_pages: usize,
    tag_facets: Vec<Value>,
    owner_facets: Vec<Value>,
    query: String,
    active_tag: Option<TagFilter>,
    active_owner: Option<u32>,
    active_status: Option<WorkflowStatus>,
    sort: &'static str,
    desc: bool,
}

impl LibrarySnapshot {
    fn filtered_books(&self) -> Vec<&BookRow> {
        let mut items: Vec<&BookRow> = self
            .books
            .iter()
            .filter(|b| {
                if self
                    .active_status
                    .is_some_and(|status| !b.workflow.iter().any(|(value, _)| *value == status))
                {
                    return false;
                }
                if !self.query.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        b.name,
                        b.description,
                        b.shelf_name,
                        b.tags.join(" ")
                    )
                    .to_lowercase();
                    if !hay.contains(&self.query) {
                        return false;
                    }
                }
                if let Some(filter) = &self.active_tag
                    && !b
                        .tag_pairs
                        .iter()
                        .any(|(name, value)| filter.matches(name, value))
                {
                    return false;
                }
                if let Some(owner) = self.active_owner
                    && b.owner_id != owner
                {
                    return false;
                }
                true
            })
            .collect();
        items.sort_by(|a, b| {
            let cmp = match self.sort {
                "name" => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                "pages" => a.page_count.cmp(&b.page_count),
                "created" => a.created_ts.cmp(&b.created_ts),
                _ => a.updated_ts.cmp(&b.updated_ts),
            };
            let ordered = if self.desc { cmp.reverse() } else { cmp };
            ordered.then_with(|| a.id.cmp(&b.id))
        });
        items
    }

    fn ordered_filtered_books(&self, grouped: bool) -> Vec<&BookRow> {
        let filtered = self.filtered_books();
        if !grouped || self.shelves.is_empty() {
            return filtered;
        }
        let mut by_shelf: HashMap<u64, Vec<&BookRow>> = HashMap::new();
        for &b in &filtered {
            by_shelf.entry(b.shelf_id).or_default().push(b);
        }
        let mut ordered = Vec::with_capacity(filtered.len());
        for shelf in &self.shelves {
            if let Some(mut items) = by_shelf.remove(&shelf.id) {
                ordered.append(&mut items);
            }
        }
        if let Some(mut unshelved) = by_shelf.remove(&0) {
            ordered.append(&mut unshelved);
        }
        for (_, mut leftover) in by_shelf {
            ordered.append(&mut leftover);
        }
        ordered
    }
}

fn book_to_json(book: &BookRow, meta: Option<&PageBookMeta>, selected: bool) -> Value {
    let cover_url = meta.map_or("", |m| m.cover_url.as_str());
    let can_update = meta.is_some_and(|m| m.can_update);
    let can_delete = meta.is_some_and(|m| m.can_delete);
    let can_permissions = meta.is_some_and(|m| m.can_permissions);
    let can_export = meta.is_some_and(|m| m.can_export);
    json!({
        "id": book.id,
        "name": book.name,
        "monogram": book.monogram,
        "description": book.description,
        "url": book.url,
        "edit_url": book.edit_url,
        "permissions_url": book.permissions_url,
        "export_pdf_url": book.export_pdf_url,
        "delete_url": book.delete_url,
        "cover_url": cover_url,
        "hue": book.hue,
        "tags": book.tags,
        "page_count": book.page_count,
        "workflow": book.workflow.iter().map(|&(s, count)| json!({"key":s.as_str(),"label":status_label(s),"count":count})).collect::<Vec<_>>(),
        "owner_name": book.owner_name,
        "owner_initials": book.owner_initials,
        "owner_hue": book.owner_hue,
        "owner_avatar": book.owner_avatar,
        "updated_relative": book.updated_relative,
        "selected": selected,
        "can_update": can_update,
        "can_delete": can_delete,
        "can_permissions": can_permissions,
        "can_export": can_export,
    })
}

fn build_groups(
    shelves: &[ShelfRow],
    page_books: &[&BookRow],
    shelf_totals: &HashMap<u64, (usize, usize)>,
    meta: &HashMap<u64, PageBookMeta>,
    grouped: bool,
    selected: &BTreeSet<u64>,
    collapsed: &BTreeSet<u64>,
) -> Vec<Value> {
    if !grouped || shelves.is_empty() {
        let items: Vec<Value> = page_books
            .iter()
            .map(|b| book_to_json(b, meta.get(&b.id), selected.contains(&b.id)))
            .collect();
        if items.is_empty() {
            return Vec::new();
        }
        return vec![json!({
            "has_header": false,
            "shelf_id": 0,
            "shelf_name": "",
            "book_count": items.len(),
            "page_count": page_books.iter().map(|b| b.page_count).sum::<usize>(),
            "closed": false,
            "books": items,
        })];
    }

    let mut by_shelf: HashMap<u64, Vec<&BookRow>> = HashMap::new();
    for &b in page_books {
        by_shelf.entry(b.shelf_id).or_default().push(b);
    }

    let mut groups = Vec::new();
    for shelf in shelves {
        let Some(items) = by_shelf.remove(&shelf.id) else {
            continue;
        };
        if items.is_empty() {
            continue;
        }
        let (book_count, pages) = shelf_totals
            .get(&shelf.id)
            .copied()
            .unwrap_or_else(|| (items.len(), items.iter().map(|b| b.page_count).sum()));
        let closed = collapsed.contains(&shelf.id);
        let books_json: Vec<Value> = items
            .iter()
            .map(|b| book_to_json(b, meta.get(&b.id), selected.contains(&b.id)))
            .collect();
        groups.push(json!({
            "has_header": true,
            "shelf_id": shelf.id,
            "shelf_name": shelf.name,
            "book_count": book_count,
            "page_count": pages,
            "closed": closed,
            "books": books_json,
        }));
    }

    if let Some(unshelved) = by_shelf.remove(&0)
        && !unshelved.is_empty()
    {
        let (book_count, pages) = shelf_totals
            .get(&0)
            .copied()
            .unwrap_or_else(|| (unshelved.len(), unshelved.iter().map(|b| b.page_count).sum()));
        let closed = collapsed.contains(&0);
        let books_json: Vec<Value> = unshelved
            .iter()
            .map(|b| book_to_json(b, meta.get(&b.id), selected.contains(&b.id)))
            .collect();
        groups.push(json!({
            "has_header": true,
            "shelf_id": 0,
            "shelf_name": "Unshelved",
            "book_count": book_count,
            "page_count": pages,
            "closed": closed,
            "books": books_json,
        }));
    }
    groups
}

enum TagFilter {
    Structured(String, String),
    Label(String),
}

impl TagFilter {
    fn matches(&self, name: &str, value: &str) -> bool {
        match self {
            Self::Structured(target_name, target_value) => {
                name.to_lowercase() == *target_name && value.to_lowercase() == *target_value
            }
            Self::Label(target) => format_tag_label(name, value).to_lowercase() == *target,
        }
    }
}

fn format_tag_label(name: &str, value: &str) -> String {
    if value.is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {value}")
    }
}

fn encode_tag_key(name: &str, value: &str) -> String {
    if !name.contains(": ") && !name.starts_with('[') {
        format_tag_label(name, value)
    } else {
        serde_json::to_string(&[name, value]).unwrap_or_else(|_| format_tag_label(name, value))
    }
}

fn parse_tag_filter(raw: &str) -> Option<TagFilter> {
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('[')
        && let Ok([name, value]) = serde_json::from_str::<[String; 2]>(raw)
    {
        return Some(TagFilter::Structured(
            name.to_lowercase(),
            value.to_lowercase(),
        ));
    }
    if let Some((name, value)) = raw.split_once(": ") {
        return Some(TagFilter::Structured(
            name.to_lowercase(),
            value.to_lowercase(),
        ));
    }
    Some(TagFilter::Label(raw.to_lowercase()))
}

fn tag_display_label(raw: &str) -> String {
    if raw.starts_with('[')
        && let Ok([name, value]) = serde_json::from_str::<[String; 2]>(raw)
    {
        return format_tag_label(&name, &value);
    }
    raw.to_owned()
}
