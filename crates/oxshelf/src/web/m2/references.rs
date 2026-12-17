use super::{Response, Result, WebRequest};
use crate::web::{
    Method, forbidden, method_not_allowed, missing,
    wiki::{checked, entity_by_slug, entity_view},
};
use oxshelf_core::{
    media::ImageService,
    models::EntityType,
    permissions::Permission,
    references::{CrossLinkParser, ReferenceStore},
    trash::TrashCan,
};
use oxshelf_mail::MailConfig;
use serde_json::{Value, json};

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    let (book, kind, slug) = match path {
        ["shelves", slug, "references"] => (None, EntityType::Shelf, *slug),
        ["books", slug, "references"] => (None, EntityType::Book, *slug),
        ["books", book, "chapter", slug, "references"] => (Some(*book), EntityType::Chapter, *slug),
        ["books", book, "page", slug, "references"] => (Some(*book), EntityType::Page, *slug),
        ["settings", "maintenance", "cleanup-images"] => return Some(cleanup_images(req).await),
        ["settings", "maintenance", "send-test-email"] => return Some(send_test_email(req).await),
        ["settings", "maintenance", "regenerate-references"] => return Some(regenerate(req).await),
        ["settings", "maintenance"] => return Some(maintenance(req).await),
        _ => return None,
    };
    Some(show(req, book, kind, slug).await)
}

async fn show(req: &WebRequest<'_>, book: Option<&str>, kind: EntityType, slug: &str) -> Result<Response> {
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let book = if let Some(slug) = book {
        Some(
            entity_by_slug(req, EntityType::Book, slug, None)
                .await?
                .ok_or_else(missing)?,
        )
    } else {
        None
    };
    let target = entity_by_slug(req, kind, slug, book.as_ref())
        .await?
        .ok_or_else(missing)?;
    let references = ReferenceStore::new(&req.app.repo)
        .incoming(req.actor()?, target.key)
        .await?
        .into_iter()
        .map(|(source, book_slug)| {
            let mut view = entity_view(&source, book_slug.as_deref().unwrap_or_default(), false);
            view["excerpt"] = json!("");
            json!({"from": view})
        })
        .collect::<Vec<_>>();
    let mut data = entity_view(&target, book.as_ref().map_or("", |b| b.slug.as_str()), false);
    data["book"] = book
        .as_ref()
        .map_or(Value::Null, |row| entity_view(row, "", false));
    data["chapter"] = if kind == EntityType::Page
        && let Some(chapter) = target.chapter_id
    {
        req.app
            .repo
            .visible_chapter(req.actor()?, chapter)
            .await?
            .map_or(Value::Null, |chapter| {
                entity_view(
                    &chapter.entity,
                    book.as_ref().map_or("", |b| b.slug.as_str()),
                    false,
                )
            })
    } else {
        Value::Null
    };
    let (name, view) = match kind {
        EntityType::Shelf => ("shelf", "shelves.references"),
        EntityType::Book => ("book", "books.references"),
        EntityType::Chapter => ("chapter", "chapters.references"),
        EntityType::Page => ("page", "pages.references"),
    };
    req.render(
        view,
        json!({name: data, "references": references, "page_title": target.name}),
    )
    .await
}

async fn maintenance(req: &WebRequest<'_>) -> Result<Response> {
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let counts = TrashCan::new(&req.app.repo).trashed_counts(actor).await?;
    let cleanup_images_warning = req
        .ctx
        .session
        .get("cleanup-images-warning")
        .and_then(serde_json::Value::as_str);
    req.render(
        "settings.maintenance",
        json!({
            "recycle_stats": counts,
            "version": crate::version(),
            "page_title": "Maintenance",
            "cleanup_images_warning": cleanup_images_warning,
        }),
    )
    .await
}

async fn cleanup_images(req: &mut WebRequest<'_>) -> Result<Response> {
    if req.method != Method::DELETE {
        return Err(method_not_allowed());
    }
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let ignore_revisions = checked(req.form.text("ignore_revisions"));
    let confirm = req.form.get("confirm").is_some();
    let service = ImageService::new(&req.app.repo, &req.app.media_storage);
    let images = service.cleanup_unused_images(!ignore_revisions, !confirm).await?;
    let count = images.len();
    req.session.old.insert(
        "ignore_revisions".into(),
        json!(if ignore_revisions { "true" } else { "false" }),
    );
    if count == 0 {
        req.flash("warning", "No unused images were found.");
        return Ok(req.redirect("/settings/maintenance"));
    }
    if !confirm {
        req.flash(
            "cleanup-images-warning",
            &format!(
                "{count} potential unused images were found. Run this action again to confirm deletion."
            ),
        );
    } else {
        req.flash("success", &format!("{count} images deleted."));
    }
    Ok(req.redirect("/settings/maintenance#image-cleanup"))
}

async fn send_test_email(req: &mut WebRequest<'_>) -> Result<Response> {
    if req.method != Method::POST {
        return Err(method_not_allowed());
    }
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let address = actor.user().email.clone();
    let app_name = req
        .ctx
        .settings
        .get("app-name")
        .and_then(Value::as_str)
        .unwrap_or("OxShelf");
    let subject = format!("{app_name} Test Email");
    let body = format!("This is a test email sent from {app_name}.");
    let result = match MailConfig::from_env(|key| req.app.config.get(key)) {
        Ok(config) => match config.message(&address, &subject, body) {
            Ok(message) => req
                .app
                .services
                .mail
                .send(message)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        },
        Err(e) => Err(e.to_string()),
    };
    match result {
        Ok(()) => req.flash("success", &format!("Test email sent to {address}")),
        Err(err) => req.flash("error", &format!("Failed to send test email: {err}")),
    }
    Ok(req.redirect("/settings/maintenance#send-test-email"))
}

async fn regenerate(req: &mut WebRequest<'_>) -> Result<Response> {
    if req.method != Method::POST {
        return Err(method_not_allowed());
    }
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let parser = CrossLinkParser::from_config(&req.app.config);
    match ReferenceStore::new(&req.app.repo)
        .regenerate(actor, &parser)
        .await
    {
        Ok(()) => req.flash("success", "Reference index has been regenerated!"),
        Err(_) => req.flash("error", "Could not regenerate the reference index."),
    }
    Ok(req.redirect("/settings/maintenance#regenerate-references"))
}
