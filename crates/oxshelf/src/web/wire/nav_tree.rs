//! Permission-checked lazy navigation tree component (`ox-nav-tree`).

use super::{WireHost, framework_error};
use oxshelf_core::{
    entities::{EntityMeta, ListingSort},
    models::EntityType,
};
use oxwire::{Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_EXPANDED: usize = 64;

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
    name = "ox-nav-tree",
    view = "oxshelf-wire::nav-tree",
    script = "src/web/wire-views/nav-tree.js",
    guard = content_guard
)]
#[derive(Default, Deserialize, Serialize)]
struct NavTree {
    #[locked]
    expanded_shelves: Vec<u64>,
    #[locked]
    expanded_books: Vec<u64>,
    #[locked]
    expanded_chapters: Vec<u64>,
    #[locked]
    expanded_pages: Vec<u64>,
    #[locked]
    active_shelf_id: u64,
    #[locked]
    active_book_id: u64,
    #[locked]
    active_chapter_id: u64,
    #[locked]
    active_page_id: u64,
    #[locked]
    can_navigate: bool,
}

#[oxwire::actions]
impl NavTree {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if let Some(shell) = host.v2_shell.as_ref() {
            self.can_navigate = host.app.uses_v2_shell() && host.app.scripts_filtered();
            if let Some(shelf_id) = shell.active_shelf_id {
                self.active_shelf_id = shelf_id;
                push_unique(&mut self.expanded_shelves, shelf_id);
            }
            if let Some(book_id) = shell.active_book_id {
                self.active_book_id = book_id;
                push_unique(&mut self.expanded_books, book_id);
            }
            if let Some(chapter_id) = shell.active_chapter_id {
                self.active_chapter_id = chapter_id;
                push_unique(&mut self.expanded_chapters, chapter_id);
            }
            if let Some(page_id) = shell.active_page_id {
                self.active_page_id = page_id;
                if let Some(parents) = host
                    .app
                    .repo
                    .page_ancestors(actor, page_id)
                    .await
                    .map_err(|err| framework_error(err.into()))?
                {
                    for parent in parents {
                        push_unique(&mut self.expanded_pages, parent.key.id);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn refresh_page(&mut self) {}

    pub fn toggle_shelf(&mut self, shelf_id: u64) {
        toggle_id(&mut self.expanded_shelves, shelf_id);
    }

    pub fn toggle_book(&mut self, book_id: u64) {
        toggle_id(&mut self.expanded_books, book_id);
    }

    pub fn toggle_chapter(&mut self, chapter_id: u64) {
        toggle_id(&mut self.expanded_chapters, chapter_id);
    }

    /// Expands or collapses a visible page with sub-pages.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::MAX_SUBPAGE_DEPTH, 16);
    /// ```
    pub async fn toggle_page(&mut self, page_id: u64, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let children = host
            .app
            .repo
            .sub_pages(actor, page_id, false)
            .await
            .map_err(|err| framework_error(err.into()))?;
        if children.is_some_and(|rows| !rows.is_empty()) {
            toggle_id(&mut self.expanded_pages, page_id);
        }
        Ok(())
    }

    async fn with(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let repo = &host.app.repo;
        let mut candidate_pages = self.expanded_pages.clone();
        if self.active_page_id != 0 {
            candidate_pages.push(self.active_page_id);
        }
        let visible = repo
            .visible_graph_page_ids(actor, &candidate_pages)
            .await
            .map_err(|err| framework_error(err.into()))?;
        self.expanded_pages.retain(|id| visible.contains(id));
        if !visible.contains(&self.active_page_id) {
            self.active_page_id = 0;
        }

        let open_shelves: BTreeSet<u64> = self.expanded_shelves.iter().copied().collect();
        let open_books: BTreeSet<u64> = self.expanded_books.iter().copied().collect();
        let open_chapters: BTreeSet<u64> = self.expanded_chapters.iter().copied().collect();

        let visible_shelves =
            super::v2::all_visible_entities(repo, actor, EntityType::Shelf, (ListingSort::Name, false))
                .await?;
        let visible_books =
            super::v2::all_visible_entities(repo, actor, EntityType::Book, (ListingSort::Name, false))
                .await?;

        let shelf_ids: Vec<u64> = visible_shelves.iter().map(|s| s.entity.key.id).collect();
        let mut shelved_book_ids = repo
            .visible_shelved_book_ids(actor, &shelf_ids)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let mut shelves = Vec::with_capacity(visible_shelves.len());
        for shelf in visible_shelves {
            let shelf_id = shelf.entity.key.id;
            let expanded = open_shelves.contains(&shelf_id);
            let mut books = Vec::new();
            if expanded {
                let shelf_books = repo
                    .shelf_books_meta(actor, shelf_id)
                    .await
                    .map_err(|err| framework_error(err.into()))?;
                for book in shelf_books {
                    shelved_book_ids.insert(book.entity.key.id);
                    books
                        .push(book_node(&host, repo, actor, &book, &open_books, &open_chapters, self).await?);
                }
            }
            shelves.push(json!({
                "id": shelf_id,
                "name": shelf.entity.name,
                "slug": shelf.entity.slug,
                "url": host.app.location(&format!("/shelves/{}", shelf.entity.slug)),
                "expanded": expanded,
                "active": self.active_shelf_id == shelf_id && self.active_book_id == 0,
                "books": books,
            }));
        }

        let mut loose_books = Vec::new();
        for book in visible_books {
            if shelved_book_ids.contains(&book.entity.key.id) {
                continue;
            }
            loose_books.push(book_node(&host, repo, actor, &book, &open_books, &open_chapters, self).await?);
        }

        let can_navigate = self.can_navigate && host.app.uses_v2_shell() && host.app.scripts_filtered();
        Ok(json!({
            "shelves": shelves,
            "loose_books": loose_books,
            "can_navigate": can_navigate,
        }))
    }
}

fn push_unique(list: &mut Vec<u64>, id: u64) {
    if id != 0 && !list.contains(&id) && list.len() < MAX_EXPANDED {
        list.push(id);
    }
}

fn toggle_id(list: &mut Vec<u64>, id: u64) {
    if let Some(pos) = list.iter().position(|entry| *entry == id) {
        list.remove(pos);
    } else if list.len() < MAX_EXPANDED {
        list.push(id);
    }
}

async fn book_node(
    host: &WireHost,
    repo: &oxshelf_core::repository::Repository,
    actor: &oxshelf_core::auth::UserContext,
    book: &EntityMeta,
    open_books: &BTreeSet<u64>,
    open_chapters: &BTreeSet<u64>,
    state: &NavTree,
) -> oxwire::Result<Value> {
    let book_id = book.entity.key.id;
    let expanded = open_books.contains(&book_id);
    let mut children = Vec::new();
    if expanded {
        let nodes = repo
            .visible_book_tree_meta(actor, book_id)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let page_ids: Vec<_> = nodes
            .iter()
            .filter(|n| n.entity.key.kind == EntityType::Page)
            .map(|n| n.entity.key.id)
            .collect();
        let extensions = repo
            .page_extensions_batch(&page_ids)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let visible_chapter_ids: BTreeSet<_> = nodes
            .iter()
            .filter(|n| n.entity.key.kind == EntityType::Chapter)
            .map(|n| n.entity.key.id)
            .collect();
        let mut sub_pages: BTreeMap<u64, Vec<&EntityMeta>> = BTreeMap::new();
        let mut chapter_pages: BTreeMap<u64, Vec<&EntityMeta>> = BTreeMap::new();
        for node in &nodes {
            if node.entity.key.kind != EntityType::Page {
                continue;
            }
            if let Some(parent) = extensions.get(&node.entity.key.id).and_then(|e| e.parent_page_id) {
                sub_pages.entry(parent).or_default().push(node);
            } else if let Some(id) = node
                .entity
                .chapter_id
                .filter(|id| visible_chapter_ids.contains(id))
            {
                chapter_pages.entry(id).or_default().push(node);
            }
        }
        let pages = PageNodes {
            host,
            book,
            state,
            children: &sub_pages,
        };
        for node in &nodes {
            match node.entity.key.kind {
                EntityType::Chapter => {
                    let chapter_id = node.entity.key.id;
                    let chapter_open = open_chapters.contains(&chapter_id);
                    let mut rows = Vec::new();
                    if chapter_open {
                        for node in chapter_pages.remove(&chapter_id).unwrap_or_default() {
                            rows.push(pages.node(node, 0));
                        }
                    }
                    children.push(json!({
                        "id": chapter_id,
                        "kind": "chapter",
                        "name": node.entity.name,
                        "url": host.app.location(&format!(
                            "/books/{}/chapter/{}",
                            book.entity.slug, node.entity.slug
                        )),
                        "draft": false,
                        "navigable": true,
                        "expanded": chapter_open,
                        "active": state.active_chapter_id == chapter_id && state.active_page_id == 0,
                        "pages": rows,
                    }));
                }
                EntityType::Page => {
                    let under_chapter = node
                        .entity
                        .chapter_id
                        .is_some_and(|id| visible_chapter_ids.contains(&id));
                    let under_page = extensions
                        .get(&node.entity.key.id)
                        .is_some_and(|e| e.parent_page_id.is_some());
                    if !under_chapter && !under_page {
                        children.push(pages.node(node, 0));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(json!({
        "id": book_id,
        "name": book.entity.name,
        "slug": book.entity.slug,
        "url": host.app.location(&format!("/books/{}", book.entity.slug)),
        "expanded": expanded,
        "active": state.active_book_id == book_id && state.active_chapter_id == 0 && state.active_page_id == 0,
        "children": children,
    }))
}

struct PageNodes<'a> {
    host: &'a WireHost,
    book: &'a EntityMeta,
    state: &'a NavTree,
    children: &'a BTreeMap<u64, Vec<&'a EntityMeta>>,
}

impl PageNodes<'_> {
    fn node(&self, node: &EntityMeta, depth: u16) -> Value {
        let id = node.entity.key.id;
        let children = self
            .children
            .get(&id)
            .filter(|_| depth < oxshelf_core::knowledge_graph::MAX_SUBPAGE_DEPTH);
        let expanded = children.is_some() && self.state.expanded_pages.contains(&id);
        let url = super::super::wiki::url(&node.entity, &self.book.entity.slug, node.draft);
        let nested = if expanded {
            children
                .into_iter()
                .flatten()
                .map(|child| self.node(child, depth + 1))
                .collect()
        } else {
            Vec::new()
        };
        json!({
            "id": id, "kind": "page", "name": node.entity.name,
            "url": self.host.app.location(&url), "draft": node.draft, "navigable": !node.draft,
            "active": self.state.active_page_id == id,
            "has_children": children.is_some(), "expanded": expanded, "children": nested,
        })
    }
}
