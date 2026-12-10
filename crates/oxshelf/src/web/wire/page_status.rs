//! Inline workflow status for a published page.

use super::{WireHost, framework_error};
use crate::web::graph::{status, status_choices, status_label};
use oxshelf_core::{
    auth::UserContext,
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
};
use oxwire::{Cx, GuardCx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

async fn content_guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    cx.request()
        .extension::<WireHost>()
        .and_then(|host| host.actor.as_ref())
        .map(|_| ())
        .ok_or_else(|| laravel::abort(403))
}

#[oxwire::component(name = "ox-page-status", view = "oxshelf-wire::page-status", guard = content_guard)]
#[derive(Default, Deserialize, Serialize)]
struct PageStatus {
    #[locked]
    page_id: u64,
}

async fn visible_page(host: &WireHost, actor: &UserContext, id: u64) -> oxwire::Result<Option<Entity>> {
    host.app
        .repo
        .visible_graph_entity(actor, EntityKey::new(id, EntityType::Page))
        .await
        .map_err(|err| framework_error(err.into()))
}

async fn can_edit(host: &WireHost, actor: &UserContext, page: &Entity) -> oxwire::Result<bool> {
    PermissionApplicator::new(&host.app.repo, actor)
        .check_ownable_user_access(page, Permission::PageUpdate)
        .await
        .map_err(|err| framework_error(err.into()))
}

#[oxwire::actions]
impl PageStatus {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        self.page_id = host.v2_shell.as_ref().and_then(|s| s.page_id).unwrap_or(0);
        Ok(())
    }

    /// Updates the workflow status independently of publication.
    ///
    /// ```
    /// use oxshelf_core::knowledge_graph::WorkflowStatus;
    /// assert_eq!(WorkflowStatus::Verified.as_str(), "verified");
    /// ```
    pub async fn set_status(&mut self, value: String, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let page = visible_page(&host, actor, self.page_id)
            .await?
            .ok_or_else(|| laravel::abort(403))?;
        if !can_edit(&host, actor, &page).await? {
            return Err(laravel::abort(403));
        }
        let next = status(&value);
        if next.is_none() && !value.is_empty() {
            return Err(laravel::abort(422));
        }
        host.app
            .repo
            .set_page_status(actor, self.page_id, next)
            .await
            .map_err(|err| framework_error(err.into()))?;
        cx.dispatch("toast")
            .with(json!({"title":"Page status updated", "category":"success"}));
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let Some(page) = visible_page(&host, actor, self.page_id).await? else {
            return Ok(json!({"visible":false}));
        };
        let current = host
            .app
            .repo
            .page_extension(self.page_id)
            .await
            .map_err(|err| framework_error(err.into()))?
            .and_then(|e| e.workflow_status);
        let options: Vec<_> = status_choices()
            .map(|status| {
                json!({
                    "key":status.as_str(), "label":status_label(status), "selected":current == Some(status)
                })
            })
            .collect();
        Ok(json!({
            "visible":true, "can_edit":can_edit(&host, actor, &page).await?,
            "status":current.map(|s| s.as_str()).unwrap_or_default(),
            "label":current.map(status_label).unwrap_or("No status"),
            "options":options
        }))
    }
}
