//! Reactive dense Library view (`ox-library`) for `/books` and `/shelves`.

use super::{
    WireHost, framework_error,
    v2::{V2Screen, hue_class, initials},
};
use crate::web::wiki::relative_activity_time;
use oxshelf_core::{
    collaboration::TagRepo,
    entities::ListingSort,
    models::{EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    trash::TrashCan,
};
use oxwire::{Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_SELECTED: usize = 200;
const MAX_COLLAPSED: usize = 64;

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
    sort: String,
    #[url(raw, history, except = "")]
    order: String,
    #[url(raw, history, except = "")]
    view: String,
    #[url(raw, history, except = "")]
    group: String,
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
            ["q"] => self.q = self.q.chars().take(200).collect(),
            ["tag"] => self.tag = self.tag.chars().take(120).collect(),
            ["owner"] => self.owner = self.owner.chars().take(24).collect(),
            ["tab"] if self.tab != "shelves" => self.tab.clear(),
            ["view"] if self.view != "grid" => self.view.clear(),
            ["group"] if self.group != "0" => self.group.clear(),
            ["sort"]
                if !matches!(
                    self.sort.as_str(),
                    "" | "updated" | "updated_at" | "name" | "pages" | "created" | "created_at"
                ) =>
            {
                self.sort.clear();
            }
            ["order"] if !matches!(self.order.as_str(), "" | "asc" | "desc") => {
                self.order.clear();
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
            } = &shell.screen
        {
            if self.tab.is_empty() && initial_tab == "shelves" {
                self.tab = "shelves".to_owned();
            }
            if self.view.is_empty() && initial_view == "grid" {
                self.view = "grid".to_owned();
            }
        }
        Ok(())
    }

    pub fn switch_tab(&mut self, tab: String) {
        self.tab = if tab == "shelves" {
            "shelves".to_owned()
        } else {
            String::new()
        };
        self.selected_books.clear();
    }

    pub fn set_query(&mut self, q: String) {
        self.q = q.chars().take(200).collect();
    }

    pub fn toggle_tag(&mut self, tag: String) {
        let clean: String = tag.chars().take(120).collect();
        if self.tag.eq_ignore_ascii_case(&clean) {
            self.tag.clear();
        } else {
            self.tag = clean;
        }
    }

    pub fn toggle_owner(&mut self, owner: String) {
        let clean: String = owner.chars().take(24).collect();
        if self.owner == clean {
            self.owner.clear();
        } else {
            self.owner = clean;
        }
    }

    pub fn reset_filters(&mut self) {
        self.q.clear();
        self.tag.clear();
        self.owner.clear();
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
        let visible_ids: Vec<u64> = snapshot.filtered_book_ids();
        let all_selected =
            !visible_ids.is_empty() && visible_ids.iter().all(|id| self.selected_books.contains(id));
        if all_selected {
            self.selected_books.retain(|id| !visible_ids.contains(id));
        } else {
            for id in visible_ids {
                if !self.selected_books.contains(&id) && self.selected_books.len() < MAX_SELECTED {
                    self.selected_books.push(id);
                }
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
        let snapshot = self.load_snapshot(&host, actor).await?;
        let can_navigate = self.can_navigate && host.app.uses_v2_shell() && host.app.scripts_filtered();
        let grouped = self.group != "0";
        let view_mode = if self.view == "grid" { "grid" } else { "table" };
        let active_tab = if self.tab == "shelves" { "shelves" } else { "books" };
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

        let filtered = snapshot.filtered_books();
        let filtered_count = filtered.len();
        let all_selected = filtered_count > 0 && filtered.iter().all(|b| selected.contains(&b.id));

        let groups = build_groups(&snapshot.shelves, &filtered, grouped, &selected, &collapsed);

        let shelf_rows: Vec<Value> = snapshot
            .shelves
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

        let has_filters = !self.q.trim().is_empty() || !self.tag.is_empty() || !self.owner.is_empty();
        let owner_label = snapshot
            .owner_facets
            .iter()
            .find(|o| o.get("id").and_then(Value::as_str) == Some(self.owner.as_str()))
            .and_then(|o| o.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        Ok(json!({
            "active_tab": active_tab,
            "q": self.q,
            "active_tag": self.tag,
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
        }))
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

        let shelf_rows = repo
            .visible_entities_page(actor, EntityType::Shelf, (ListingSort::Name, false), 100, 0)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let book_rows = repo
            .visible_entities_page(actor, EntityType::Book, (ListingSort::Updated, true), 200, 0)
            .await
            .map_err(|err| framework_error(err.into()))?;

        let book_keys: Vec<EntityKey> = book_rows.iter().map(|b| b.entity.key).collect();
        let covers = repo
            .entity_cover_paths(&book_keys)
            .await
            .map_err(|err| framework_error(err.into()))?;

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

        let mut shelf_members: HashMap<u64, Vec<u64>> = HashMap::new();
        let mut book_primary_shelf: HashMap<u64, (u64, String)> = HashMap::new();
        for s in &shelf_rows {
            let sid = s.entity.key.id;
            let books = repo
                .shelf_books_meta(actor, sid)
                .await
                .map_err(|err| framework_error(err.into()))?;
            let ids: Vec<u64> = books.iter().map(|b| b.entity.key.id).collect();
            for &bid in &ids {
                book_primary_shelf
                    .entry(bid)
                    .or_insert_with(|| (sid, s.entity.name.clone()));
            }
            shelf_members.insert(sid, ids);
        }

        let tags_store = TagRepo::new(repo);
        let mut book_page_counts: HashMap<u64, usize> = HashMap::new();
        let mut books = Vec::with_capacity(book_rows.len());
        let mut tag_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut owner_map: BTreeMap<u32, (String, usize)> = BTreeMap::new();
        let mut total_pages = 0usize;

        for b in &book_rows {
            let bid = b.entity.key.id;
            let tree = repo
                .visible_book_tree_meta(actor, bid)
                .await
                .map_err(|err| framework_error(err.into()))?;
            let page_count = tree
                .iter()
                .filter(|n| n.entity.key.kind == EntityType::Page && !n.draft)
                .count();
            total_pages += page_count;
            book_page_counts.insert(bid, page_count);

            let entity_tags = tags_store
                .for_entity(actor, b.entity.key)
                .await
                .map_err(|err| framework_error(err.into()))?;
            let mut tag_labels = Vec::new();
            for t in entity_tags {
                let label = if t.value.is_empty() {
                    t.name
                } else {
                    format!("{}: {}", t.name, t.value)
                };
                *tag_counts.entry(label.clone()).or_insert(0) += 1;
                tag_labels.push(label);
            }

            let owner_id = b.entity.owned_by.or(b.entity.created_by).unwrap_or(0);
            let (owner_name, owner_avatar) = profiles.get(&owner_id).map_or_else(
                || ("Unknown".to_owned(), String::new()),
                |info| {
                    let avatar = info
                        .avatar_path
                        .as_deref()
                        .filter(|p| !p.is_empty() && *p != "/user_avatar.png")
                        .map(|p| host.app.location(p))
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
            let cover_url = covers
                .get(&b.entity.key)
                .map(|path| host.app.location(path))
                .unwrap_or_default();
            let can_update = perm
                .check_ownable_user_access(&b.entity, Permission::BookUpdate)
                .await
                .map_err(|err| framework_error(err.into()))?;
            let can_delete = perm
                .check_ownable_user_access(&b.entity, Permission::BookDelete)
                .await
                .map_err(|err| framework_error(err.into()))?;
            let can_permissions = perm
                .check_ownable_user_access(&b.entity, Permission::RestrictionsManage)
                .await
                .map_err(|err| framework_error(err.into()))?;
            let base = host.app.location(&format!("/books/{}", b.entity.slug));

            books.push(BookRow {
                id: bid,
                name: b.entity.name.clone(),
                monogram: initials(&b.entity.name),
                description: b.excerpt.clone(),
                url: base.clone(),
                edit_url: format!("{base}/edit"),
                permissions_url: format!("{base}/permissions"),
                export_pdf_url: format!("{base}/export/pdf"),
                delete_url: format!("{base}/delete"),
                cover_url,
                shelf_id,
                shelf_name,
                hue: hue_class(if shelf_id != 0 { shelf_id } else { bid }),
                tags: tag_labels,
                page_count,
                owner_id,
                owner_name: owner_name.clone(),
                owner_initials: initials(&owner_name),
                owner_hue: hue_class(u64::from(owner_id)),
                owner_avatar,
                updated_ts,
                created_ts,
                updated_relative,
                can_update,
                can_delete,
                can_permissions,
                can_export: actor.has(Permission::ContentExport),
            });
        }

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
                        .filter(|p| !p.is_empty() && *p != "/user_avatar.png")
                        .map(|p| host.app.location(p))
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
            let can_update = perm
                .check_ownable_user_access(&s.entity, Permission::BookshelfUpdate)
                .await
                .map_err(|err| framework_error(err.into()))?;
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

        let tag_facets: Vec<Value> = tag_counts
            .into_iter()
            .take(24)
            .map(|(label, count)| {
                json!({
                    "label": label,
                    "count": count,
                    "checked": self.tag.eq_ignore_ascii_case(&label),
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
            active_tag: self.tag.to_lowercase(),
            active_owner: self.owner.parse::<u32>().ok(),
            sort: self.effective_sort(),
            desc: self.effective_desc(),
        })
    }
}

struct BookRow {
    id: u64,
    name: String,
    monogram: String,
    description: String,
    url: String,
    edit_url: String,
    permissions_url: String,
    export_pdf_url: String,
    delete_url: String,
    cover_url: String,
    shelf_id: u64,
    shelf_name: String,
    hue: &'static str,
    tags: Vec<String>,
    page_count: usize,
    owner_id: u32,
    owner_name: String,
    owner_initials: String,
    owner_hue: &'static str,
    owner_avatar: String,
    updated_ts: i64,
    created_ts: i64,
    updated_relative: String,
    can_update: bool,
    can_delete: bool,
    can_permissions: bool,
    can_export: bool,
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
    active_tag: String,
    active_owner: Option<u32>,
    sort: &'static str,
    desc: bool,
}

impl LibrarySnapshot {
    fn filtered_books(&self) -> Vec<&BookRow> {
        let mut items: Vec<&BookRow> = self
            .books
            .iter()
            .filter(|b| {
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
                if !self.active_tag.is_empty() && !b.tags.iter().any(|t| t.to_lowercase() == self.active_tag)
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

    fn filtered_book_ids(&self) -> Vec<u64> {
        self.filtered_books().into_iter().map(|b| b.id).collect()
    }
}

fn book_to_json(book: &BookRow, selected: bool) -> Value {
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
        "cover_url": book.cover_url,
        "hue": book.hue,
        "tags": book.tags,
        "page_count": book.page_count,
        "owner_name": book.owner_name,
        "owner_initials": book.owner_initials,
        "owner_hue": book.owner_hue,
        "owner_avatar": book.owner_avatar,
        "updated_relative": book.updated_relative,
        "selected": selected,
        "can_update": book.can_update,
        "can_delete": book.can_delete,
        "can_permissions": book.can_permissions,
        "can_export": book.can_export,
    })
}

fn build_groups(
    shelves: &[ShelfRow],
    filtered: &[&BookRow],
    grouped: bool,
    selected: &BTreeSet<u64>,
    collapsed: &BTreeSet<u64>,
) -> Vec<Value> {
    if !grouped || shelves.is_empty() {
        let items: Vec<Value> = filtered
            .iter()
            .map(|b| book_to_json(b, selected.contains(&b.id)))
            .collect();
        if items.is_empty() {
            return Vec::new();
        }
        return vec![json!({
            "has_header": false,
            "shelf_id": 0,
            "shelf_name": "",
            "book_count": items.len(),
            "page_count": filtered.iter().map(|b| b.page_count).sum::<usize>(),
            "closed": false,
            "books": items,
        })];
    }

    let mut groups = Vec::new();
    for shelf in shelves {
        let items: Vec<&BookRow> = filtered
            .iter()
            .copied()
            .filter(|b| b.shelf_id == shelf.id)
            .collect();
        if items.is_empty() {
            continue;
        }
        let pages: usize = items.iter().map(|b| b.page_count).sum();
        let closed = collapsed.contains(&shelf.id);
        let books_json: Vec<Value> = items
            .iter()
            .map(|b| book_to_json(b, selected.contains(&b.id)))
            .collect();
        groups.push(json!({
            "has_header": true,
            "shelf_id": shelf.id,
            "shelf_name": shelf.name,
            "book_count": items.len(),
            "page_count": pages,
            "closed": closed,
            "books": books_json,
        }));
    }

    let unshelved: Vec<&BookRow> = filtered.iter().copied().filter(|b| b.shelf_id == 0).collect();
    if !unshelved.is_empty() {
        let pages: usize = unshelved.iter().map(|b| b.page_count).sum();
        let closed = collapsed.contains(&0);
        let books_json: Vec<Value> = unshelved
            .iter()
            .map(|b| book_to_json(b, selected.contains(&b.id)))
            .collect();
        groups.push(json!({
            "has_header": true,
            "shelf_id": 0,
            "shelf_name": "Unshelved",
            "book_count": unshelved.len(),
            "page_count": pages,
            "closed": closed,
            "books": books_json,
        }));
    }
    groups
}
