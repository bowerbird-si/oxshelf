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
        ("APP_ENV", "testing"),
        ("STORAGE_TYPE", "s3"),
        ("STORAGE_IMAGE_TYPE", "local_secure_restricted"),
    ])?;
    assert_eq!(c.image_storage(), StorageMode::LocalSecureRestricted);
    assert_eq!(c.attachment_storage(), StorageMode::S3);
    assert!(OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("STORAGE_IMAGE_TYPE", "unknown")]).is_err());
    Ok(())
}

#[tokio::test]
async fn restricted_images_follow_owning_type_and_draft_visibility() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ])?;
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
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("STORAGE_TYPE", "local")])?;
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
                        Permission::BookViewAll,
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
        assert!(path.ends_with("-safe-name.png"));
        let basename = path.rsplit('/').next().ok_or("basename")?;
        let target = root.path().join("public").join(path);
        assert!(target.is_file());
        let parent = target.parent().ok_or("parent")?;
        let thumb = parent.join("thumbs-150-150").join(basename);
        let scaled = parent.join("scaled-1680-").join(basename);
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
        let guard = f.table("att_guard");
        let table = f.table("attachments");
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE TABLE {guard} (attachment_id INT UNSIGNED NOT NULL, FOREIGN KEY (attachment_id) REFERENCES {table}(id) ON DELETE RESTRICT) ENGINE=InnoDB"
        )))
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {guard} (attachment_id) VALUES (?)"
        )))
        .bind(row.id)
        .execute(&f.pool)
        .await?;
        assert!(attachments.delete(&admin, row.id).await.is_err());
        assert!(attachments.download(&admin, row.id).await.is_ok());
        sqlx::raw_sql(AssertSqlSafe(format!("DROP TABLE {guard}")))
            .execute(&f.pool)
            .await?;
        attachments.delete(&admin, row.id).await?;
        assert!(!root.path().join("storage").join(&path).exists());

        let outside = root.path().join("outside.png");
        std::fs::write(&outside, &png)?;
        let symlink = parent.join("alias.png");
        std::os::unix::fs::symlink(&outside, symlink)?;
        let folder_link = root.path().join("public/uploads/images/gallery/alias");
        std::os::unix::fs::symlink(parent, folder_link)?;
        for path in [
            format!("uploads/images/gallery/alias/{basename}"),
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
        let concurrent_disks = MediaStorage::new(&config, root.path())?;
        let concurrent_images = ImageService::new(&f.repo, &concurrent_disks);
        let (first, second) = tokio::try_join!(
            images.create(&admin, PageImageKind::Gallery, page, "Safe Name.png", png.clone()),
            concurrent_images.create(&admin, PageImageKind::Gallery, page, "Safe Name.png", png.clone())
        )?;
        assert_ne!(first.path, second.path);
        assert_ne!(first.path, image.path);
        assert_ne!(second.path, image.path);
        let check = f.table("chk_img");
        let table = f.table("images");
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER TABLE {table} ADD CONSTRAINT {check} CHECK (name NOT LIKE 'Rollback%')"
        )))
        .execute(&f.pool)
        .await?;
        let files = |folder: &std::path::Path| -> Result<_> {
            let mut out = Vec::new();
            for entry in std::fs::read_dir(folder)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    out.push(entry.file_name());
                }
            }
            out.sort_unstable();
            Ok(out)
        };
        let dirs = [parent.to_path_buf(), parent.join("thumbs-150-150"), parent.join("scaled-1680-")];
        let before = dirs.iter().map(|dir| files(dir)).collect::<Result<Vec<_>>>()?;
        assert!(images.create(&admin, PageImageKind::Gallery, page, "Rollback Name.png", png.clone()).await.is_err());
        let after = dirs.iter().map(|dir| files(dir)).collect::<Result<Vec<_>>>()?;
        assert_eq!(before, after);
        assert_eq!(std::fs::read(&target)?, png);
        let mut legacy = Vec::new();
        for dir in ["thumbs-300-200", "scaled-500-", "thumbs-legacy"] {
            std::fs::create_dir(parent.join(dir))?;
            let path = parent.join(dir).join(basename);
            std::fs::write(&path, &png)?;
            legacy.push(path);
        }
        images.delete(&admin, image.id).await?;
        assert!(!target.exists() && !thumb.exists() && !scaled.exists());
        assert!(legacy.iter().all(|path| !path.exists()));
        assert_eq!(std::fs::read(outside)?, png);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn restricted_image_reads_follow_page_view_while_editors_keep_their_own_scope() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("STORAGE_TYPE", "local_secure_restricted")])?;
        let root = tempfile::tempdir()?;
        let disks = MediaStorage::new(&config, root.path())?;
        let images = ImageService::new(&f.repo, &disks);
        let attachments = AttachmentService::new(&f.repo, &disks);
        let admin = f.repo.user_context(1).await?;
        let role = f.repo.create_role(&admin, &RoleInput {
            name: "Reader",
            permissions: &[Permission::PageViewAll, Permission::BookViewAll, Permission::AttachmentUpdateAll, Permission::PageUpdateAll],
            ..Default::default()
        }).await?;
        let reader = f.repo.create_user(&admin, &UserInput {
            name: "Reader",
            email: "media-reader@example.test",
            password: Some("example-password"),
            role_ids: &[role.id],
        }).await?;
        let reader = f.repo.user_context(reader.id).await?;
        let mut pages = Vec::new();
        for name in ["Visible Book", "Hidden Book"] {
            let book = f.repo.create_book(&admin, &ContainerInput {name, ..Default::default()}).await?;
            let page = f.repo.create_page(&admin, book.entity.key.id, None, &PageInput {
                name: Some(name), ..Default::default()
            }).await?.entity;
            pages.push((book.entity, page));
        }
        let [(visible_book, visible), (hidden_book, hidden)] = pages.as_slice() else {
            return Err("missing fixture pages".into());
        };
        let draft = f.repo.create_draft_page(&admin, visible_book.key.id, None).await?;
        let entities = f.table("entities");


        let png = Image::create(32, 24)?.to_png()?.into_bytes();
        let gallery = images.create(&admin, PageImageKind::Gallery, visible.key.id, "Visible image.png", png.clone()).await?;
        let hidden_gallery = images.create(&admin, PageImageKind::Gallery, hidden.key.id, "Hidden image.png", png.clone()).await?;
        let drawing = images.create(&admin, PageImageKind::Drawio, hidden.key.id, "Hidden drawing.png", png.clone()).await?;
        let draft_drawing = images.create(&admin, PageImageKind::Drawio, draft.entity.key.id, "Draft drawing.png", png.clone()).await?;
        let link = attachments.link(&admin, hidden.key.id, "Hidden link", "https://example.test/").await?;
        let draft_link = attachments.link(&admin, draft.entity.key.id, "Draft link", "https://example.test/").await?;
        sqlx::query(AssertSqlSafe(format!("UPDATE {entities} SET owned_by=? WHERE id=?")))
            .bind(reader.id()).bind(draft.entity.key.id).execute(&f.pool).await?;
        PermissionsUpdater::new(&f.repo).update_entity_permissions(&admin, hidden_book.key,
            &[EntityPermissionRule {role_id: role.id, ..Default::default()}], None).await?;
        PermissionsUpdater::new(&f.repo).update_entity_permissions(&admin, hidden.key,
            &[EntityPermissionRule {role_id: role.id, view: true, update: true, ..Default::default()}], None).await?;
        assert!(f.repo.visible_entity(&reader, hidden.key).await?.is_some());
        assert!(f.repo.visible_entity(&reader, hidden_book.key).await?.is_none());
        assert!(f.repo.visible_entity(&reader, draft.entity.key).await?.is_some());
        assert!(f.repo.visible_entity(&admin, draft.entity.key).await?.is_none());

        let data = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {data} SET html=? WHERE page_id IN (?,?)")))
            .bind(&gallery.url).bind(visible.key.id).bind(hidden.key.id).execute(&f.pool).await?;
        let usage = images.usage(&reader, &gallery).await?;
        assert_eq!(usage.iter().map(|page| page.key).collect::<Vec<_>>(), [visible.key]);

        let list = || GalleryFilter {page: 1, uploaded_to: None, filter_type: None, search: None};
        let (found, _) = images.list(&reader, PageImageKind::Gallery, list()).await?;
        assert_eq!(found.iter().map(|row| row.id).collect::<Vec<_>>(), [gallery.id]);
        assert!(images.list(&reader, PageImageKind::Drawio, list()).await?.0.is_empty());
        assert_eq!(images.list(&admin, PageImageKind::Drawio, list()).await?.0.len(), 2);
        for row in [&hidden_gallery, &drawing, &draft_drawing] {
            let (parent, name) = row.path.rsplit_once('/').ok_or("image path")?;
            for path in [row.path.clone(), format!("{parent}/thumbs-150-150/{name}")] {
                assert!(images.serve(Some(&reader), &path).await.is_ok());
                if row.id == draft_drawing.id {
                    assert!(matches!(images.serve(Some(&admin), &path).await, Err(DomainError::NotFound)));
                } else {
                    assert!(images.serve(Some(&admin), &path).await.is_ok());
                }
            }
        }
        for row in [&drawing, &draft_drawing] {
            assert!(matches!(images.drawing(&reader, row.id).await, Err(DomainError::NotFound)));
            assert_eq!(images.drawing(&admin, row.id).await?, png);
        }
        for row in [&link, &draft_link] {
            assert!(matches!(attachments.download(&reader, row.id).await, Err(DomainError::NotFound)));
            assert!(matches!(attachments.list(&reader, row.uploaded_to).await, Err(DomainError::NotFound)));
            assert!(matches!(attachments.editable(&reader, row.id).await, Err(DomainError::NotFound)));
            assert!(attachments.download(&admin, row.id).await.is_ok());
            assert_eq!(attachments.list(&admin, row.uploaded_to).await?.len(), 1);
            assert!(attachments.editable(&admin, row.id).await.is_ok());
        }

        let (parent, name) = gallery.path.rsplit_once('/').ok_or("image path")?;
        let exact = format!("{parent}/thumbs-150-150/{name}");
        let invalid = format!("{parent}/thumbs-other/{name}");
        let invalid_file = root.path().join("storage").join(invalid.trim_start_matches('/'));
        std::fs::create_dir_all(invalid_file.parent().ok_or("rendition parent")?)?;
        std::fs::write(invalid_file, &png)?;
        assert!(matches!(images.serve(Some(&reader), &invalid).await, Err(DomainError::NotFound)));
        assert!(images.serve(Some(&reader), &exact).await.is_ok());
        // A direct row takes precedence over the visible image's thumbnail relationship.
        PermissionsUpdater::new(&f.repo).update_entity_permissions(&admin, hidden.key,
            &[EntityPermissionRule {role_id: role.id, ..Default::default()}], None).await?;
        let table = f.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (path,type,uploaded_to,name,url) VALUES (?,'gallery',?,'Independent original',?)"
        ))).bind(exact.trim_start_matches('/')).bind(hidden.key.id).bind(&exact).execute(&f.pool).await?;
        assert!(matches!(images.serve(Some(&reader), &exact).await, Err(DomainError::NotFound)));
        assert!(images.serve(Some(&admin), &exact).await.is_ok());
        images.delete(&admin, gallery.id).await?;
        assert!(images.serve(Some(&admin), &exact).await.is_ok());
        Ok(())
    }).await
}

fn png_with_text_padding(min_bytes: usize) -> Result<Vec<u8>> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let base = Image::create(32, 24)?.to_png()?.into_bytes();
    let iend_offset = base.len().checked_sub(12).ok_or("png too short")?;
    let pad_len = min_bytes.saturating_sub(base.len());
    let mut chunk_data = Vec::with_capacity(6 + pad_len);
    chunk_data.extend_from_slice(b"pad\0");
    chunk_data.resize(4 + pad_len, b'A');
    let mut crc_input = Vec::with_capacity(4 + chunk_data.len());
    crc_input.extend_from_slice(b"tEXt");
    crc_input.extend_from_slice(&chunk_data);
    let mut out = Vec::with_capacity(base.len() + 12 + chunk_data.len());
    out.extend_from_slice(&base[..iend_offset]);
    out.extend_from_slice(&(chunk_data.len() as u32).to_be_bytes());
    out.extend_from_slice(&crc_input);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out.extend_from_slice(&base[iend_offset..]);
    Ok(out)
}

#[tokio::test]
async fn ambiguous_metadata_and_lowered_drawio_limit_behave_safely() -> Result {
    live(|f| async move {
        let high_limit = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("STORAGE_TYPE", "local_secure_restricted"),
            ("FILE_UPLOAD_SIZE_LIMIT", "2"),
        ])?;
        let low_limit = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("STORAGE_TYPE", "local_secure_restricted"),
            ("FILE_UPLOAD_SIZE_LIMIT", "1"),
        ])?;
        let root = tempfile::tempdir()?;
        let high_disks = MediaStorage::new(&high_limit, root.path())?;
        let low_disks = MediaStorage::new(&low_limit, root.path())?;
        let high_images = ImageService::new(&f.repo, &high_disks);
        let low_images = ImageService::new(&f.repo, &low_disks);
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Media Book",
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
                    name: Some("Media Page"),
                    ..Default::default()
                },
            )
            .await?
            .entity;
        let small_png = Image::create(2000, 1200)?.to_png()?.into_bytes();
        let big_drawing_png = png_with_text_padding(1_200_000)?;
        assert!(big_drawing_png.len() > 1024 * 1024);

        // Upload a >1 MiB drawing while limit=2 MiB, then verify base64 read & rebuild still work when limit drops to 1 MiB.
        let big_drawing = high_images
            .create(
                &admin,
                PageImageKind::Drawio,
                page.key.id,
                "Big drawing.png",
                big_drawing_png.clone(),
            )
            .await?;
        assert!(
            low_images
                .create(
                    &admin,
                    PageImageKind::Drawio,
                    page.key.id,
                    "Rejected drawing.png",
                    big_drawing_png.clone(),
                )
                .await
                .is_err()
        );
        assert_eq!(low_images.drawing(&admin, big_drawing.id).await?, big_drawing_png);
        low_images.rebuild(&admin, big_drawing.id).await?;

        // Duplicate DB rows for a draw.io path block drawing read, replace, and original file deletion.
        let table = f.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (path,type,uploaded_to,name,url) VALUES (?,'drawio',?,'Duplicate drawing',?)"
        )))
        .bind(&big_drawing.path)
        .bind(page.key.id)
        .bind(&big_drawing.url)
        .execute(&f.pool)
        .await?;
        assert!(matches!(
            low_images.drawing(&admin, big_drawing.id).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            low_images
                .replace(&admin, big_drawing.id, "Big drawing.png", small_png.clone())
                .await,
            Err(DomainError::NotFound)
        ));
        let drawing_file = root
            .path()
            .join("storage")
            .join(big_drawing.path.trim_start_matches('/'));
        low_images.delete(&admin, big_drawing.id).await?;
        assert!(
            drawing_file.exists(),
            "shared original file must remain when another row owns it"
        );

        // Duplicate DB rows on a thumbnail path do not fail gallery listing and are preserved during deletion
        // while unambiguous siblings and the original are still removed.
        let gallery = high_images
            .create(
                &admin,
                PageImageKind::Gallery,
                page.key.id,
                "Gallery.png",
                small_png,
            )
            .await?;
        let (parent, name) = gallery.path.rsplit_once('/').ok_or("gallery path")?;
        let thumb_rel = format!("{parent}/thumbs-150-150/{name}");
        let scaled_rel = format!("{parent}/scaled-1680-/{name}");
        let orig_file = root
            .path()
            .join("storage")
            .join(gallery.path.trim_start_matches('/'));
        let thumb_file = root
            .path()
            .join("storage")
            .join(thumb_rel.trim_start_matches('/'));
        let scaled_file = root
            .path()
            .join("storage")
            .join(scaled_rel.trim_start_matches('/'));
        assert!(orig_file.exists() && thumb_file.exists() && scaled_file.exists());
        for label in ["Ambiguous A", "Ambiguous B"] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (path,type,uploaded_to,name,url) VALUES (?,'gallery',?,?,?)"
            )))
            .bind(&thumb_rel)
            .bind(page.key.id)
            .bind(label)
            .bind(&thumb_rel)
            .execute(&f.pool)
            .await?;
        }
        let (listed, _) = high_images
            .list(
                &admin,
                PageImageKind::Gallery,
                GalleryFilter {
                    page: 1,
                    uploaded_to: None,
                    filter_type: None,
                    search: None,
                },
            )
            .await?;
        assert!(listed.iter().any(|row| row.id == gallery.id));
        high_images.delete(&admin, gallery.id).await?;
        assert!(
            thumb_file.exists(),
            "ambiguous sibling rendition must be preserved"
        );
        assert!(
            !scaled_file.exists(),
            "unambiguous rendition must still be removed"
        );
        assert!(!orig_file.exists(), "unambiguous original must still be removed");
        Ok(())
    })
    .await
}
