//! Page-scoped discussion actions over the existing comment repository.

use super::{WireHost, domain_error, v2::escape_html};
use oxshelf_core::{
    auth::UserContext,
    collaboration::{Comment, CommentChange, CommentRepo, CommentTree},
    permissions::Permission,
};
use oxwire::{ComponentViewData, Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::json;

async fn guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    cx.request()
        .extension::<WireHost>()
        .and_then(|host| host.actor.as_ref())
        .map(|_| ())
        .ok_or_else(|| laravel::abort(403))
}

#[oxwire::component(name = "ox-page-comments", view = "oxshelf-wire::page-comments", guard = guard)]
#[derive(Default, Deserialize, Serialize)]
struct PageComments {
    #[locked]
    page_id: u64,
    #[locked]
    reply_to: Option<u32>,
    #[locked]
    editing: Option<u32>,
    body: String,
}

fn actor(host: &WireHost) -> oxwire::Result<&UserContext> {
    host.actor.as_ref().ok_or_else(|| laravel::abort(403))
}

fn can_edit(actor: &UserContext, row: &Comment) -> bool {
    !actor.is_guest()
        && (actor.has(Permission::CommentUpdateAll)
            || (row.author_id == Some(actor.id()) && actor.has(Permission::CommentUpdateOwn)))
}

fn can_delete(actor: &UserContext, row: &Comment) -> bool {
    !actor.is_guest()
        && (actor.has(Permission::CommentDeleteAll)
            || (row.author_id == Some(actor.id()) && actor.has(Permission::CommentDeleteOwn)))
}

impl PageComments {
    async fn rows(&self, host: &WireHost) -> oxwire::Result<Vec<Comment>> {
        CommentRepo::new(&host.app.repo)
            .list(actor(host)?, self.page_id)
            .await
            .map_err(domain_error)?
            .ok_or_else(|| laravel::abort(404))
    }

    async fn target(&self, host: &WireHost, id: u32) -> oxwire::Result<Comment> {
        self.rows(host)
            .await?
            .into_iter()
            .find(|row| row.id == id)
            .ok_or_else(|| laravel::abort(404))
    }

    fn reset(&mut self) {
        self.reply_to = None;
        self.editing = None;
        self.body.clear();
    }
}

#[oxwire::actions]
impl PageComments {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        self.page_id = host
            .v2_shell
            .as_ref()
            .and_then(|shell| shell.page_id)
            .ok_or_else(|| laravel::abort(404))?;
        Ok(())
    }

    pub async fn reply(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = actor(&host)?;
        if actor.is_guest() || !actor.has(Permission::CommentCreateAll) {
            return Err(laravel::abort(403));
        }
        let row = self.target(&host, id).await?;
        self.reset();
        self.reply_to = Some(row.id);
        Ok(())
    }

    pub async fn begin_edit(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.target(&host, id).await?;
        if !can_edit(actor(&host)?, &row) {
            return Err(laravel::abort(403));
        }
        self.reset();
        self.editing = Some(row.id);
        self.body = row.safe_html;
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.reset();
    }

    pub async fn save(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = actor(&host)?;
        let repo = CommentRepo::new(&host.app.repo);
        if self.body.trim().is_empty() {
            cx.add_error("body", "Enter a comment.");
            return Ok(());
        }
        if let Some(id) = self.editing {
            let row = self.target(&host, id).await?;
            repo.change(actor, row.id, CommentChange::Edit(&self.body))
                .await
                .map_err(domain_error)?;
        } else {
            let parent = match self.reply_to {
                Some(id) => Some(i64::from(self.target(&host, id).await?.local_id)),
                None => None,
            };
            let html = format!("<p>{}</p>", escape_html(self.body.trim()).replace('\n', "<br>"));
            repo.create(actor, self.page_id, &html, parent, "")
                .await
                .map_err(domain_error)?;
        }
        self.reset();
        Ok(())
    }

    pub async fn archive(&mut self, id: u32, archived: bool, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.target(&host, id).await?;
        CommentRepo::new(&host.app.repo)
            .change(actor(&host)?, row.id, CommentChange::Archive(archived))
            .await
            .map_err(domain_error)?;
        self.reset();
        Ok(())
    }

    pub async fn delete_comment(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.target(&host, id).await?;
        CommentRepo::new(&host.app.repo)
            .change(actor(&host)?, row.id, CommentChange::Delete)
            .await
            .map_err(domain_error)?;
        self.reset();
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<ComponentViewData> {
        let host: WireHost = cx.extract().await?;
        let actor = actor(&host)?;
        let rows = self.rows(&host).await?;
        let can_create = !actor.is_guest() && actor.has(Permission::CommentCreateAll);
        let mut threads = Vec::new();
        for root in &CommentTree::new(&rows).roots {
            let mut nodes = Vec::new();
            let mut pending = vec![Some((root, 0usize))];
            while let Some(node) = pending.pop() {
                let Some((branch, depth)) = node else {
                    nodes.push(json!({"open":false}));
                    continue;
                };
                let row = branch.comment;
                nodes.push(json!({
                    "open":true, "id":row.id, "local_id":row.local_id,
                    "author":row.author_name.as_deref().unwrap_or("Deleted user"),
                    "html":row.safe_html, "root":depth == 0 && row.parent_id.is_none(),
                    "indent":depth.min(4), "can_edit":can_edit(actor, row),
                    "can_delete":can_delete(actor, row),
                }));
                pending.push(None);
                pending.extend(branch.children.iter().rev().map(|child| Some((child, depth + 1))));
            }
            threads.push(json!({"id":root.comment.id, "archived":root.comment.archived, "nodes":nodes}));
        }
        let markup = host
            .app
            .views
            .render(
                "comments.v2-threads",
                json!({"threads":threads, "can_create":can_create}),
                &host.view,
            )
            .map_err(|error| laravel::Error::new(500, error))?;
        let replying_to = self
            .reply_to
            .and_then(|id| rows.iter().find(|row| row.id == id))
            .map(|row| row.local_id)
            .unwrap_or_default();
        Ok(ComponentViewData::default()
            .with("can_create", can_create)
            .with("editing_comment", self.editing.is_some())
            .with("replying_to", replying_to)
            .with_html("thread_markup", laravel::view::Html::raw(markup)))
    }
}
