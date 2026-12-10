//! Permission-checked global command palette search component (`ox-cmd-palette`).

use super::{WireHost, framework_error};
use oxshelf_core::{
    models::EntityType,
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
    pub fn set_query(&mut self, query: String) {
        self.query = query.chars().take(200).collect();
    }

    pub fn clear(&mut self) {
        self.query.clear();
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let term = self.query.trim();
        let mut results = Vec::new();
        if !term.is_empty() {
            let options = SearchOptions::parse(term, !actor.is_guest());
            let page = SearchRunner::new(&host.app.repo, actor)
                .run(&options, SearchScope::All, 1, 12)
                .await
                .map_err(|err| framework_error(err.into()))?;
            for item in page.results {
                let url = match item.entity.key.kind {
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
                results.push(json!({
                    "id": item.entity.key.id,
                    "kind": item.entity.key.kind.as_str(),
                    "name": item.entity.name,
                    "subtitle": item.book_name.or(item.book_slug).unwrap_or_default(),
                    "url": url,
                }));
            }
        }
        Ok(json!({
            "query": self.query,
            "results": results,
            "results_count": results.len(),
        }))
    }
}
