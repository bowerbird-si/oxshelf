//! Page-scoped gallery and attachment management using sealed Oxwire uploads.

use super::{WireHost, domain_error, framework_error, v2::safe_image_url};
use oxshelf_core::{
    attachments::{Attachment, AttachmentService, AttachmentUpload},
    auth::UserContext,
    media::{GalleryFilter, ImageRecord, ImageService, PageImageKind},
    permissions::Permission,
};
use oxwire::{Cx, GuardCx, TemporaryUpload};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Seek, Write};

async fn guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    cx.request()
        .extension::<WireHost>()
        .and_then(|host| host.actor.as_ref())
        .filter(|actor| !actor.is_guest())
        .map(|_| ())
        .ok_or_else(|| laravel::abort(403))
}

#[oxwire::component(name = "ox-media-manager", view = "oxshelf-wire::media-manager", guard = guard)]
#[derive(Default, Deserialize, Serialize)]
struct MediaManager {
    #[locked]
    page_id: u64,
    #[locked]
    attachment_tab: bool,
    #[locked]
    gallery_loaded: bool,
    #[locked]
    gallery_page: u32,
    #[locked]
    editing_image: Option<u32>,
    #[locked]
    editing_attachment: Option<u32>,
    #[locked]
    editing_external: bool,
    #[locked]
    attachment_offset: u64,
    #[upload]
    image_upload: Option<TemporaryUpload>,
    #[upload]
    attachment_upload: Option<TemporaryUpload>,
    image_name: String,
    attachment_name: String,
    attachment_url: String,
    filter: String,
    search: String,
}

fn actor(host: &WireHost) -> oxwire::Result<&UserContext> {
    host.actor.as_ref().ok_or_else(|| laravel::abort(403))
}

fn images(host: &WireHost) -> ImageService<'_> {
    ImageService::new(&host.app.repo, &host.app.media_storage).for_page_manager()
}

fn attachments(host: &WireHost) -> AttachmentService<'_> {
    AttachmentService::new(&host.app.repo, &host.app.media_storage).for_page_manager()
}

impl MediaManager {
    async fn editable<'a>(&self, host: &'a WireHost) -> oxwire::Result<&'a UserContext> {
        let actor = actor(host)?;
        if actor.is_guest()
            || !attachments(host)
                .can_edit_page(actor, self.page_id)
                .await
                .map_err(domain_error)?
        {
            return Err(laravel::abort(403));
        }
        Ok(actor)
    }

    async fn attachment(&self, host: &WireHost, id: u32) -> oxwire::Result<Attachment> {
        let actor = self.editable(host).await?;
        attachments(host)
            .get_for_page(actor, self.page_id, id)
            .await
            .map_err(domain_error)
    }

    async fn image(&self, host: &WireHost, id: u32) -> oxwire::Result<ImageRecord> {
        let actor = self.editable(host).await?;
        let row = images(host).details(actor, id).await.map_err(domain_error)?;
        if row.kind != "gallery" {
            return Err(laravel::abort(404));
        }
        Ok(row)
    }

    fn clear_attachment_form(&mut self) {
        self.editing_attachment = None;
        self.editing_external = false;
        self.attachment_name.clear();
        self.attachment_url.clear();
    }
}

impl oxwire::Hooks for MediaManager {
    fn hydrate(&mut self, cx: &mut Cx) -> oxwire::Result<()> {
        // Hooks are synchronous. The host checks these exact page IDs against
        // the database before forwarding the envelope. OxWire has now
        // authenticated the snapshot and restored its locked page_id.
        if cx
            .session()
            .and_then(|session| session.get::<Vec<u64>>(super::EDITABLE_PAGES))
            .is_some_and(|pages| pages.contains(&self.page_id))
        {
            Ok(())
        } else {
            Err(laravel::abort(403))
        }
    }
}

#[oxwire::actions]
impl MediaManager {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        self.page_id = host
            .v2_shell
            .as_ref()
            .and_then(|shell| shell.page_id)
            .ok_or_else(|| laravel::abort(404))?;
        self.editable(&host).await?;
        self.filter = "all".into();
        self.gallery_page = 1;
        Ok(())
    }

    pub async fn show_tab(&mut self, attachment: bool, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        self.editable(&host).await?;
        self.attachment_tab = attachment;
        self.gallery_loaded |= !attachment;
        Ok(())
    }

    pub fn page_attachments(&mut self, next: bool) {
        self.attachment_offset = if next {
            self.attachment_offset.saturating_add(25).min(i64::MAX as u64)
        } else {
            self.attachment_offset.saturating_sub(25)
        };
    }

    pub fn filter_gallery(&mut self) {
        self.gallery_page = 1;
    }

    pub fn page_gallery(&mut self, next: bool) {
        self.gallery_page = if next {
            self.gallery_page.saturating_add(1)
        } else {
            self.gallery_page.saturating_sub(1).max(1)
        };
    }

    pub async fn save_image(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = self.editable(&host).await?;
        if !actor.has(Permission::ImageCreateAll) {
            return Err(laravel::abort(403));
        }
        let Some(file) = &self.image_upload else {
            cx.add_error("image_upload", "Choose an image first.");
            return Ok(());
        };
        let _permit = host.app.upload_limiter.acquire().map_err(framework_error)?;
        let data = file.bytes(host.app.config.file_upload_limit_bytes()).await?;
        images(&host)
            .create(
                actor,
                PageImageKind::Gallery,
                self.page_id,
                file.client_name(),
                data,
            )
            .await
            .map_err(domain_error)?;
        let _ = file.delete().await; // The service committed; the upload sweeper handles cleanup failures.
        self.image_upload = None;
        self.gallery_page = 1;
        self.search.clear();
        Ok(())
    }

    pub async fn edit_image(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.image(&host, id).await?;
        if !images(&host).can_update(actor(&host)?, &row) {
            return Err(laravel::abort(403));
        }
        self.image_name = row.name;
        self.editing_image = Some(id);
        Ok(())
    }

    pub async fn rename_image(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let id = self.editing_image.ok_or_else(|| laravel::abort(404))?;
        let row = self.image(&host, id).await?;
        images(&host)
            .update_for_page(actor(&host)?, self.page_id, row.id, &self.image_name)
            .await
            .map_err(domain_error)?;
        self.cancel_image_edit();
        Ok(())
    }

    pub fn cancel_image_edit(&mut self) {
        self.editing_image = None;
        self.image_name.clear();
    }

    pub async fn delete_image(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.image(&host, id).await?;
        images(&host)
            .delete_for_page(actor(&host)?, self.page_id, row.id)
            .await
            .map_err(domain_error)?;
        self.cancel_image_edit();
        Ok(())
    }

    pub async fn save_attachment(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = self.editable(&host).await?;
        if !actor.has(Permission::AttachmentCreateAll) {
            return Err(laravel::abort(403));
        }
        let Some(file) = &self.attachment_upload else {
            cx.add_error("attachment_upload", "Choose a file first.");
            return Ok(());
        };
        let _permit = host.app.upload_limiter.acquire().map_err(framework_error)?;
        let bytes = file.bytes(host.app.config.file_upload_limit_bytes()).await?;
        let len = bytes.len() as u64;
        let name = file.client_name().to_owned();
        let data = tokio::task::spawn_blocking(move || {
            let mut data = tempfile::tempfile()?;
            data.write_all(&bytes)?;
            data.rewind()?;
            Ok::<_, std::io::Error>(data)
        })
        .await
        .map_err(|_| laravel::abort(500))??;
        attachments(&host)
            .upload(
                actor,
                self.page_id,
                AttachmentUpload {
                    name,
                    file: data.into(),
                    len,
                },
            )
            .await
            .map_err(domain_error)?;
        let _ = file.delete().await;
        self.attachment_upload = None;
        Ok(())
    }

    pub async fn edit_attachment(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let row = self.attachment(&host, id).await?;
        if !attachments(&host).can_update(actor(&host)?, &row) {
            return Err(laravel::abort(403));
        }
        self.editing_external = row.external;
        self.attachment_url = row.external_url().unwrap_or_default();
        self.attachment_name = row.name;
        self.editing_attachment = Some(id);
        Ok(())
    }

    pub async fn save_link(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = self.editable(&host).await?;
        let service = attachments(&host);
        if let Some(id) = self.editing_attachment {
            let row = self.attachment(&host, id).await?;
            service
                .update_for_page(
                    actor,
                    self.page_id,
                    id,
                    &self.attachment_name,
                    row.external.then_some(self.attachment_url.as_str()),
                )
                .await
                .map_err(domain_error)?;
        } else {
            service
                .link(actor, self.page_id, &self.attachment_name, &self.attachment_url)
                .await
                .map_err(domain_error)?;
        }
        self.clear_attachment_form();
        Ok(())
    }

    pub fn cancel_attachment_edit(&mut self) {
        self.clear_attachment_form();
    }

    pub async fn delete_attachment(&mut self, id: u32, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = self.editable(&host).await?;
        let service = attachments(&host);
        service
            .delete_for_page(actor, self.page_id, id)
            .await
            .map_err(domain_error)?;
        if self.editing_attachment == Some(id) {
            self.clear_attachment_form();
        }
        // Clamp management offset back onto a populated page if the last item on this page was deleted.
        while self.attachment_offset > 0 {
            let (rows, _) = service
                .list_page(actor, self.page_id, 25, self.attachment_offset)
                .await
                .map_err(domain_error)?;
            if !rows.is_empty() {
                break;
            }
            self.attachment_offset = self.attachment_offset.saturating_sub(25);
        }
        Ok(())
    }

    async fn with(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = self.editable(&host).await?;
        let service = attachments(&host);
        let format_rows = |rows: &[Attachment]| -> Vec<Value> {
            rows.iter()
                .filter_map(|row| {
                    let url = if row.external {
                        row.external_url()?
                    } else {
                        host.app.location(&format!("/attachments/{}", row.id))
                    };
                    Some(json!({
                        "id":row.id, "url":url, "name":row.name, "external":row.external,
                        "can_update":service.can_update(actor, row),
                        "can_delete":service.can_delete(actor, row),
                    }))
                })
                .collect()
        };
        // Reader summary always shows the first 25 attachments independently of dialog pagination.
        let (summary_rows, summary_more) = service
            .list_page(actor, self.page_id, 25, 0)
            .await
            .map_err(domain_error)?;
        let summary_attachments = format_rows(&summary_rows);

        let (mut rows, mut more_attachments) = if self.attachment_offset == 0 {
            (summary_rows, summary_more)
        } else {
            service
                .list_page(actor, self.page_id, 25, self.attachment_offset)
                .await
                .map_err(domain_error)?
        };
        while self.attachment_offset > 0 && rows.is_empty() {
            self.attachment_offset = self.attachment_offset.saturating_sub(25);
            let page = service
                .list_page(actor, self.page_id, 25, self.attachment_offset)
                .await
                .map_err(domain_error)?;
            rows = page.0;
            more_attachments = page.1;
        }
        let can_edit = true;
        let attachments = format_rows(&rows);

        let gallery = images(&host);
        let (rows, more) = if can_edit && self.gallery_loaded && !self.attachment_tab {
            gallery
                .list(
                    actor,
                    PageImageKind::Gallery,
                    GalleryFilter {
                        page: self.gallery_page,
                        uploaded_to: Some(self.page_id),
                        filter_type: Some(&self.filter),
                        search: Some(
                            self.search
                                .get(..self.search.floor_char_boundary(255))
                                .unwrap_or_default(),
                        ),
                    },
                )
                .await
                .map_err(domain_error)?
        } else {
            (Vec::new(), false)
        };
        let images: Vec<_> = rows
            .iter()
            .filter_map(|row| {
                let url = safe_image_url(&host.app, &row.url)?;
                let data = serde_json::to_value(row).ok()?;
                let thumb = data["thumbs"]["gallery"]
                    .as_str()
                    .and_then(|url| safe_image_url(&host.app, url))
                    .unwrap_or_else(|| url.clone());
                Some(json!({
                    "id":row.id, "name":row.name, "url":url, "thumb":thumb,
                    "can_update":gallery.can_update(actor, row), "can_delete":gallery.can_delete(actor, row),
                }))
            })
            .collect();
        let preview = self
            .image_upload
            .as_ref()
            .and_then(|file| oxwire::temporary_url(file).ok());
        Ok(json!({
            "can_edit":can_edit, "images":images, "attachments":attachments,
            "summary_attachments":summary_attachments,
            "summary_more_attachments":summary_more,
            "can_upload_image":can_edit && actor.has(Permission::ImageCreateAll),
            "can_upload_attachment":can_edit && actor.has(Permission::AttachmentCreateAll),
            "image_ready":self.image_upload.is_some(), "attachment_ready":self.attachment_upload.is_some(),
            "preview_url":preview.unwrap_or_default(),
            "on_attachments":self.attachment_tab, "has_more":more, "has_previous":self.gallery_page > 1,
            "more_attachments":more_attachments, "previous_attachments":self.attachment_offset > 0,
            "renaming":self.editing_image.is_some(),
            "editing_link":self.editing_attachment.is_some() && self.editing_external,
            "editing_file":self.editing_attachment.is_some() && !self.editing_external,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::MediaManager;

    #[test]
    fn gallery_pagination_advances_past_page_one_thousand() {
        let mut manager = MediaManager {
            gallery_page: 1000,
            ..Default::default()
        };
        manager.page_gallery(true);
        assert_eq!(manager.gallery_page, 1001);
        manager.page_gallery(false);
        assert_eq!(manager.gallery_page, 1000);
    }
}
