//! Page-scoped discussion actions over the existing comment repository.

use super::{WireHost, domain_error, v2::escape_html};
use oxshelf_core::{
    auth::UserContext,
    collaboration::{Comment, CommentChange, CommentRepo},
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
    #[locked]
    offset: u64,
    #[locked]
    archived: bool,
    #[locked]
    parent_local_id: Option<u32>,
    #[locked]
    parent_stack: Vec<DiscussionPosition>,
    body: String,
}

#[derive(Default, Deserialize, Serialize, oxwire::Wire)]
struct DiscussionPosition {
    parent: Option<u32>,
    offset: u64,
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
    async fn target(&self, host: &WireHost, id: u32) -> oxwire::Result<Comment> {
        CommentRepo::new(&host.app.repo)
            .get_for_page(actor(host)?, self.page_id, id)
            .await
            .map_err(domain_error)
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

    pub fn page_comments(&mut self, next: bool) {
        self.offset = if next {
            self.offset.saturating_add(20).min(i64::MAX as u64)
        } else {
            self.offset.saturating_sub(20)
        };
        self.reset();
    }

    pub fn show_archived(&mut self, archived: bool) {
        self.archived = archived;
        self.offset = 0;
        self.parent_local_id = None;
        self.parent_stack.clear();
        self.reset();
    }

    pub async fn show_replies(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let parent = self.target(&host, id).await?;
        if self.parent_stack.len() >= 128 {
            // Keep the signed component state bounded for imported deep trees.
            self.parent_stack.remove(0);
        }
        self.parent_stack.push(DiscussionPosition {
            parent: self.parent_local_id,
            offset: self.offset,
        });
        self.parent_local_id = Some(parent.local_id);
        self.offset = 0;
        self.reset();
        Ok(())
    }

    pub fn back_to_comments(&mut self) {
        let position = self.parent_stack.pop().unwrap_or_default();
        self.parent_local_id = position.parent;
        self.offset = position.offset;
        self.reset();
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
            repo.change_for_page(actor, self.page_id, row.id, CommentChange::Edit(&self.body))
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
            .change_for_page(
                actor(&host)?,
                self.page_id,
                row.id,
                CommentChange::Archive(archived),
            )
            .await
            .map_err(domain_error)?;
        self.reset();
        Ok(())
    }

    pub async fn delete_comment(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.target(&host, id).await?;
        CommentRepo::new(&host.app.repo)
            .change_for_page(actor(&host)?, self.page_id, row.id, CommentChange::Delete)
            .await
            .map_err(domain_error)?;
        self.reset();
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<ComponentViewData> {
        let host: WireHost = cx.extract().await?;
        let actor = actor(&host)?;
        let comments = CommentRepo::new(&host.app.repo);
        let (rows, more) = comments
            .discussion_page(
                actor,
                self.page_id,
                self.parent_local_id,
                self.archived,
                self.offset,
            )
            .await
            .map_err(domain_error)?;
        let can_create = !actor.is_guest() && actor.has(Permission::CommentCreateAll);
        let threads: Vec<_> = rows
            .iter()
            .map(|(row, has_replies)| {
                json!({
                    "id":row.id, "archived":self.archived, "has_replies":has_replies,
                    "nodes":[{
                        "open":true, "id":row.id, "local_id":row.local_id,
                        "author":row.author_name.as_deref().unwrap_or("Deleted user"),
                        "html":row.safe_html, "root":row.parent_id.is_none(),
                        "indent":0, "can_edit":can_edit(actor, row), "can_delete":can_delete(actor, row),
                    }, {"open":false}],
                })
            })
            .collect();
        let markup = host
            .app
            .views
            .render(
                "comments.v2-threads",
                json!({"threads":threads, "can_create":can_create}),
                &host.view,
            )
            .map_err(|error| laravel::Error::new(500, error))?;
        let replying_to = if let Some(id) = self.reply_to {
            self.target(&host, id).await?.local_id
        } else {
            0
        };
        Ok(ComponentViewData::default()
            .with("can_create", can_create)
            .with("archived", self.archived)
            .with("parent_local_id", self.parent_local_id.unwrap_or_default())
            .with("reply_view", self.parent_local_id.is_some())
            .with("previous", self.offset > 0)
            .with("more", more)
            .with("editing_comment", self.editing.is_some())
            .with("replying_to", replying_to)
            .with_html("thread_markup", laravel::view::Html::raw(markup)))
    }
}
