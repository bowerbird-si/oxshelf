//! Permission-checked lazy navigation tree component (`ox-nav-tree`).

use super::{WireHost, framework_error};
use oxshelf_core::{
    entities::{EntityMeta, ListingSort},
    models::EntityType,
};
use oxwire::{Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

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

#[oxwire::component(name = "ox-nav-tree", view = "oxshelf-wire::nav-tree", guard = content_guard)]
#[derive(Default, Deserialize, Serialize)]
struct NavTree {
    #[locked]
    expanded_shelves: Vec<u64>,
    #[locked]
    expanded_books: Vec<u64>,
}

#[oxwire::actions]
impl NavTree {
    pub fn toggle_shelf(&mut self, shelf_id: u64) {
        if let Some(pos) = self.expanded_shelves.iter().position(|id| *id == shelf_id) {
            self.expanded_shelves.remove(pos);
        } else if self.expanded_shelves.len() < MAX_EXPANDED {
            self.expanded_shelves.push(shelf_id);
        }
    }

    pub fn toggle_book(&mut self, book_id: u64) {
        if let Some(pos) = self.expanded_books.iter().position(|id| *id == book_id) {
            self.expanded_books.remove(pos);
        } else if self.expanded_books.len() < MAX_EXPANDED {
            self.expanded_books.push(book_id);
        }
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let repo = &host.app.repo;
        let open_shelves: BTreeSet<u64> = self.expanded_shelves.iter().copied().collect();
        let open_books: BTreeSet<u64> = self.expanded_books.iter().copied().collect();

        let visible_shelves = repo
            .visible_entities_page(actor, EntityType::Shelf, (ListingSort::Name, false), 100, 0)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let visible_books = repo
            .visible_entities_page(actor, EntityType::Book, (ListingSort::Name, false), 200, 0)
            .await
            .map_err(|err| framework_error(err.into()))?;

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
                    books.push(book_node(&host, repo, actor, &book, &open_books).await?);
                }
            }
            shelves.push(json!({
                "id": shelf_id,
                "name": shelf.entity.name,
                "slug": shelf.entity.slug,
                "url": host.app.location(&format!("/shelves/{}", shelf.entity.slug)),
                "expanded": expanded,
                "books": books,
            }));
        }

        let mut loose_books = Vec::new();
        for book in visible_books {
            if shelved_book_ids.contains(&book.entity.key.id) {
                continue;
            }
            loose_books.push(book_node(&host, repo, actor, &book, &open_books).await?);
        }

        Ok(json!({
            "shelves": shelves,
            "loose_books": loose_books,
        }))
    }
}

async fn book_node(
    host: &WireHost,
    repo: &oxshelf_core::repository::Repository,
    actor: &oxshelf_core::auth::UserContext,
    book: &EntityMeta,
    open_books: &BTreeSet<u64>,
) -> oxwire::Result<Value> {
    let book_id = book.entity.key.id;
    let expanded = open_books.contains(&book_id);
    let mut children = Vec::new();
    if expanded {
        let nodes = repo
            .visible_book_tree_meta(actor, book_id)
            .await
            .map_err(|err| framework_error(err.into()))?;
        for node in nodes {
            let url = match node.entity.key.kind {
                EntityType::Chapter => host.app.location(&format!(
                    "/books/{}/chapter/{}",
                    book.entity.slug, node.entity.slug
                )),
                EntityType::Page => host
                    .app
                    .location(&format!("/books/{}/page/{}", book.entity.slug, node.entity.slug)),
                _ => continue,
            };
            children.push(json!({
                "id": node.entity.key.id,
                "kind": node.entity.key.kind.as_str(),
                "name": node.entity.name,
                "url": url,
                "draft": node.draft,
            }));
        }
    }
    Ok(json!({
        "id": book_id,
        "name": book.entity.name,
        "slug": book.entity.slug,
        "url": host.app.location(&format!("/books/{}", book.entity.slug)),
        "expanded": expanded,
        "children": children,
    }))
}
