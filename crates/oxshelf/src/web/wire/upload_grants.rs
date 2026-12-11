//! Page authorization for OxWire's temporary upload protocol. OxWire still
//! owns the snapshot checksum, signed routes, ticket MAC and session binding.

use super::{BINDING, Failure, Result, WebRequest};
use crate::web::{forbidden, input::QueryParams};
use oxshelf_core::{DomainError, attachments::AttachmentService, permissions::Permission};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};
use subtle::ConstantTimeEq;

const MANAGER: &str = "ox-media-manager";

#[derive(Serialize, Deserialize)]
struct Grant {
    user_id: u32,
    // Older unbound records must still deserialize for expiry cleanup.
    session_scope: Option<[u8; 32]>,
    page_id: u64,
    component: String,
    instance: String,
    field: String,
    expires: u64,
}

fn unique<'a>(query: &'a QueryParams, key: &'a str) -> Result<&'a str> {
    let mut values = query.get_all(key);
    let value = values
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(forbidden)?;
    if values.next().is_some() {
        return Err(forbidden());
    }
    Ok(value)
}

fn field_permission(field: &str) -> Result<Permission> {
    match field {
        "image_upload" => Ok(Permission::ImageCreateAll),
        "attachment_upload" => Ok(Permission::AttachmentCreateAll),
        _ => Err(forbidden()),
    }
}

pub(super) fn authorize_preview(req: &WebRequest<'_>) -> Result<()> {
    require_field(req, unique(&req.query, "field")?)
}

fn require_field(req: &WebRequest<'_>, field: &str) -> Result<()> {
    if !req.member()?.has(field_permission(field)?) {
        return Err(forbidden());
    }
    Ok(())
}

pub(super) async fn authorize_page(req: &WebRequest<'_>, page: u64) -> Result<()> {
    let actor = req.member()?;
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    match service.can_edit_page(actor, page).await {
        Ok(true) => Ok(()),
        Ok(false) | Err(DomainError::NotFound | DomainError::Forbidden) => Err(forbidden()),
        Err(error) => Err(error.into()),
    }
}

fn now() -> u64 {
    u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp()).unwrap_or_default()
}

fn key(ticket: &str) -> String {
    format!("{}.json", hex::encode(Sha256::digest(ticket.as_bytes())))
}

fn session_scope(req: &WebRequest<'_>) -> Result<[u8; 32]> {
    let binding = req
        .session
        .wire
        .get(BINDING)
        .and_then(Value::as_str)
        .ok_or_else(forbidden)?;
    let mut hash = Sha256::new();
    for field in [binding, req.session.csrf.as_str()] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    Ok(hash.finalize().into())
}

pub(in crate::web) async fn authorize_ingress(req: &WebRequest<'_>) -> Result<()> {
    let actor = req.member()?;
    let component = unique(&req.query, "component")?;
    let instance = unique(&req.query, "instance")?;
    let field = unique(&req.query, "field")?;
    let ticket = unique(&req.query, "ticket")?;
    if component != MANAGER {
        return Err(forbidden());
    }
    require_field(req, field)?;
    let path = req
        .app
        .root
        .join("storage/framework/oxwire-tmp/.grants")
        .join(key(ticket));
    let bytes = tokio::fs::read(path).await.map_err(|_| forbidden())?;
    let grant: Grant = serde_json::from_slice(&bytes).map_err(|_| forbidden())?;
    let incoming = session_scope(req)?;
    if !grant
        .session_scope
        .is_some_and(|scope| bool::from(scope.ct_eq(&incoming)))
        || grant.expires <= now()
        || grant.user_id != actor.id()
        || grant.component != component
        || grant.instance != instance
        || grant.field != field
    {
        return Err(forbidden());
    }
    authorize_page(req, grant.page_id).await
}

fn manager_page(snapshot: &oxwire::VerifiedSnapshot) -> Result<u64> {
    if snapshot.memo().name != MANAGER || snapshot.memo().id.is_empty() {
        return Err(forbidden());
    }
    snapshot
        .encoded_data()
        .get("page_id")
        .and_then(Value::as_u64)
        .filter(|id| *id != 0)
        .ok_or_else(forbidden)
}

// Preserve OxWire's own errors and abuse limits for malformed or forged
// envelopes. Only verified snapshots can reach the database authorization.
pub(super) async fn preflight(req: &WebRequest<'_>, body: &[u8]) -> Result<(bool, Vec<u64>)> {
    let Ok(input) = oxwire::UpdateRequest::parse(body, &oxwire::Limits::default()) else {
        return Ok((false, Vec::new()));
    };
    let keys = oxwire::SnapshotKeys::new(&req.app.wire_key, &[]).map_err(|_| Failure::Internal)?;
    let Ok(snapshots) = input
        .components
        .iter()
        .map(|component| keys.verify(&component.snapshot))
        .collect::<std::result::Result<Vec<_>, _>>()
    else {
        return Ok((false, Vec::new()));
    };
    let mut start = false;
    let mut pages = Vec::new();
    for (component, snapshot) in input.components.iter().zip(&snapshots) {
        if snapshot.memo().name == MANAGER {
            let page = manager_page(snapshot)?;
            if !pages.contains(&page) {
                authorize_page(req, page).await?;
                pages.push(page);
            }
        }
        for call in &component.calls {
            if !call.method.starts_with('_') || !call.method.to_ascii_lowercase().contains("upload") {
                continue;
            }
            if snapshot.memo().name != MANAGER {
                return Err(forbidden());
            }
            let oxwire::CallParams::Positional(params) = &call.params else {
                return Err(forbidden());
            };
            let field = params.first().and_then(Value::as_str).ok_or_else(forbidden)?;
            require_field(req, field)?;
            start |= call.method == "_startUpload";
        }
    }
    Ok((start, pages))
}

pub(super) async fn persist(req: &WebRequest<'_>, body: &[u8]) -> Result<()> {
    let user_id = req.member()?.id();
    let value: Value = serde_json::from_slice(body).map_err(|_| Failure::Internal)?;
    let keys = oxwire::SnapshotKeys::new(&req.app.wire_key, &[]).map_err(|_| Failure::Internal)?;
    let mut grants = Vec::new();
    for component in value["components"].as_array().ok_or(Failure::Internal)? {
        for event in component["effects"]["dispatches"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if event["name"] != "upload:generatedSignedUrl" {
                continue;
            }
            let signed = component["snapshot"].as_str().ok_or(Failure::Internal)?;
            let snapshot = keys.verify(signed).map_err(|_| Failure::Internal)?;
            let page_id = manager_page(&snapshot)?;
            let url = event["params"]["url"].as_str().ok_or(Failure::Internal)?;
            let url = url::Url::parse(url).map_err(|_| Failure::Internal)?;
            if url.path() != req.app.location(super::UPLOAD) {
                return Err(Failure::Internal);
            }
            let query = QueryParams::parse(url.query().unwrap_or_default().as_bytes())?;
            let component = unique(&query, "component")?;
            let instance = unique(&query, "instance")?;
            let field = unique(&query, "field")?;
            if component != MANAGER || snapshot.memo().id != instance || event["params"]["name"] != field {
                return Err(Failure::Internal);
            }
            require_field(req, field)?;
            authorize_page(req, page_id).await?;
            let expires = unique(&query, "expires")?
                .parse::<u64>()
                .map_err(|_| Failure::Internal)?;
            let ticket = unique(&query, "ticket")?;
            grants.push((
                key(ticket),
                Grant {
                    user_id,
                    session_scope: Some(session_scope(req)?),
                    page_id,
                    component: component.into(),
                    instance: instance.into(),
                    field: field.into(),
                    expires,
                },
            ));
        }
    }
    if grants.is_empty() {
        return Ok(());
    }
    let directory = req.app.root.join("storage/framework/oxwire-tmp/.grants");
    tokio::task::spawn_blocking(move || write_grants(&directory, grants))
        .await
        .map_err(|_| Failure::Internal)?
        .map_err(|error| {
            log::warn!("Failed to persist OxWire upload authorization: {error}");
            Failure::Internal
        })
}

fn write_grants(directory: &Path, grants: Vec<(String, Grant)>) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(directory) {
        Ok(()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                && directory.symlink_metadata()?.is_dir() => {}
        Err(error) => return Err(error),
    }
    for entry in std::fs::read_dir(directory)?.flatten().take(256) {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Grant>(&bytes).ok())
                .is_some_and(|grant| grant.expires <= now())
        {
            let _ = std::fs::remove_file(path);
        }
    }
    for (name, grant) in grants {
        // tempfile creates the file privately (0600 on Unix) before the rename.
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(&serde_json::to_vec(&grant)?)?;
        file.persist(directory.join(name))?;
    }
    Ok(())
}
