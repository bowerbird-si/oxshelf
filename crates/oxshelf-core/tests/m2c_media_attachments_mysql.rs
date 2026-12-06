//! Storage and permission parity against BookStack's MariaDB schema.

mod common;

use common::{Result, live};
use laravel_rust_image::Image;
use oxshelf_core::{
    DomainError,
    attachments::{AttachmentDownload, AttachmentService, AttachmentUpload},
    config::{OxShelfConfig, StorageMode},
    entities::ContainerInput,
    media::{GalleryFilter, ImageService, MediaStorage, PageImageKind},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    revisions::PageInput,
    roles::RoleInput,
    users::UserInput,
};
use sqlx::AssertSqlSafe;
use tokio::io::AsyncReadExt;

#[test]
fn disk_options_inherit_independently() -> Result {
    let c = OxShelfConfig::from_pairs([
        ("STORAGE_TYPE", "s3"),
        ("STORAGE_IMAGE_TYPE", "local_secure_restricted"),
    ])?;
    assert_eq!(c.image_storage(), StorageMode::LocalSecureRestricted);
    assert_eq!(c.attachment_storage(), StorageMode::S3);
    assert!(OxShelfConfig::from_pairs([("STORAGE_IMAGE_TYPE", "unknown")]).is_err());
    Ok(())
}

#[tokio::test]
async fn restricted_images_follow_owning_type_and_draft_visibility() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("STORAGE_TYPE", "local_secure_restricted")])?;
        let root = tempfile::tempdir()?;
        let disks = MediaStorage::new(&config, root.path())?;
        let service = ImageService::new(&f.repo, &disks);
        let admin = f.repo.user_context(1).await?;
        let guest = f.repo.public_user().await?;
        let shelf = f
            .repo
            .create_shelf(
                &admin,
                &ContainerInput {
                    name: "Shelf",
                    ..Default::default()
                },
            )
            .await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Book",
                    ..Default::default()
                },
            )
            .await?;
        let page = f
            .repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Page"),
                    ..Default::default()
                },
            )
            .await?;
        let draft = f.repo.create_draft_page(&admin, book.entity.key.id, None).await?;
        for key in [shelf.entity.key, book.entity.key, page.entity.key] {
            PermissionsUpdater::new(&f.repo)
                .update_entity_permissions(
                    &admin,
                    key,
                    &[EntityPermissionRule {
                        role_id: 4,
                        ..Default::default()
                    }],
                    None,
                )
                .await?;
        }
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Media reader",
                    permissions: &[
                        Permission::PageViewAll,
                        Permission::BookViewAll,
                        Permission::BookshelfViewAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let reader = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Reader",
                    email: "reader@example.test",
                    password: Some("example-password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let reader = f.repo.user_context(reader.id).await?;
        let png = Image::create(100, 50)?.to_png()?.into_bytes();
        let table = f.table("images");

        for (dir, kind, owner, reader_can_view, guest_can_view) in [
            ("gallery", "gallery", page.entity.key.id, true, false),
            ("drawio", "drawio", page.entity.key.id, true, false),
            ("draft", "gallery", draft.entity.key.id, false, false),
            ("cover_book", "cover_book", book.entity.key.id, true, false),
            (
                "cover_bookshelf",
                "cover_bookshelf",
                shelf.entity.key.id,
                true,
                false,
            ),
            ("user", "user", 9999, true, true),
            ("system", "system", 9999, true, true),
            ("unknown", "unknown", page.entity.key.id, false, false),
        ] {
            let path = format!("/uploads/images/{dir}/2026-12/sample.png");
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (path,type,uploaded_to,name,url) VALUES (?,?,?,'image',?)"
            )))
            .bind(&path)
            .bind(kind)
            .bind(owner)
            .bind(&path)
            .execute(&f.pool)
            .await?;
            let disk = if dir == "system" { "public" } else { "storage" };
            for variant in ["", "thumbs-150-150/", "scaled-1680-/"] {
                let key = format!("uploads/images/{dir}/2026-12/{variant}sample.png");
                let target = root.path().join(disk).join(&key);
                std::fs::create_dir_all(target.parent().ok_or("parent")?)?;
                std::fs::write(&target, &png)?;
                assert_eq!(
                    service.serve(Some(&reader), &key).await.is_ok(),
                    reader_can_view,
                    "{key}"
                );
                assert_eq!(
                    service.serve(Some(&guest), &key).await.is_ok(),
                    guest_can_view,
                    "{key}"
                );
                assert_eq!(
                    service.serve(Some(&admin), &key).await.is_ok(),
                    kind != "unknown",
                    "{key}"
                );
                if kind == "system" {
                    assert!(service.serve(None, &key).await.is_ok(), "{key}");
                }
            }
        }
        let orphan = "uploads/images/gallery/2026-12/orphan.png";
        std::fs::write(root.path().join("storage").join(orphan), &png)?;
        assert!(matches!(
            service.serve(Some(&admin), orphan).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            service
                .serve(Some(&admin), "uploads/images/gallery/2026-12/SAMPLE.png")
                .await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            service
                .serve(None, "uploads/images/gallery/2026-12/sample.png")
                .await,
            Err(DomainError::Forbidden)
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn image_and_attachment_lifecycles_use_confined_disks_and_checked_ownership() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("STORAGE_TYPE", "local")])?;
        let root = tempfile::tempdir()?;
        let disks = MediaStorage::new(&config, root.path())?;
        let images = ImageService::new(&f.repo, &disks);
        let attachments = AttachmentService::new(&f.repo, &disks);
        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Media owner",
                    permissions: &[
                        Permission::PageViewAll,
                        Permission::ImageCreateAll,
                        Permission::AttachmentCreateAll,
                        Permission::ImageUpdateOwn,
                        Permission::AttachmentUpdateOwn,
                        Permission::ImageDeleteOwn,
                        Permission::AttachmentDeleteOwn,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let editor = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Editor",
                    email: "editor@example.test",
                    password: Some("example-password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let editor = f.repo.user_context(editor.id).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Book",
                    ..Default::default()
                },
            )
            .await?;
        let page = f
            .repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Page"),
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key
            .id;
        let png = Image::create(40, 20)?.to_png()?.into_bytes();
        assert!(matches!(
            images
                .create(&editor, PageImageKind::Gallery, page, "x.png", png.clone())
                .await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            attachments
                .link(&editor, page, "Link", "https://example.test/")
                .await,
            Err(DomainError::Forbidden)
        ));
        let image = images
            .create(&admin, PageImageKind::Gallery, page, "Safe Name.png", png.clone())
            .await?;
        let path = image.path.trim_start_matches('/');
        assert!(path.starts_with("uploads/images/gallery/"));
        assert!(path.ends_with("/safe-name.png"));
        let target = root.path().join("public").join(path);
        assert!(target.is_file());
        let parent = target.parent().ok_or("parent")?;
        let thumb = parent.join("thumbs-150-150/safe-name.png");
        let scaled = parent.join("scaled-1680-/safe-name.png");
        assert_eq!(Image::read(&std::fs::read(&thumb)?)?.dimensions(), (150, 150));
        assert!(scaled.is_file());
        let (found, more) = images
            .list(
                &admin,
                PageImageKind::Gallery,
                GalleryFilter {
                    page: 1,
                    uploaded_to: Some(page),
                    filter_type: Some("book"),
                    search: Some("Safe"),
                },
            )
            .await?;
        assert_eq!(found.len(), 1);
        assert!(!more);
        assert!(matches!(
            images.rename(&editor, image.id, "No rename").await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            images.delete(&editor, image.id).await,
            Err(DomainError::Forbidden)
        ));
        let upload = |name| -> Result<_> {
            use std::io::{Seek, Write};
            let mut file = tempfile::tempfile()?;
            file.write_all(b"attachment content")?;
            file.rewind()?;
            Ok(AttachmentUpload {
                name,
                file: tokio::fs::File::from_std(file),
                len: 18,
            })
        };
        let row = attachments
            .upload(&admin, page, upload("name.txt".into())?)
            .await?;
        let path: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT path FROM {} WHERE id=?",
            f.table("attachments")
        )))
        .bind(row.id)
        .fetch_one(&f.pool)
        .await?;
        assert!(root.path().join("storage").join(&path).is_file());
        assert!(!root.path().join("public").join(&path).exists());
        assert!(matches!(
            attachments.editable(&editor, row.id).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            attachments.delete(&editor, row.id).await,
            Err(DomainError::Forbidden)
        ));
        let AttachmentDownload::File { object, .. } = attachments.download(&editor, row.id).await? else {
            return Err("not an attachment file".into());
        };
        let mut result = String::new();
        object
            .reader(Some((11, 17)))
            .await?
            .read_to_string(&mut result)
            .await?;
        assert_eq!(result, "content");
        attachments.delete(&admin, row.id).await?;
        assert!(!root.path().join("storage").join(&path).exists());

        let outside = root.path().join("outside.png");
        std::fs::write(&outside, &png)?;
        let symlink = parent.join("alias.png");
        std::os::unix::fs::symlink(&outside, symlink)?;
        let folder_link = root.path().join("public/uploads/images/gallery/alias");
        std::os::unix::fs::symlink(parent, folder_link)?;
        for path in [
            "uploads/images/gallery/alias/safe-name.png".into(),
            "uploads/images/../outside.png".into(),
            "uploads/images/x\0.png".into(),
            format!(
                "{}/alias.png",
                target
                    .strip_prefix(root.path().join("public"))?
                    .parent()
                    .ok_or("parent")?
                    .display()
            ),
        ] {
            assert!(
                matches!(images.serve(None, &path).await, Err(DomainError::NotFound)),
                "{path:?}"
            );
        }
        images.delete(&admin, image.id).await?;
        assert!(!target.exists() && !thumb.exists() && !scaled.exists());
        assert_eq!(std::fs::read(outside)?, png);
        Ok(())
    })
    .await
}
