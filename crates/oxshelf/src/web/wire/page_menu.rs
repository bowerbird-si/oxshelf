//! Reactive page overflow menu (`ox-page-menu`) with live Favourite & Watch actions.

use super::{WireHost, framework_error};
use oxshelf_core::{
    collaboration::{Favourites, WatchLevel, Watches},
    permissions::{Permission, PermissionApplicator},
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
    name = "ox-page-menu",
    view = "oxshelf-wire::page-menu",
    script = "src/web/wire-views/page-menu.js",
    guard = content_guard
)]
#[derive(Default, Deserialize, Serialize)]
struct PageMenu {
    #[locked]
    page_id: u64,
}

#[oxwire::actions]
impl PageMenu {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let _ = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if let Some(shell) = host.v2_shell.as_ref() {
            self.page_id = shell.page_id.unwrap_or(0);
        }
        Ok(())
    }

    pub fn refresh_page(&mut self) {}

    pub async fn toggle_favourite(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if actor.is_guest() {
            return Err(laravel::abort(403));
        }
        let repo = &host.app.repo;
        let link = repo
            .resolve_link(actor, self.page_id)
            .await
            .map_err(|err| framework_error(err.into()))?
            .filter(|link| !link.page.draft)
            .ok_or_else(|| laravel::abort(404))?;
        let page = link.page;
        let favs = Favourites::new(repo);
        let currently = favs
            .contains(actor, page.entity.key)
            .await
            .map_err(|err| framework_error(err.into()))?;
        favs.set(actor, page.entity.key, !currently)
            .await
            .map_err(|err| framework_error(err.into()))?;
        cx.dispatch("toast").with(json!({
            "title": if currently { "Removed from favourites" } else { "Added to favourites" },
            "description": page.entity.name,
            "category": "success",
        }));
        Ok(())
    }

    pub async fn toggle_watch(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if actor.is_guest() || !actor.has(Permission::ReceiveNotifications) {
            return Err(laravel::abort(403));
        }
        let repo = &host.app.repo;
        let link = repo
            .resolve_link(actor, self.page_id)
            .await
            .map_err(|err| framework_error(err.into()))?
            .filter(|link| !link.page.draft)
            .ok_or_else(|| laravel::abort(404))?;
        let page = link.page;
        let watches = Watches::new(repo);
        let effective = watches
            .effective_level(actor, &page.entity)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let inherited = watches
            .inherited_level(actor, &page.entity)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let currently_watching = matches!(
            effective,
            WatchLevel::Updates | WatchLevel::Comments | WatchLevel::New
        );
        let inherited_watching = matches!(
            inherited,
            WatchLevel::Updates | WatchLevel::Comments | WatchLevel::New
        );
        let next = if currently_watching {
            if inherited_watching {
                WatchLevel::Ignore
            } else {
                WatchLevel::Default
            }
        } else {
            WatchLevel::Updates
        };
        watches
            .set(actor, page.entity.key, next)
            .await
            .map_err(|err| framework_error(err.into()))?;
        cx.dispatch("toast").with(json!({
            "title": if next == WatchLevel::Updates { "Watching this page" } else { "Stopped watching" },
            "description": if next == WatchLevel::Updates {
                "You will be notified when this page is updated."
            } else {
                ""
            },
            "category": "success",
        }));
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let repo = &host.app.repo;
        let link = repo
            .resolve_link(actor, self.page_id)
            .await
            .map_err(|err| framework_error(err.into()))?
            .filter(|link| !link.page.draft)
            .ok_or_else(|| laravel::abort(404))?;
        let page = link.page;
        let perm = PermissionApplicator::new(repo, actor);
        let can_edit = perm
            .check_ownable_user_access(&page.entity, Permission::PageUpdate)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let can_delete = perm
            .check_ownable_user_access(&page.entity, Permission::PageDelete)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let can_copy = actor.has(Permission::PageCreateAll) || actor.has(Permission::PageCreateOwn);
        let can_move = can_edit && can_delete;
        let can_permissions = perm
            .check_ownable_user_access(&page.entity, Permission::RestrictionsManage)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let can_export = actor.has(Permission::ContentExport);
        let can_revisions = actor.has(Permission::RevisionViewAll);
        let can_watch = !actor.is_guest() && actor.has(Permission::ReceiveNotifications);
        let has_manage_actions = can_revisions || can_copy || can_move || can_permissions;

        let is_favourite = if actor.is_guest() {
            false
        } else {
            Favourites::new(repo)
                .contains(actor, page.entity.key)
                .await
                .map_err(|err| framework_error(err.into()))?
        };
        let is_watching = if can_watch {
            matches!(
                Watches::new(repo)
                    .effective_level(actor, &page.entity)
                    .await
                    .map_err(|err| framework_error(err.into()))?,
                WatchLevel::New | WatchLevel::Updates | WatchLevel::Comments
            )
        } else {
            false
        };
        let base_path = crate::web::wiki::url(&page.entity, &link.book_slug, false);
        let base = host.app.location(&base_path);
        Ok(json!({
            "is_member": !actor.is_guest(),
            "is_favourite": is_favourite,
            "can_watch": can_watch,
            "is_watching": is_watching,
            "can_revisions": can_revisions,
            "revision_count": if can_revisions { page.revision_count } else { 0 },
            "has_manage_actions": has_manage_actions,
            "can_edit": can_edit,
            "can_copy": can_copy,
            "can_move": can_move,
            "can_permissions": can_permissions,
            "can_export": can_export,
            "can_delete": can_delete,
            "edit_url": format!("{base}/edit"),
            "revisions_url": if can_revisions { format!("{base}/revisions") } else { String::new() },
            "copy_url": format!("{base}/copy"),
            "move_url": format!("{base}/move"),
            "permissions_url": format!("{base}/permissions"),
            "export_pdf_url": format!("{base}/export/pdf"),
            "export_md_url": format!("{base}/export/markdown"),
            "export_html_url": format!("{base}/export/html"),
            "export_txt_url": format!("{base}/export/plaintext"),
            "delete_url": format!("{base}/delete"),
        }))
    }
}
