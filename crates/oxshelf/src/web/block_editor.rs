use super::{Failure, Result, WebRequest, forbidden, missing, wiki};
use axum::{
    Json,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use oxshelf_core::{
    DomainError,
    collaboration::{Tag, TagRepo},
    doc::{PageDocDraftInput, PageDocEditorState, PageDocPublishInput, PageDocPublished},
    models::Entity,
    permissions::Permission,
    revisions::PageInput,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn allowed(segments: &[&str]) -> Option<&'static str> {
    match segments {
        ["ajax", "pages", _, "doc" | "attachments"]
        | ["ajax", "editor", "wikilinks" | "mentions" | "templates"]
        | ["ajax", "editor", "templates", _] => Some("GET, HEAD"),
        ["ajax", "pages", _, "doc-draft"] => Some("POST, DELETE"),
        ["ajax", "pages", _, "doc-draft-rebase"] => Some("POST"),
        ["ajax", "pages", _, "doc-publish"] => Some("POST"),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    expected_revision_count: u32,
    expected_draft_generation: u64,
    name: Option<String>,
    doc: Option<Value>,
    markdown: Option<String>,
    tags: Option<Vec<Tag>>,
    template: Option<bool>,
    summary: Option<String>,
    #[serde(default)]
    switch_to_markdown: bool,
    #[serde(default)]
    confirm_conversion_loss: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Discard {
    expected_draft_generation: u64,
    #[serde(default)]
    unpublished: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rebase {
    expected_revision_count: u32,
    expected_draft_generation: u64,
}

fn body<T: serde::de::DeserializeOwned>(req: &WebRequest<'_>) -> Result<T> {
    let source = req
        .editor_body
        .as_ref()
        .ok_or(Failure::Invalid("JSON body required"))?;
    serde_json::from_slice(source).map_err(|_| Failure::Invalid("Invalid editor request"))
}

fn response(status: StatusCode, data: Value) -> Response {
    (status, Json(data)).into_response()
}

fn warnings(page: &PageDocEditorState) -> Vec<&str> {
    page.conversion_warnings.iter().map(|w| w.message()).collect()
}

fn updated(req: &WebRequest<'_>, entity: &Entity) -> String {
    wiki::v2_relative_time(entity, &jiff::ZonedDateTime::now(), &req.ctx.locale)
}

fn preserves_html_source(req: &WebRequest<'_>, page: &PageDocEditorState) -> bool {
    page.html_source
        || (page.raw_html.is_some()
            && matches!(
                wiki::editor(req, &page.editor, None).1,
                Some("markdown-clean" | "markdown-stable")
            ))
}

async fn state(req: &WebRequest<'_>, id: u64, page: &PageDocEditorState) -> Result<Value> {
    let link = req
        .app
        .repo
        .resolve_link(req.actor()?, id)
        .await?
        .ok_or_else(missing)?;
    let path = wiki::url(&link.page.entity, &link.book_slug, link.page.draft);
    let edit_path = if link.page.draft {
        path.clone()
    } else {
        format!("{path}/edit")
    };
    let (_, variant) = wiki::editor(req, &page.editor, None);
    let markdown = if let (Some(variant @ ("markdown-clean" | "markdown-stable")), Some(html)) =
        (variant, page.raw_html.as_deref())
    {
        if variant == "markdown-stable" {
            html.to_owned()
        } else {
            oxshelf_core::markdown::html_to_markdown(html)?
        }
    } else if page.editor == "markdown" || !page.raw_markdown.is_empty() {
        page.raw_markdown.clone()
    } else {
        oxshelf_core::doc::render_markdown(&page.doc)?
    };
    let actor = req.member()?;
    let tags = TagRepo::new(&req.app.repo)
        .for_entity(actor, link.page.entity.key)
        .await?;
    let stale_sources = if page.stale_draft.is_some() {
        req.app.repo.load_stale_draft_sources(actor, id).await?
    } else {
        None
    };
    let stale_draft = page.stale_draft.as_ref().map(|stale| {
        json!({
            "title": stale.title,
            "doc": stale.doc.as_json(),
            "raw_markdown": stale_sources.as_ref().and_then(|(md, _)| md.as_deref()),
            "raw_html": stale_sources.as_ref().and_then(|(_, html)| html.as_deref()),
            "base_revision_count": stale.base_revision_count,
            "draft_generation": stale.draft_generation,
            "lossless": stale.lossless,
            "conversion_warnings": stale.conversion_warnings.iter().map(|w| w.message()).collect::<Vec<_>>(),
        })
    });
    Ok(json!({
        "page_id": id,
        "editor_variant": variant,
        "tags": tags,
        "template": link.page.template,
        "can_manage_templates": actor.has(Permission::TemplatesManage),
        "name": page.title,
        "editor": page.editor,
        "doc": page.doc.as_json(),
        "revision_count": page.revision_count,
        "draft_generation": page.draft_generation,
        "has_private_draft": page.has_draft,
        "private_draft_stale": page.stale_draft.is_some(),
        "stale_draft": stale_draft,
        "conversion_warnings": warnings(page),
        "lossless": page.lossless,
        "raw_markdown": markdown,
        "draft": link.page.draft,
        "published_markdown": (page.editor == "markdown").then_some(&page.published_markdown),
        "draft_mode": if page.block_source { "blocks" } else { "markdown" },
        "draft_has_conversion_loss": page.draft_has_conversion_loss,
        "markdown_has_scene_loss": page.markdown_has_scene_loss,
        "draft_has_block_only_scene": page.draft_has_block_only_scene,
        "html_draft": preserves_html_source(req, page),
        "page_url": req.app.location(&path),
        "edit_url": req.app.location(&edit_path),
        "updated_relative": updated(req, &link.page.entity)
    }))
}

async fn conflict(req: &WebRequest<'_>, id: u64, error: DomainError) -> Result<Response> {
    if let DomainError::ConversionLossConfirmationRequired(warnings) = error {
        return Ok(response(
            StatusCode::CONFLICT,
            json!({
                "code": "conversion_loss_confirmation_required",
                "warnings": warnings
            }),
        ));
    }
    let (code, revision, generation) = match error {
        DomainError::RevisionConflict { actual, .. } => ("revision_conflict", Some(actual), None),
        DomainError::DraftGenerationConflict { actual, .. } => {
            ("draft_generation_conflict", None, Some(actual))
        }
        DomainError::StaleDraftConflict {
            current_revision,
            draft_generation,
            ..
        } => (
            "stale_draft_conflict",
            Some(current_revision),
            Some(draft_generation),
        ),
        other => return Err(other.into()),
    };
    let latest = req.app.repo.load_page_doc_for_edit(req.member()?, id).await?;
    Ok(response(
        StatusCode::CONFLICT,
        json!({
            "code": code, "error": error.to_string(),
            "revision_count": revision.unwrap_or(latest.revision_count),
            "draft_generation": generation.unwrap_or(latest.draft_generation)
        }),
    ))
}

async fn edit(req: &WebRequest<'_>, id: u64, publish: bool) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.member()?;
    let current = repo.load_page_doc_for_edit(actor, id).await?;
    let edit: Edit = body(req)?;
    if publish
        && edit
            .summary
            .as_ref()
            .is_some_and(|summary| summary.chars().count() > 191)
    {
        return Ok(response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "code": "validation_error",
                "error": "Revision summary must be at most 191 characters",
            }),
        ));
    }
    if !publish && (edit.tags.is_some() || edit.template.is_some() || edit.summary.is_some()) {
        return Err(Failure::Invalid("Page metadata is only saved on publish"));
    }
    let revision = edit.expected_revision_count;
    let generation = edit.expected_draft_generation;
    if edit.doc.is_some() && edit.markdown.is_some() {
        return Err(Failure::Invalid("Supply at most one of doc or markdown"));
    }
    let published = if edit.doc.is_none() && edit.markdown.is_none() {
        if let Some(stale) = &current.stale_draft {
            return conflict(
                req,
                id,
                DomainError::StaleDraftConflict {
                    base_revision: stale.base_revision_count,
                    current_revision: current.revision_count,
                    draft_generation: current.draft_generation,
                },
            )
            .await;
        }
        if current.revision_count != revision {
            return conflict(
                req,
                id,
                DomainError::RevisionConflict {
                    expected: revision,
                    actual: current.revision_count,
                    updated_at: None,
                },
            )
            .await;
        }
        if current.draft_generation != generation {
            return conflict(
                req,
                id,
                DomainError::DraftGenerationConflict {
                    expected: generation,
                    actual: current.draft_generation,
                },
            )
            .await;
        }
        if current.raw_html.is_none() {
            return Err(Failure::Invalid("Supply exactly one of doc or markdown"));
        }
        if publish {
            if !edit.confirm_conversion_loss && current.markdown_has_scene_loss {
                let mut list: Vec<String> = warnings(&current).into_iter().map(str::to_owned).collect();
                let scene_warning = "Publishing Markdown source will discard embedded drawing scene data.";
                if !list.iter().any(|w| w == scene_warning) {
                    list.push(scene_warning.into());
                }
                return Ok(response(
                    StatusCode::CONFLICT,
                    json!({
                        "code": "conversion_loss_confirmation_required",
                        "warnings": list
                    }),
                ));
            }
            let input = PageInput {
                name: edit.name.as_deref(),
                expected_revision_count: Some(revision),
                tags: edit.tags,
                template: edit.template,
                summary: edit.summary.as_deref(),
                ..Default::default()
            };
            repo.publish_html_doc_draft(actor, id, &input, generation).await
        } else {
            let name = edit
                .name
                .as_deref()
                .ok_or(Failure::Invalid("Supply doc, markdown, or name"))?;
            return match repo
                .save_doc_draft_title(actor, id, name, revision, generation)
                .await
            {
                Ok(saved_generation) => {
                    let saved = repo.load_page_doc_for_edit(actor, id).await?;
                    Ok(Json(json!({
                        "revision_count": revision,
                        "draft_generation": saved_generation,
                        "conversion_warnings": warnings(&saved),
                        "lossless": saved.lossless,
                        "draft_has_conversion_loss": saved.draft_has_conversion_loss,
                        "markdown_has_scene_loss": saved.markdown_has_scene_loss,
                        "draft_has_block_only_scene": saved.draft_has_block_only_scene,
                        "html_draft": preserves_html_source(req, &saved)
                    }))
                    .into_response())
                }
                Err(error) => conflict(req, id, error).await,
            };
        }
    } else if let Some(doc) = edit.doc {
        if let Err(error) = oxshelf_core::doc::validate(&doc) {
            return Ok(response(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "code": "validation_error", "error": error.reason(), "path": error.path()
                }),
            ));
        }
        if publish {
            // The inspected conversion source must match both tokens. A
            // caller supplying a future token cannot bypass this check.
            if let Some(stale) = &current.stale_draft {
                return conflict(
                    req,
                    id,
                    DomainError::StaleDraftConflict {
                        base_revision: stale.base_revision_count,
                        current_revision: current.revision_count,
                        draft_generation: current.draft_generation,
                    },
                )
                .await;
            }
            if current.revision_count != revision {
                return conflict(
                    req,
                    id,
                    DomainError::RevisionConflict {
                        expected: revision,
                        actual: current.revision_count,
                        updated_at: None,
                    },
                )
                .await;
            }
            if current.draft_generation != generation {
                return conflict(
                    req,
                    id,
                    DomainError::DraftGenerationConflict {
                        expected: generation,
                        actual: current.draft_generation,
                    },
                )
                .await;
            }
            if !edit.confirm_conversion_loss && !current.lossless {
                return Ok(response(
                    StatusCode::CONFLICT,
                    json!({
                        "code": "conversion_loss_confirmation_required", "warnings": warnings(&current)
                    }),
                ));
            }
            let mut input = PageDocPublishInput::new(doc, revision, generation);
            input.name = edit.name;
            input.tags = edit.tags;
            input.template = edit.template;
            input.summary = edit.summary;
            repo.publish_page_doc(actor, id, &input).await
        } else {
            let revision = i32::try_from(revision).map_err(|_| Failure::Invalid("Invalid revision count"))?;
            let mut input = PageDocDraftInput::new(doc, revision, generation);
            input.name = edit.name;
            return match repo.save_page_doc_draft(actor, id, &input).await {
                Ok(saved) => {
                    let state = repo.load_page_doc_for_edit(actor, id).await?;
                    Ok(Json(json!({
                        "revision_count": saved.revision_count,
                        "draft_generation": saved.draft_generation,
                        "conversion_warnings": warnings(&state),
                        "lossless": state.lossless,
                        "draft_has_conversion_loss": state.draft_has_conversion_loss,
                        "markdown_has_scene_loss": state.markdown_has_scene_loss,
                        "draft_has_block_only_scene": state.draft_has_block_only_scene,
                        "html_draft": preserves_html_source(req, &state)
                    }))
                    .into_response())
                }
                Err(error) => conflict(req, id, error).await,
            };
        }
    } else {
        let input = PageInput {
            name: edit.name.as_deref(),
            markdown: edit.markdown.as_deref(),
            editor: edit.switch_to_markdown.then_some("markdown"),
            html: Some(""),
            expected_revision_count: Some(revision),
            tags: edit.tags,
            template: edit.template,
            summary: edit.summary.as_deref(),
        };
        if publish {
            if let Some(stale) = &current.stale_draft {
                return conflict(
                    req,
                    id,
                    DomainError::StaleDraftConflict {
                        base_revision: stale.base_revision_count,
                        current_revision: current.revision_count,
                        draft_generation: current.draft_generation,
                    },
                )
                .await;
            }
            if current.revision_count != revision {
                return conflict(
                    req,
                    id,
                    DomainError::RevisionConflict {
                        expected: revision,
                        actual: current.revision_count,
                        updated_at: None,
                    },
                )
                .await;
            }
            if current.draft_generation != generation {
                return conflict(
                    req,
                    id,
                    DomainError::DraftGenerationConflict {
                        expected: generation,
                        actual: current.draft_generation,
                    },
                )
                .await;
            }
            let submitted_md = edit.markdown.as_deref().unwrap_or_default();
            let discards_scene = current.markdown_has_scene_loss
                && (current.draft_has_block_only_scene || submitted_md != current.published_markdown);
            let switches_lossy_source =
                edit.switch_to_markdown && current.editor != "markdown" && !current.lossless;
            if !edit.confirm_conversion_loss
                && (current.draft_has_conversion_loss || discards_scene || switches_lossy_source)
            {
                let mut list: Vec<String> = warnings(&current).into_iter().map(str::to_owned).collect();
                let scene_warning = "Publishing Markdown source will discard embedded drawing scene data.";
                if discards_scene && !list.iter().any(|w| w == scene_warning) {
                    list.push(scene_warning.into());
                }
                return Ok(response(
                    StatusCode::CONFLICT,
                    json!({
                        "code": "conversion_loss_confirmation_required", "warnings": list
                    }),
                ));
            }
            repo.publish_markdown_doc(actor, id, &input, generation).await
        } else {
            return match repo
                .save_markdown_doc_draft(actor, id, &input, generation, edit.confirm_conversion_loss)
                .await
            {
                Ok(saved_generation) => {
                    let saved = repo.load_page_doc_for_edit(actor, id).await?;
                    Ok(Json(json!({
                        "revision_count": revision,
                        "draft_generation": saved_generation,
                        "conversion_warnings": warnings(&saved),
                        "lossless": saved.lossless,
                        "draft_has_conversion_loss": saved.draft_has_conversion_loss,
                        "markdown_has_scene_loss": saved.markdown_has_scene_loss,
                        "draft_has_block_only_scene": saved.draft_has_block_only_scene,
                        "html_draft": preserves_html_source(req, &saved)
                    }))
                    .into_response())
                }
                Err(error) => conflict(req, id, error).await,
            };
        }
    };
    let PageDocPublished {
        page,
        draft_generation,
    } = match published {
        Ok(page) => page,
        Err(error) => return conflict(req, id, error).await,
    };
    let data = wiki::rendered_page_data(req, &page).await?;
    let (html, headings) = wiki::v2_prose(req, &page, &data).await?;
    let url = wiki::canonical(req, &page.entity).await?;
    let (author_name, author_initials, author_hue, author_avatar) =
        wiki::v2_author_info(req, &page.entity).await?;
    let backlinks = wiki::v2_backlinks(req, page.entity.key).await?;
    let tags = wiki::v2_tag_badges(req, data.get("tags"));
    Ok(Json(json!({
        "html": html, "name": page.entity.name, "headings": headings, "backlinks": backlinks, "tags": tags,
        "revision_count": page.revision_count, "draft_generation": draft_generation,
        "updated_relative": updated(req, &page.entity), "page_url": req.app.location(&url), "draft": false,
        "author_name": author_name, "author_initials": author_initials,
        "author_hue": author_hue, "author_avatar": author_avatar
    }))
    .into_response())
}

pub(super) async fn dispatch(req: &WebRequest<'_>, segments: &[&str]) -> Result<Response> {
    if let ["ajax", "pages", id, "attachments"] = segments {
        let page = wiki::bounded_list_page(req.query.text("page"));
        let (attachments, has_more) = wiki::reader_attachments(req, wiki::number(id)?, page).await?;
        return Ok(
            Json(json!({"attachments": attachments, "page": page, "has_more": has_more})).into_response(),
        );
    }
    let actor = req.member()?;
    let repo = &req.app.repo;
    match segments {
        ["ajax", "pages", id, action] => {
            let id = wiki::number(id)?;
            match (*action, &req.method) {
                ("doc", _) => {
                    let page = repo.load_page_doc_for_edit(actor, id).await?;
                    Ok(Json(state(req, id, &page).await?).into_response())
                }
                ("doc-draft", &Method::DELETE) => {
                    let input: Discard = body(req)?;
                    if input.unpublished {
                        let outcome = oxshelf_core::trash::TrashCan::new(repo)
                            .discard_unpublished(actor, id, input.expected_draft_generation)
                            .await;
                        return match outcome {
                            Ok(_) => Ok(Json(json!({"discarded": true})).into_response()),
                            Err(error) => conflict(req, id, error).await,
                        };
                    }
                    match repo
                        .discard_page_doc_draft(actor, id, input.expected_draft_generation)
                        .await
                    {
                        Ok(discarded) => {
                            let page = repo.load_page_doc_for_edit(actor, id).await?;
                            Ok(Json(json!({
                                "discarded": discarded, "draft_generation": page.draft_generation,
                                "page": state(req, id, &page).await?
                            }))
                            .into_response())
                        }
                        Err(error) => conflict(req, id, error).await,
                    }
                }
                ("doc-draft-rebase", &Method::POST) => {
                    let input: Rebase = body(req)?;
                    match repo
                        .rebase_stale_page_doc_draft(
                            actor,
                            id,
                            input.expected_revision_count,
                            input.expected_draft_generation,
                        )
                        .await
                    {
                        Ok(draft_generation) => {
                            let page = repo.load_page_doc_for_edit(actor, id).await?;
                            Ok(Json(json!({
                                "rebased": true,
                                "draft_generation": draft_generation,
                                "page": state(req, id, &page).await?
                            }))
                            .into_response())
                        }
                        Err(error) => conflict(req, id, error).await,
                    }
                }
                _ => edit(req, id, *action == "doc-publish").await,
            }
        }
        ["ajax", "editor", "templates"] => {
            let page = wiki::bounded_list_page(req.query.text("page"));
            let limit = wiki::READER_PAGE_SIZE;
            let (rows, total) = repo
                .editor_templates(actor, req.query.text("search").trim(), page, limit)
                .await?;
            let templates: Vec<_> = rows
                .into_iter()
                .map(|row| json!({"id": row.key.id, "name": row.name}))
                .collect();
            let has_more = u64::from(page) * u64::from(limit) < total;
            Ok(
                Json(json!({"templates": templates, "page": page, "has_more": has_more, "total": total}))
                    .into_response(),
            )
        }
        ["ajax", "editor", "templates", id] => {
            let (native, projection) = repo
                .editor_template_content(actor, wiki::number(id)?, req.query.text("mode") == "markdown")
                .await?;
            if let Some(markdown) = native {
                return Ok(
                    Json(json!({"markdown": markdown, "conversion_warnings": [], "lossless": true}))
                        .into_response(),
                );
            }
            let projection = projection.ok_or(Failure::Internal)?;
            let warnings: Vec<_> = projection
                .warnings
                .iter()
                .map(|warning| warning.message())
                .collect();
            if projection.rejected {
                return Ok(response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "code": "validation_error",
                        "error": "Template source could not be converted within editor limits",
                        "conversion_warnings": warnings,
                        "lossless": false,
                    }),
                ));
            }
            Ok(Json(json!({
                "doc": projection.doc.as_json(),
                "markdown": oxshelf_core::doc::render_markdown(&projection.doc)?,
                "conversion_warnings": warnings,
                "lossless": projection.lossless,
            }))
            .into_response())
        }
        ["ajax", "editor", kind] => {
            let query = req.query.text("q").trim();
            if query.len() > 512 {
                return Err(Failure::Invalid("Search query too long"));
            }
            if *kind == "mentions" {
                let items = repo
                    .editor_mention_candidates(actor, query)
                    .await?
                    .into_iter()
                    .filter_map(|user| {
                        let candidate = json!({
                            "type": "doc",
                            "content": [{
                                "type": "paragraph",
                                "content": [{"type": "mention", "attrs": {"userId": user.id, "label": &user.name}}]
                            }]
                        });
                        oxshelf_core::doc::validate(&candidate)
                            .ok()
                            .map(|_| json!({"id": user.id, "name": user.name}))
                    })
                    .collect::<Vec<_>>();
                return Ok(Json(json!({"items":items})).into_response());
            }
            let items = repo
                .editor_wikilink_candidates(actor, query)
                .await?
                .into_iter()
                .filter_map(|(id, name, slug, book_name, book_slug)| {
                    let target = format!("{book_slug}/{name}");
                    let candidate = json!({
                        "type": "doc",
                        "content": [{
                            "type": "paragraph",
                            "content": [{"type": "wikilink", "attrs": {"target": &target}}]
                        }]
                    });
                    if oxshelf_core::doc::validate(&candidate).is_err() {
                        return None;
                    }
                    let probe = format!("[[{target}]]");
                    let links = oxshelf_core::knowledge_graph::parse_wikilinks(&probe);
                    if !links
                        .first()
                        .is_some_and(|link| link.raw_target() == target && link.heading().is_none())
                    {
                        return None;
                    }
                    Some(json!({
                        "id": id, "name": name, "book_name": book_name, "target": target,
                        "url": req.app.location(&format!("/books/{book_slug}/page/{slug}"))
                    }))
                })
                .collect::<Vec<_>>();
            Ok(Json(json!({"items":items})).into_response())
        }
        _ => Err(forbidden()),
    }
}
