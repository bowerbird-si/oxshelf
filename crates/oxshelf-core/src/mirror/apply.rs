//! Plans a folder mirror and applies it under the shared domain lock.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use serde_json::json;
use sqlx::AssertSqlSafe;

use super::{
    hierarchy::{self, Kind},
    matching::Record,
    plan::{self, Action, Desired, EntityId, Entry, Field, Fields, Live, LiveEntity, Placement, Report},
    render::{self, BaseUrls},
    scan,
    store::{self, MirrorEntry, MirrorRow},
};
use crate::{
    DomainError, DomainResult,
    activity::ActivityEvent,
    auth::UserContext,
    db::{DbConn, query_as, query_scalar},
    entities::{ContainerPatch, ContainerWrite},
    hooks::EntityEvent,
    models::{Entity, EntityKey, EntityType},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    repository::Repository,
    revisions::PageInput,
    trash::TrashCan,
};

/// Controls identity, link rewriting, and application of a folder snapshot.
///
/// ```
/// use oxshelf_core::mirror::apply::Options;
/// let options = Options::default().with_dry_run(true).with_skip_oversized(true);
/// assert_eq!(options.id_key, "id");
/// assert!(options.dry_run);
/// assert!(options.skip_oversized);
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Options<'a> {
    /// Front matter key used for stable file identity.
    pub id_key: &'a str,
    /// Optional base URL for links to non-Markdown files.
    pub files_url: Option<&'a str>,
    /// Optional base URL for images, falling back to the file base.
    pub images_url: Option<&'a str>,
    /// Explicitly allow removal of items with direct permission rules.
    pub allow_restricted_removal: bool,
    /// Compute the plan without claiming the book or writing any content.
    pub dry_run: bool,
    /// Leave pages over the HTML sanitizer limits out of the run and report them.
    pub skip_oversized: bool,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            id_key: "id",
            files_url: None,
            images_url: None,
            allow_restricted_removal: false,
            dry_run: false,
            skip_oversized: false,
        }
    }
}

impl<'a> Options<'a> {
    /// Returns default mirror options.
    ///
    /// ```
    /// use oxshelf_core::mirror::apply::Options;
    /// let options = Options::new();
    /// assert_eq!(options.id_key, "id");
    /// assert!(!options.skip_oversized);
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the front matter key used for stable file identity.
    #[must_use]
    pub fn with_id_key(mut self, id_key: &'a str) -> Self {
        self.id_key = id_key;
        self
    }

    /// Sets the optional base URL for links to non-Markdown files.
    #[must_use]
    pub fn with_files_url(mut self, files_url: Option<&'a str>) -> Self {
        self.files_url = files_url;
        self
    }

    /// Sets the optional base URL for images, falling back to the file base.
    #[must_use]
    pub fn with_images_url(mut self, images_url: Option<&'a str>) -> Self {
        self.images_url = images_url;
        self
    }

    /// Explicitly allows removal of items with direct permission rules.
    #[must_use]
    pub fn with_allow_restricted_removal(mut self, allow: bool) -> Self {
        self.allow_restricted_removal = allow;
        self
    }

    /// Computes the plan without claiming the book or writing any content.
    #[must_use]
    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// Leaves pages over the HTML sanitizer limits out of the run instead of stopping it.
    #[must_use]
    pub fn with_skip_oversized(mut self, skip_oversized: bool) -> Self {
        self.skip_oversized = skip_oversized;
        self
    }
}

/// A mirror could not be planned or applied.
///
/// ```
/// use oxshelf_core::mirror::apply::Error;
/// assert!(Error::Usage("unknown book").is_usage());
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The invocation or target is invalid.
    #[error("{0}")]
    Usage(&'static str),
    /// The folder could not be scanned.
    #[error(transparent)]
    Scan(#[from] scan::ScanError),
    /// A source file could not be prepared.
    #[error(transparent)]
    Hierarchy(#[from] hierarchy::HierarchyError),
    /// Resolving the planned changes failed.
    #[error(transparent)]
    Plan(#[from] plan::PlanError),
    /// A link base was invalid.
    #[error(transparent)]
    LinkBase(render::RenderError),
    /// An authorized domain operation failed.
    #[error(transparent)]
    Domain(#[from] DomainError),
    /// The database could not complete the run.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl Error {
    /// Returns whether the command should exit with code 2.
    ///
    /// ```
    /// assert!(oxshelf_core::mirror::apply::Error::Usage("unknown book").is_usage());
    /// ```
    pub fn is_usage(&self) -> bool {
        matches!(
            self,
            Self::Usage(_) | Self::LinkBase(_) | Self::Scan(scan::ScanError::UnsupportedPlatform)
        )
    }
}

/// Mirrors the folder into an existing book identified by its slug.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> Result<(), oxshelf_core::mirror::apply::Error> {
/// use oxshelf_core::mirror::apply::{Options, run};
/// let report = run(repo, actor, "field-guide", std::path::Path::new("manual"), &Options::default()).await?;
/// println!("{report}");
/// # Ok(())
/// # }
/// ```
pub async fn run(
    repo: &Repository,
    actor: &UserContext,
    book_slug: &str,
    folder: &Path,
    options: &Options<'_>,
) -> Result<Report, Error> {
    run_before_apply(repo, actor, book_slug, folder, options, async { Ok(()) }).await
}

async fn run_before_apply(
    repo: &Repository,
    actor: &UserContext,
    book_slug: &str,
    folder: &Path,
    options: &Options<'_>,
    before_apply: impl Future<Output = Result<(), Error>>,
) -> Result<Report, Error> {
    if options.id_key.is_empty()
        || options.id_key.chars().count() > 191
        || options.id_key.chars().any(char::is_control)
    {
        return Err(Error::Usage("invalid --id-key"));
    }
    let bases = BaseUrls::new(options.files_url, options.images_url).map_err(Error::LinkBase)?;
    let observed = {
        // Read the claim and occupancy before or after a competing first run commits.
        let mut snapshot = repo.pool.begin_snapshot().await?;
        let actor = repo.user_context_on(&mut snapshot, actor.id()).await?;
        let state = load_state(repo, &mut snapshot, &actor, book_slug, options.id_key).await?;
        snapshot.commit().await?;
        state
    };
    let mut index = scan::scan(folder)?;
    let mut skip = SkipState::default();
    let (mut tree, mut problems) =
        prepare_tree(&mut index, options.id_key, options.skip_oversized, &mut skip);
    let root = repo
        .app_base_url
        .as_ref()
        .map_or("", |url| url.as_str().trim_end_matches('/'));
    let page_url = |id| format!("{root}/link/{id}");
    if !problems.is_empty() {
        // Still run phase-two link rewriting on valid files so one run lists
        // pages pushed over sanitizer limits by link rewriting too, treating
        // links to failed phase-one files as unresolved.
        let desired = Desired::new(&index, &tree, &bases);
        if let Err(plan::PlanError::Render(render_errors)) =
            plan::build_with_oversized(desired, &observed.live, true, &skip.oversized, |kind, id, _| {
                match kind {
                    Kind::Page => page_url(id),
                    Kind::Chapter => {
                        let slug = observed
                            .slugs
                            .get(&id)
                            .map_or_else(|| id.to_string(), Clone::clone);
                        format!("{root}/books/{}/chapter/{slug}", observed.book_slug)
                    }
                }
            })
        {
            problems.extend(
                render_errors
                    .into_iter()
                    .filter(|err| {
                        !options.skip_oversized
                            || oversized_from_render_error(err)
                                .is_none_or(|page| !index.markdown.contains_key(&page.path))
                    })
                    .map(hierarchy::Problem::Render),
            );
        }
        return Err(Error::Hierarchy(hierarchy::HierarchyError::new(problems)));
    }
    let mut initial = plan_converging(
        &mut index,
        &mut tree,
        options.id_key,
        &bases,
        root,
        &observed,
        options,
        &mut skip,
    )?;
    if options.dry_run {
        initial.describe_preview();
    }
    if options.dry_run || is_unchanged(&observed, &initial) {
        return Ok(initial.report);
    }

    before_apply.await?;
    let mut repo = repo.clone();
    repo.mirror_write = true;
    let mut last_state = Some(observed);
    let mut replan_needed = false;
    let mut min_entity_id: u64 = 0;
    loop {
        let mut tx = repo.begin_domain().await?;
        let actor = repo.user_context_on(&mut tx, actor.id()).await?;
        let current = load_state(&repo, &mut tx, &actor, book_slug, options.id_key).await?;
        let state_changed = last_state.as_ref().is_none_or(|prev| prev != &current);
        if state_changed {
            // A competing run mutated the book while we waited for the lock.
            // Restore any pages pruned against the stale snapshot and plan fresh.
            skip.restore_all(&mut index);
            min_entity_id = 0;
            let (next_tree, problems) =
                prepare_tree(&mut index, options.id_key, options.skip_oversized, &mut skip);
            if !problems.is_empty() {
                tx.rollback().await?;
                return Err(Error::Hierarchy(hierarchy::HierarchyError::new(problems)));
            }
            tree = next_tree;
        }
        let force_replan = std::mem::take(&mut replan_needed);
        if state_changed || force_replan {
            initial = plan_converging(
                &mut index,
                &mut tree,
                options.id_key,
                &bases,
                root,
                &current,
                options,
                &mut skip,
            )?;
            if is_unchanged(&current, &initial) {
                if options.skip_oversized && force_replan && !skip.excluded.is_empty() {
                    let next_id_hint = min_entity_id.saturating_add(1);
                    let empty_ids = HashMap::new();
                    let empty_slugs = HashMap::new();
                    let current_slugs = &current.slugs;
                    let current_book_slug = &current.book_slug;
                    let rescued = rescue_excluded_pages(
                        &mut skip,
                        &mut index,
                        &mut tree,
                        options.id_key,
                        &bases,
                        &current.live,
                        options.allow_restricted_removal,
                        |kind, id, item| {
                            staged_rescue_url(
                                root,
                                current_book_slug,
                                &empty_ids,
                                &empty_slugs,
                                current_slugs,
                                next_id_hint,
                                kind,
                                id,
                                item,
                            )
                        },
                    );
                    if !rescued.is_empty() {
                        tx.rollback().await?;
                        skip.last_rescued = rescued.into_iter().collect();
                        replan_needed = true;
                        continue;
                    }
                }
                tx.rollback().await?;
                return Ok(initial.report);
            }
        }
        last_state = Some(current.clone());
        if min_entity_id > 0 {
            // Keep entity IDs monotonic across rolled-back attempts on SQLite,
            // matching PostgreSQL and MySQL/MariaDB sequence behavior so a retry
            // cannot hand a target a shorter ID than the pass that overflowed.
            tx.advance_sqlite_entity_sequence(&repo.prefix, min_entity_id)
                .await?;
        }
        let MirrorState {
            book_slug,
            mirror,
            records,
            live,
            mut slugs,
        } = current;
        let book_id = live.book;
        let chapter_url = |slug| format!("{root}/books/{book_slug}/chapter/{slug}");
        let claimed = mirror.is_none();
        let mirror_id = match mirror {
            Some(claim) => claim.id,
            None => store::insert_mirror(&mut tx, &repo.prefix, book_id, options.id_key).await?,
        };
        let mut ids = HashMap::new();
        let mut activities = Vec::new();
        let mut attempt_max_id: u64 = 0;
        for entry in initial.entries.iter().filter(|e| e.record.kind == Kind::Chapter) {
            let id = stage_chapter(&repo, &mut tx, &actor, book_id, entry, &mut activities).await?;
            if entry.action == Action::Create {
                attempt_max_id = attempt_max_id.max(id);
            }
            let chapter = repo
                .lock_entity(&mut tx, EntityKey::new(id, EntityType::Chapter))
                .await?;
            ids.insert(entry.entity, id);
            slugs.insert(entry.entity, chapter.slug);
        }
        for entry in initial
            .entries
            .iter()
            .filter(|e| e.record.kind == Kind::Page && e.action == Action::Create)
        {
            let chapter = resolve_optional(entry.fields.placement.chapter, &ids)?;
            let parent = repo.lock_parent(&mut tx, book_id, chapter).await?;
            let access = PermissionApplicator::new(&repo, &actor);
            access.require(&mut tx, &parent, Permission::View).await?;
            access.require(&mut tx, &parent, Permission::PageCreate).await?;
            let id = repo
                .insert_page_draft_on(&mut tx, &actor, (book_id, chapter), ("", ""))
                .await?;
            attempt_max_id = attempt_max_id.max(id);
            ids.insert(entry.entity, id);
        }
        let desired = Desired::new(&index, &tree, &bases);
        let final_plan = match plan::build_with_oversized(
            desired,
            &live,
            options.allow_restricted_removal,
            &skip.oversized,
            |kind, id, _| match kind {
                Kind::Page => page_url(ids.get(&id).copied().map_or(id, EntityId::Existing)),
                Kind::Chapter => chapter_url(slugs.get(&id).map_or_else(|| id.to_string(), Clone::clone)),
            },
        ) {
            Ok(plan) => plan,
            Err(plan::PlanError::Render(render_errors)) if options.skip_oversized => {
                let (newly_oversized, fatal) = partition_render_errors(&index, render_errors);
                if !fatal.is_empty() {
                    return Err(Error::Plan(plan::PlanError::Render(fatal)));
                }
                tx.rollback().await?;
                min_entity_id = min_entity_id.max(attempt_max_id);
                let newly_removed = skip.skip_paths(&mut index, newly_oversized, false);
                if newly_removed.is_empty() {
                    return Err(Error::Plan(plan::PlanError::Render(fatal)));
                }
                if newly_removed.iter().any(|path| !skip.last_rescued.contains(path)) {
                    skip.rescue_blocked.clear();
                }
                for path in &newly_removed {
                    if skip.last_rescued.contains(path) {
                        skip.rescue_blocked.insert(path.clone());
                    }
                }
                skip.last_rescued.clear();
                let (next_tree, problems) = prepare_tree(&mut index, options.id_key, true, &mut skip);
                if !problems.is_empty() {
                    return Err(Error::Hierarchy(hierarchy::HierarchyError::new(problems)));
                }
                tree = next_tree;
                replan_needed = true;
                continue;
            }
            Err(error) => return Err(Error::Plan(error)),
        };
        if options.skip_oversized && !skip.excluded.is_empty() {
            // Reconsider non-phase-one exclusions against the real staged IDs and
            // slugs before committing (e.g. a page that overflowed alongside a now-
            // skipped link target fits once that link degrades to plain text).
            let staged_page_ids: HashMap<String, u64> = final_plan
                .entries
                .iter()
                .filter(|entry| entry.record.kind == Kind::Page)
                .filter_map(|entry| {
                    let real = match entry.entity {
                        EntityId::Existing(id) => id,
                        EntityId::New(_) => *ids.get(&entry.entity)?,
                    };
                    Some((entry.record.identity.clone(), real))
                })
                .collect();
            let staged_chapter_slugs: HashMap<String, String> = final_plan
                .entries
                .iter()
                .filter(|entry| entry.record.kind == Kind::Chapter)
                .filter_map(|entry| {
                    let slug = slugs.get(&entry.entity)?.clone();
                    Some((entry.record.identity.clone(), slug))
                })
                .collect();
            let next_id_hint = attempt_max_id.max(min_entity_id).saturating_add(1);
            let rescued = rescue_excluded_pages(
                &mut skip,
                &mut index,
                &mut tree,
                options.id_key,
                &bases,
                &live,
                options.allow_restricted_removal,
                |kind, id, item| {
                    staged_rescue_url(
                        root,
                        &book_slug,
                        &staged_page_ids,
                        &staged_chapter_slugs,
                        &slugs,
                        next_id_hint,
                        kind,
                        id,
                        item,
                    )
                },
            );
            if !rescued.is_empty() {
                tx.rollback().await?;
                min_entity_id = min_entity_id.max(attempt_max_id);
                skip.last_rescued = rescued.into_iter().collect();
                replan_needed = true;
                continue;
            }
        }
        let mut events = Vec::new();
        for entry in final_plan
            .entries
            .iter()
            .filter(|e| e.record.kind == Kind::Page && e.action != Action::Unchanged)
        {
            let key = entry_key(entry, &ids)?;
            let before = repo.lock_entity(&mut tx, key).await?;
            if entry.action != Action::Create {
                repo.require_page_hierarchy_on(&mut tx, &actor, key.id).await?;
                let access = PermissionApplicator::new(&repo, &actor);
                access.require(&mut tx, &before, Permission::View).await?;
                access.require(&mut tx, &before, Permission::Update).await?;
                let changes_container = has(entry, Field::Book) || has(entry, Field::Chapter);
                if changes_container || has(entry, Field::Parent) {
                    let descendants = repo.page_descendants_on(&mut tx, key.id).await?;
                    if !repo.can_reparent_all(&mut tx, &actor, &descendants).await? {
                        return Err(DomainError::Forbidden.into());
                    }
                }
                if changes_container {
                    access.require(&mut tx, &before, Permission::Delete).await?;
                    let parent = repo
                        .lock_parent(
                            &mut tx,
                            book_id,
                            resolve_optional(entry.fields.placement.chapter, &ids)?,
                        )
                        .await?;
                    access.require(&mut tx, &parent, Permission::View).await?;
                    access.require(&mut tx, &parent, Permission::PageCreate).await?;
                }
            }
            let summary = format!("Mirrored from {}", entry.record.source_path);
            if has(entry, Field::Name) || has(entry, Field::Html) {
                let input = PageInput {
                    name: Some(&entry.fields.name),
                    html: Some(&entry.fields.html),
                    markdown: Some(""),
                    editor: Some("wysiwyg"),
                    summary: Some(&summary),
                    ..Default::default()
                };
                let page = repo.page_on(&mut tx, key.id).await?;
                let activity = if entry.action == Action::Create {
                    repo.publish_on(
                        &mut tx,
                        &actor,
                        page,
                        &input,
                        Some(entry.fields.placement.priority),
                    )
                    .await?
                    .1
                } else {
                    repo.write_mirror_version(&mut tx, &actor, page, &input).await?
                };
                activities.push(activity);
            }
            events.push((entry, before));
        }
        // Clear old parent edges first so a tree rearrangement cannot form a temporary cycle.
        for (entry, row) in &events {
            if entry.action != Action::Create && has(entry, Field::Parent) {
                repo.reparent_page_on(&mut tx, row.key.id, None).await?;
            }
        }
        for (entry, row) in &events {
            let placement = &entry.fields.placement;
            let chapter = resolve_optional(placement.chapter, &ids)?;
            let parent = resolve_optional(placement.parent, &ids)?;
            if let Some(parent) = parent.filter(|_| has(entry, Field::Parent)) {
                repo.require_graph_page_on(&mut tx, &actor, parent).await?;
                let target = repo
                    .lock_entity(&mut tx, EntityKey::new(parent, EntityType::Page))
                    .await?;
                let access = PermissionApplicator::new(&repo, &actor);
                access.require(&mut tx, &target, Permission::View).await?;
                access.require(&mut tx, &target, Permission::Update).await?;
                repo.reparent_page_on(&mut tx, row.key.id, Some(parent)).await?;
            }
            if entry.action != Action::Create
                && (has(entry, Field::Book) || has(entry, Field::Chapter) || has(entry, Field::Priority))
            {
                let current = repo.lock_entity(&mut tx, row.key).await?;
                repo.move_row(
                    &mut tx,
                    &actor,
                    &current,
                    book_id,
                    chapter,
                    Some(placement.priority),
                )
                .await?;
            }
            if entry.action != Action::Create
                && (has(entry, Field::Book) || has(entry, Field::Chapter) || has(entry, Field::Parent))
            {
                JointPermissionBuilder::new(&repo)
                    .rebuild(&mut tx, Some(row.key), None)
                    .await?;
                activities.push(
                    repo.record_activity(&mut tx, actor.id(), "page_move", row.key, "")
                        .await?,
                );
            }
            if has(entry, Field::Tags) && (entry.action != Action::Create || !entry.fields.tags.is_empty()) {
                repo.save_entity_tags(&mut tx, row.key, Some(&entry.fields.tags))
                    .await?;
            }
            if has(entry, Field::Status) && (entry.action != Action::Create || entry.fields.status.is_some())
            {
                repo.write_page_status_on(&mut tx, &actor, row.key.id, entry.fields.status)
                    .await?;
            }
            if has(entry, Field::FrontMatter)
                && (entry.action != Action::Create || entry.fields.front_matter != json!({}))
            {
                repo.write_page_frontmatter_on(&mut tx, row.key.id, Some(&entry.fields.front_matter))
                    .await?;
            }
        }
        remove(
            &repo,
            &mut tx,
            &actor,
            mirror_id,
            &records,
            &final_plan,
            &mut activities,
        )
        .await?;
        let mut by_key: HashMap<_, _> = records.iter().map(|record| (record.entity, record)).collect();
        for entry in &final_plan.entries {
            let key = entry_key(entry, &ids)?;
            let record = MirrorEntry {
                mirror_id,
                identity_hash: store::identity_hash(&entry.record.identity),
                identity: entry.record.identity.clone(),
                entity: key,
                source_path: entry.record.source_path.clone(),
                source_url: entry.fields.source_url.clone(),
                source_hash: entry.record.source_hash.map(hex::encode),
            };
            match by_key.remove(&key) {
                Some(old) if old != &record => {
                    store::update_entry(&mut tx, &repo.prefix, &old.identity_hash, &record).await?
                }
                None => store::insert_entry(&mut tx, &repo.prefix, &record).await?,
                _ => {}
            }
        }
        for (entry, before) in &events {
            if entry.action == Action::Create {
                repo.emit_entity_event(&mut tx, EntityEvent::Published(before.key))
                    .await?;
            } else {
                if has(entry, Field::Book) || has(entry, Field::Chapter) || has(entry, Field::Parent) {
                    repo.emit_entity_event(&mut tx, EntityEvent::Moved(before))
                        .await?;
                }
                if has(entry, Field::Name) || has(entry, Field::Html) {
                    repo.emit_entity_event(&mut tx, EntityEvent::Updated(before))
                        .await?;
                }
            }
        }
        repo.commit_with_activities(tx, activities.iter()).await?;
        let mut report = final_plan.report;
        report.claimed = claimed;
        return Ok(report);
    }
}

fn oversized_from_render_error(error: &render::RenderError) -> Option<plan::OversizedPage> {
    match error {
        render::RenderError::TooLarge { path, bytes, nodes } => {
            Some(plan::OversizedPage::from_measured(path.clone(), *bytes, *nodes))
        }
        render::RenderError::HtmlLimit(path) => Some(plan::OversizedPage::from_html_limit(
            path.clone(),
            scan::MAX_HTML_BYTES,
        )),
        _ => None,
    }
}

fn partition_render_errors(
    index: &scan::FolderIndex,
    errors: Vec<render::RenderError>,
) -> (Vec<plan::OversizedPage>, Vec<render::RenderError>) {
    let mut newly_oversized = Vec::new();
    let mut fatal = Vec::new();
    for err in errors {
        if let Some(page) = oversized_from_render_error(&err)
            && index.markdown.contains_key(&page.path)
        {
            newly_oversized.push(page);
        } else {
            fatal.push(err);
        }
    }
    (newly_oversized, fatal)
}

#[derive(Default)]
struct SkipState {
    excluded: BTreeMap<String, scan::MarkdownFile>,
    phase1: BTreeSet<String>,
    oversized: BTreeMap<String, plan::OversizedPage>,
    rescue_blocked: BTreeSet<String>,
    last_rescued: BTreeSet<String>,
}

impl SkipState {
    fn skip_paths(
        &mut self,
        index: &mut scan::FolderIndex,
        pages: Vec<plan::OversizedPage>,
        phase1: bool,
    ) -> Vec<String> {
        let mut removed = Vec::new();
        for page in pages {
            if let Some(file) = index.markdown.remove(&page.path) {
                if phase1 {
                    self.phase1.insert(page.path.clone());
                }
                self.excluded.insert(page.path.clone(), file);
                index
                    .skipped
                    .insert(page.path.as_bytes().to_vec(), scan::SkipReason::Oversized);
                self.oversized.insert(page.path.clone(), page.clone());
                removed.push(page.path);
            }
        }
        removed
    }

    fn restore_all(&mut self, index: &mut scan::FolderIndex) {
        for (path, file) in std::mem::take(&mut self.excluded) {
            index.skipped.remove(path.as_bytes());
            index.markdown.insert(path, file);
        }
        self.phase1.clear();
        self.oversized.clear();
        self.rescue_blocked.clear();
        self.last_rescued.clear();
    }

    #[allow(clippy::too_many_arguments)]
    fn try_restore_one(
        &mut self,
        index: &mut scan::FolderIndex,
        id_key: &str,
        bases: &BaseUrls,
        live: &Live,
        allow_restricted_removal: bool,
        path: &str,
        url: impl Fn(Kind, EntityId, &hierarchy::Item) -> String,
    ) -> Option<(hierarchy::Tree, plan::Plan)> {
        let file = self.excluded.remove(path)?;
        let oversized = self.oversized.remove(path);
        index.skipped.remove(path.as_bytes());
        index.markdown.insert(path.to_owned(), file);
        let (next_tree, problems) = hierarchy::build_partial(index, id_key);
        if problems.is_empty() {
            let desired = Desired::new(index, &next_tree, bases);
            if let Ok(plan) =
                plan::build_with_oversized(desired, live, allow_restricted_removal, &self.oversized, url)
            {
                return Some((next_tree, plan));
            }
        }
        if let Some(file) = index.markdown.remove(path) {
            self.excluded.insert(path.to_owned(), file);
        }
        if let Some(page) = oversized {
            self.oversized.insert(path.to_owned(), page);
        }
        index
            .skipped
            .insert(path.as_bytes().to_vec(), scan::SkipReason::Oversized);
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn staged_rescue_url(
    root: &str,
    book_slug: &str,
    staged_page_ids: &HashMap<String, u64>,
    staged_chapter_slugs: &HashMap<String, String>,
    live_slugs: &HashMap<EntityId, String>,
    next_id_hint: u64,
    kind: Kind,
    id: EntityId,
    item: &hierarchy::Item,
) -> String {
    match kind {
        Kind::Page => match staged_page_ids.get(&item.identity).copied() {
            Some(real) => format!("{root}/link/{real}"),
            None => match id {
                EntityId::Existing(_) => format!("{root}/link/{id}"),
                EntityId::New(_) => format!("{root}/link/{next_id_hint}"),
            },
        },
        Kind::Chapter => match staged_chapter_slugs.get(&item.identity) {
            Some(slug) => format!("{root}/books/{book_slug}/chapter/{slug}"),
            None => match id {
                EntityId::Existing(_) => {
                    let slug = live_slugs.get(&id).map_or_else(|| id.to_string(), Clone::clone);
                    format!("{root}/books/{book_slug}/chapter/{slug}")
                }
                EntityId::New(_) => format!("{root}/books/{book_slug}/chapter/a"),
            },
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn rescue_excluded_pages(
    skip: &mut SkipState,
    index: &mut scan::FolderIndex,
    tree: &mut hierarchy::Tree,
    id_key: &str,
    bases: &BaseUrls,
    live: &Live,
    allow_restricted_removal: bool,
    url: impl Fn(Kind, EntityId, &hierarchy::Item) -> String,
) -> Vec<String> {
    let candidates: Vec<String> = skip
        .excluded
        .keys()
        .filter(|path| !skip.phase1.contains(*path) && !skip.rescue_blocked.contains(*path))
        .cloned()
        .collect();
    let mut rescued = Vec::new();
    for path in candidates {
        if let Some((next_tree, _)) =
            skip.try_restore_one(index, id_key, bases, live, allow_restricted_removal, &path, &url)
        {
            *tree = next_tree;
            rescued.push(path);
        }
    }
    rescued
}

fn prepare_tree(
    index: &mut scan::FolderIndex,
    id_key: &str,
    skip_oversized: bool,
    skip: &mut SkipState,
) -> (hierarchy::Tree, Vec<hierarchy::Problem>) {
    loop {
        let (tree, problems) = hierarchy::build_partial(index, id_key);
        if !skip_oversized || problems.is_empty() {
            return (tree, problems);
        }
        let mut newly_oversized = Vec::new();
        let mut fatal = Vec::new();
        for problem in problems {
            if let hierarchy::Problem::Render(ref render_error) = problem
                && let Some(page) = oversized_from_render_error(render_error)
                && index.markdown.contains_key(&page.path)
            {
                newly_oversized.push(page);
            } else {
                fatal.push(problem);
            }
        }
        if newly_oversized.is_empty() {
            return (tree, fatal);
        }
        skip.skip_paths(index, newly_oversized, true);
        if !fatal.is_empty() {
            return (tree, fatal);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_converging(
    index: &mut scan::FolderIndex,
    tree: &mut hierarchy::Tree,
    id_key: &str,
    bases: &BaseUrls,
    root: &str,
    state: &MirrorState,
    options: &Options<'_>,
    skip: &mut SkipState,
) -> Result<plan::Plan, Error> {
    let live_chapter_names: HashMap<EntityId, &str> = state
        .live
        .entities
        .iter()
        .filter(|entity| entity.record.kind == Kind::Chapter)
        .map(|entity| (EntityId::Existing(entity.record.id), entity.fields.name.as_str()))
        .collect();
    let url = |kind: Kind, id: EntityId, item: &hierarchy::Item| match (kind, id) {
        // Under `--skip-oversized`, use strict lower-bound URLs for newly
        // created items (and chapters whose name is changing, which rewrites
        // their slug in `stage_chapter`) during pre-allocation planning so
        // symbolic `new-N` labels or stale slugs cannot prematurely prune a
        // page that fits real IDs/slugs. Real IDs and chapter slugs are
        // verified in `final_plan` before commit.
        (Kind::Page, EntityId::New(_)) if options.skip_oversized => format!("{root}/link/1"),
        (Kind::Page, _) => format!("{root}/link/{id}"),
        (Kind::Chapter, EntityId::New(_)) if options.skip_oversized => {
            format!("{root}/books/{}/chapter/a", state.book_slug)
        }
        (Kind::Chapter, _)
            if options.skip_oversized
                && live_chapter_names.get(&id).is_some_and(|name| *name != item.name) =>
        {
            format!("{root}/books/{}/chapter/a", state.book_slug)
        }
        (Kind::Chapter, _) => {
            let slug = state.slugs.get(&id).map_or_else(|| id.to_string(), Clone::clone);
            format!("{root}/books/{}/chapter/{slug}", state.book_slug)
        }
    };
    let mut round_excluded: Vec<String> = Vec::new();
    loop {
        let desired = Desired::new(index, tree, bases);
        let result = plan::build_with_oversized(
            desired,
            &state.live,
            options.allow_restricted_removal,
            &skip.oversized,
            url,
        );
        match result {
            Ok(mut plan) => {
                if options.skip_oversized && !round_excluded.is_empty() {
                    for path in round_excluded {
                        if skip.phase1.contains(&path) || !skip.excluded.contains_key(&path) {
                            continue;
                        }
                        if let Some((next_tree, bigger_plan)) = skip.try_restore_one(
                            index,
                            id_key,
                            bases,
                            &state.live,
                            options.allow_restricted_removal,
                            &path,
                            url,
                        ) {
                            *tree = next_tree;
                            plan = bigger_plan;
                        }
                    }
                }
                return Ok(plan);
            }
            Err(plan::PlanError::Render(render_errors)) if options.skip_oversized => {
                let (newly_oversized, fatal) = partition_render_errors(index, render_errors);
                if !fatal.is_empty() {
                    return Err(Error::Plan(plan::PlanError::Render(fatal)));
                }
                let removed = skip.skip_paths(index, newly_oversized, false);
                if removed.is_empty() {
                    return Err(Error::Plan(plan::PlanError::Render(fatal)));
                }
                round_excluded.extend(removed);
                let (next_tree, problems) = prepare_tree(index, id_key, true, skip);
                if !problems.is_empty() {
                    return Err(Error::Hierarchy(hierarchy::HierarchyError::new(problems)));
                }
                *tree = next_tree;
            }
            Err(error) => return Err(Error::Plan(error)),
        }
    }
}

/// Removes a mirror claim and makes its chapters and pages editable.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> Result<(), oxshelf_core::mirror::apply::Error> {
/// oxshelf_core::mirror::apply::detach(repo, actor, "field-guide").await?;
/// # Ok(())
/// # }
/// ```
pub async fn detach(repo: &Repository, actor: &UserContext, book_slug: &str) -> Result<(), Error> {
    let mut tx = repo.begin_domain().await?;
    let actor = repo.user_context_on(&mut tx, actor.id()).await?;
    let book = target_book(repo, &mut tx, &actor, book_slug).await?;
    PermissionApplicator::new(repo, &actor)
        .require(&mut tx, &book, Permission::Update)
        .await?;
    store::delete_mirror(&mut tx, &repo.prefix, book.key.id).await?;
    tx.commit().await?;
    Ok(())
}

async fn target_book(
    repo: &Repository,
    db: &mut DbConn,
    actor: &UserContext,
    slug: &str,
) -> Result<Entity, Error> {
    let table = repo.table("entities");
    let book = query_as::<Entity>(AssertSqlSafe(format!(
        "SELECT * FROM {table} WHERE type='book' AND slug=? ORDER BY CASE WHEN deleted_at IS NULL THEN 0 ELSE 1 END,id LIMIT 1"
    )))
    .bind(slug)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Usage("unknown book"))?;
    if book.deleted_at.is_some() {
        return Err(Error::Usage("the book is in the recycle bin"));
    }
    PermissionApplicator::new(repo, actor)
        .require(db, &book, Permission::View)
        .await?;
    Ok(book)
}

async fn check_empty(repo: &Repository, db: &mut DbConn, book: u64) -> Result<(), Error> {
    let entities = repo.table("entities");
    let containers = repo.table("entity_container_data");
    let occupied: bool = query_scalar(AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM {entities} WHERE book_id=? AND type IN ('page','chapter'))
           OR EXISTS(SELECT 1 FROM {containers} WHERE entity_id=? AND entity_type='book' AND sort_rule_id IS NOT NULL AND sort_rule_id<>0)"
    ))).bind(book).bind(book).fetch_one(db).await?;
    if occupied {
        return Err(Error::Usage("the book must be empty and have no sort rule"));
    }
    Ok(())
}

#[derive(Clone, PartialEq)]
struct MirrorState {
    book_slug: String,
    mirror: Option<MirrorRow>,
    records: Vec<MirrorEntry>,
    live: Live,
    slugs: HashMap<EntityId, String>,
}

async fn load_state(
    repo: &Repository,
    db: &mut DbConn,
    actor: &UserContext,
    book_slug: &str,
    id_key: &str,
) -> Result<MirrorState, Error> {
    let book = target_book(repo, db, actor, book_slug).await?;
    let book_id = book.key.id;
    let mirror = store::load_mirror(db, &repo.prefix, book_id).await?;
    #[cfg(all(test, unix))]
    if let Ok(Some((observed, resume))) =
        concurrency_tests::AFTER_CLAIM_READ.try_with(|pause| pause.borrow_mut().take())
    {
        observed.notify_one();
        resume.notified().await;
    }
    let records = if let Some(claim) = &mirror {
        if claim.id_key != id_key {
            return Err(Error::Usage("--id-key does not match the book's mirror"));
        }
        store::load_entries(db, &repo.prefix, claim.id).await?
    } else {
        PermissionApplicator::new(repo, actor)
            .require(db, &book, Permission::Update)
            .await?;
        check_empty(repo, db, book_id).await?;
        Vec::new()
    };
    let (live, slugs) = snapshot(repo, db, book_id, &records).await?;
    Ok(MirrorState {
        book_slug: book.slug,
        mirror,
        records,
        live,
        slugs,
    })
}

fn is_unchanged(state: &MirrorState, plan: &plan::Plan) -> bool {
    // load_state validates the requested ID key whenever a claim exists.
    state.mirror.is_some()
        && plan.removals.is_empty()
        && plan.entries.iter().all(|entry| entry.action == Action::Unchanged)
}

async fn snapshot(
    repo: &Repository,
    db: &mut DbConn,
    book: u64,
    records: &[MirrorEntry],
) -> DomainResult<(Live, HashMap<EntityId, String>)> {
    let mut live = Live {
        book,
        entities: Vec::with_capacity(records.len()),
    };
    let mut slugs = HashMap::new();
    let entities = repo.table("entities");
    let permissions = repo.table("entity_permissions");
    let tags = repo.table("tags");
    let containers = repo.table("entity_container_data");
    for entry in records {
        let row: Entity = query_as(AssertSqlSafe(format!(
            "SELECT * FROM {entities} WHERE id=? AND type=? AND deleted_at IS NULL"
        )))
        .bind(entry.entity.id)
        .bind(entry.entity.kind.as_str())
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)?;
        let restricted = query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {permissions} WHERE entity_type=? AND entity_id=?)"
        )))
        .bind(row.key.kind.as_str())
        .bind(row.key.id)
        .fetch_one(&mut *db)
        .await?;
        let mut fields = Fields {
            name: row.name,
            front_matter: json!({}),
            source_url: entry.source_url.clone(),
            placement: Placement {
                book: row.book_id.unwrap_or_default(),
                chapter: row.chapter_id.filter(|&id| id != 0).map(EntityId::Existing),
                parent: None,
                priority: row.priority.unwrap_or_default(),
            },
            description: String::new(),
            html: String::new(),
            tags: Vec::new(),
            status: None,
        };
        let kind =
            if row.key.kind == EntityType::Page {
                fields.html = repo.page_on(db, row.key.id).await?.html;
                let rows: Vec<(String, String)> = query_as(AssertSqlSafe(format!(
                "SELECT name,value FROM {tags} WHERE entity_type='page' AND entity_id=? ORDER BY \"order\",id"
            ))).bind(row.key.id).fetch_all(&mut *db).await?;
                fields.tags = rows
                    .into_iter()
                    .map(|(name, value)| crate::collaboration::Tag { name, value })
                    .collect();
                if let Some(extension) = repo.page_extension_on(db, row.key.id).await? {
                    fields.status = extension.workflow_status;
                    fields.front_matter = extension.frontmatter.unwrap_or_else(|| json!({}));
                    fields.placement.parent = extension.parent_page_id.map(EntityId::Existing);
                }
                Kind::Page
            } else {
                fields.description = query_scalar(AssertSqlSafe(format!(
                    "SELECT description FROM {containers} WHERE entity_type='chapter' AND entity_id=?"
                )))
                .bind(row.key.id)
                .fetch_one(&mut *db)
                .await?;
                slugs.insert(EntityId::Existing(row.key.id), row.slug);
                Kind::Chapter
            };
        let source_hash = entry
            .source_hash
            .as_deref()
            .map(|hash| {
                let mut bytes = [0; 32];
                hex::decode_to_slice(hash, &mut bytes)
                    .map_err(|_| DomainError::Invalid("invalid stored source hash"))?;
                Ok::<_, DomainError>(bytes)
            })
            .transpose()?;
        live.entities.push(LiveEntity {
            record: Record {
                identity: entry.identity.clone(),
                kind,
                id: row.key.id,
                source_path: entry.source_path.clone(),
                source_hash,
            },
            fields,
            restricted,
        });
    }
    Ok((live, slugs))
}

async fn stage_chapter(
    repo: &Repository,
    db: &mut DbConn,
    actor: &UserContext,
    book: u64,
    entry: &Entry,
    activities: &mut Vec<ActivityEvent>,
) -> DomainResult<u64> {
    let description = has(entry, Field::Description).then_some(entry.fields.description.as_str());
    let escaped = description.map(|text| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    });
    let patch = ContainerPatch {
        name: has(entry, Field::Name).then_some(&entry.fields.name),
        description,
        description_html: escaped.as_deref(),
        ..Default::default()
    };
    let priority = has(entry, Field::Priority).then_some(entry.fields.placement.priority);
    if let EntityId::Existing(id) = entry.entity {
        let key = EntityKey::new(id, EntityType::Chapter);
        if patch.name.is_some() || description.is_some() {
            let (_, edits) = repo
                .update_container_on(
                    db,
                    actor,
                    key,
                    ContainerWrite::Api(&patch),
                    None,
                    (None, priority),
                )
                .await?;
            activities.extend(edits);
        } else if entry.action != Action::Unchanged {
            // Changes to the source association also require chapter update permission.
            let row = repo.lock_entity(db, key).await?;
            let access = PermissionApplicator::new(repo, actor);
            access.require(db, &row, Permission::View).await?;
            access.require(db, &row, Permission::Update).await?;
            if priority.is_some() {
                repo.move_row(db, actor, &row, book, None, priority).await?;
            }
        }
        Ok(id)
    } else {
        let (id, activity) = repo
            .create_container_on(
                db,
                actor,
                EntityType::Chapter,
                Some(book),
                ContainerWrite::Api(&patch),
                (None, priority),
            )
            .await?;
        activities.push(activity);
        Ok(id)
    }
}

async fn remove(
    repo: &Repository,
    db: &mut DbConn,
    actor: &UserContext,
    mirror_id: u64,
    records: &[MirrorEntry],
    plan: &plan::Plan,
    activities: &mut Vec<ActivityEvent>,
) -> DomainResult<()> {
    let mut removals = Vec::with_capacity(plan.removals.len());
    let ancestors = repo.table("oxshelf_page_ancestors");
    for row in &plan.removals {
        let depth: i64 = if row.kind == Kind::Page {
            query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {ancestors} WHERE descendant_page_id=?"
            )))
            .bind(row.id)
            .fetch_one(&mut *db)
            .await?
        } else {
            0
        };
        removals.push((row, depth));
    }
    removals.sort_by_key(|(row, depth)| (row.kind == Kind::Chapter, std::cmp::Reverse(*depth)));
    let by_key: HashMap<_, _> = records.iter().map(|record| (record.entity, record)).collect();
    for (row, _) in removals {
        let key = entity_key(row.kind, row.id);
        let entry = by_key.get(&key).ok_or(DomainError::NotFound)?;
        // Restoring a removed item releases it from the mirror. Refuse a
        // cascade that would trash that ordinary content along with its parent.
        let has_live_children = match key.kind {
            EntityType::Page => repo
                .page_descendants_on(db, key.id)
                .await?
                .iter()
                .any(|row| row.deleted_at.is_none()),
            EntityType::Chapter => {
                let entities = repo.table("entities");
                query_scalar(AssertSqlSafe(format!(
                    "SELECT EXISTS(SELECT 1 FROM {entities} WHERE type='page' AND chapter_id=? AND deleted_at IS NULL)"
                ))).bind(key.id).fetch_one(&mut *db).await?
            }
            _ => false,
        };
        if has_live_children {
            return Err(DomainError::Invalid(
                "mirror removal would also delete content outside the folder",
            ));
        }
        let (_, activity) = TrashCan::new(repo).soft_destroy_on(db, actor, key, None).await?;
        activities.push(activity);
        store::delete_entry(db, &repo.prefix, mirror_id, &entry.identity_hash).await?;
    }
    Ok(())
}

fn has(entry: &Entry, field: Field) -> bool {
    match &entry.action {
        Action::Create => true,
        Action::Move(fields) | Action::Update(fields) => fields.contains(&field),
        Action::Unchanged => false,
    }
}

fn resolve(id: EntityId, allocated: &HashMap<EntityId, u64>) -> DomainResult<u64> {
    match id {
        EntityId::Existing(id) => Ok(id),
        EntityId::New(_) => allocated
            .get(&id)
            .copied()
            .ok_or(DomainError::Invalid("unallocated mirror item")),
    }
}

fn resolve_optional(id: Option<EntityId>, allocated: &HashMap<EntityId, u64>) -> DomainResult<Option<u64>> {
    id.map(|id| resolve(id, allocated)).transpose()
}

fn entry_key(entry: &Entry, allocated: &HashMap<EntityId, u64>) -> DomainResult<EntityKey> {
    Ok(entity_key(entry.record.kind, resolve(entry.entity, allocated)?))
}

fn entity_key(kind: Kind, id: u64) -> EntityKey {
    EntityKey::new(
        id,
        match kind {
            Kind::Page => EntityType::Page,
            Kind::Chapter => EntityType::Chapter,
        },
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        db::{DbKind, DbPool},
        entities::ContainerInput,
        schema,
    };

    #[tokio::test]
    async fn replans_when_another_run_claims_the_book() -> Result<(), Box<dyn std::error::Error>> {
        let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
        let prefix = Default::default();
        schema::migrate_db(&pool, &prefix).await?;
        let repo = Repository::new(pool, prefix);
        let actor = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &actor,
                &ContainerInput {
                    name: "Guide",
                    ..Default::default()
                },
            )
            .await?;
        let folder = tempfile::tempdir()?;
        let other_folder = tempfile::tempdir()?;
        for path in [folder.path(), other_folder.path()] {
            std::fs::write(path.join("first.md"), "# First")?;
        }
        std::fs::write(folder.path().join("second.md"), "# Second")?;
        let options = Options::default();
        let slug = &book.entity.slug;
        let report = run_before_apply(&repo, &actor, slug, folder.path(), &options, async {
            let competing = run(&repo, &actor, slug, other_folder.path(), &options).await?;
            assert_eq!(competing.pages.created, 1);
            Ok(())
        })
        .await?;
        assert_eq!(report.pages.created, 1);
        assert_eq!(report.pages.unchanged, 1);
        assert_eq!(
            repo.list_visible_entities(&actor, EntityType::Page).await?.len(),
            2
        );
        Ok(())
    }

    #[tokio::test]
    async fn replans_from_unpruned_index_after_concurrent_chapter_change_with_skip_oversized()
    -> Result<(), Box<dyn std::error::Error>> {
        const LIMIT: usize = 2 * 1024 * 1024;
        let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
        let prefix = Default::default();
        schema::migrate_db(&pool, &prefix).await?;
        let repo = Repository::new(pool, prefix);
        let actor = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &actor,
                &ContainerInput {
                    name: "Guide",
                    ..Default::default()
                },
            )
            .await?;
        let initial_folder = tempfile::tempdir()?;
        let folder = tempfile::tempdir()?;
        // First run creates two chapters WITHOUT README.md so `chap/` resolves to
        // the Chapter entity (and its slug), not to a README page. `Chap` takes
        // slug `chap`; `chap` collides and receives a longer suffixed slug `chap-XXX`.
        std::fs::create_dir_all(initial_folder.path().join("Chap"))?;
        std::fs::write(initial_folder.path().join("Chap/note.md"), "# Note 1\n")?;
        std::fs::create_dir_all(initial_folder.path().join("chap"))?;
        std::fs::write(initial_folder.path().join("chap/note.md"), "# Note 2\n")?;
        let base_opts = Options::default().with_skip_oversized(true);
        let slug = &book.entity.slug;
        run(&repo, &actor, slug, initial_folder.path(), &base_opts).await?;

        let chapters = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
        let upper = chapters
            .iter()
            .find(|c| c.name == "Chap")
            .ok_or("missing Chap")?
            .clone();
        let lower = chapters
            .iter()
            .find(|c| c.name == "chap")
            .ok_or("missing chap")?
            .clone();
        assert_eq!(upper.slug, "chap");
        assert!(
            lower.slug.starts_with("chap-") && lower.slug.len() > "chap".len(),
            "expected suffixed slug for colliding chapter, got {}",
            lower.slug
        );
        let long_url = format!("/books/{slug}/chapter/{}", lower.slug);
        let short_url = format!("/books/{slug}/chapter/chap");
        assert!(long_url.len() >= short_url.len() + 4);

        // Our folder keeps `chap/note.md` (name unchanged -> live slug used during
        // pre-lock planning), adds `trigger.md` so `is_unchanged` is false, and adds
        // `edge.md` linking to chapter `chap/`. Pad `edge.md` so `long_url` overflows
        // 2 MiB while `short_url` fits cleanly.
        std::fs::create_dir_all(folder.path().join("chap"))?;
        std::fs::write(folder.path().join("chap/note.md"), "# Note 2\n")?;
        std::fs::write(folder.path().join("trigger.md"), "# Trigger\n")?;
        let link = r#"<p><a href="chap/">Chap</a></p>"#;
        let overhead = "<p></p>".len() + link.len() - "chap/".len() + short_url.len();
        let pad = LIMIT - overhead - 1;
        assert!(overhead + pad <= LIMIT, "must fit short chapter slug");
        assert!(
            overhead - short_url.len() + long_url.len() + pad > LIMIT,
            "must overflow long chapter slug"
        );
        std::fs::write(
            folder.path().join("edge.md"),
            format!("{link}<p>{}</p>", "x".repeat(pad)),
        )?;

        // Prove `edge.md` is genuinely pruned on `observed` before the competing write.
        let dry = run(
            &repo,
            &actor,
            slug,
            folder.path(),
            &base_opts.clone().with_dry_run(true),
        )
        .await?;
        assert_eq!(
            dry.pages.created, 1,
            "only trigger.md should plan on observed: {dry}"
        );
        assert!(
            dry.warnings
                .iter()
                .any(|w| matches!(w, plan::Warning::Oversized(page) if page.path == "edge.md")),
            "dry run must prove edge.md is pruned before competing write: {dry}"
        );

        // Competing writer frees slug `chap` and refreshes chapter `chap` so its slug
        // shrinks from `chap-XXX` to `chap` while we wait for the domain lock.
        let report = run_before_apply(&repo, &actor, slug, folder.path(), &base_opts, async {
            let mut writer = repo.clone();
            writer.mirror_write = true;
            writer
                .update_container(
                    &actor,
                    upper.key,
                    &ContainerInput {
                        name: "Other",
                        ..Default::default()
                    },
                )
                .await?;
            writer
                .update_container(
                    &actor,
                    lower.key,
                    &ContainerInput {
                        name: "chap-tmp",
                        ..Default::default()
                    },
                )
                .await?;
            let refreshed = writer
                .update_container(
                    &actor,
                    lower.key,
                    &ContainerInput {
                        name: "chap",
                        ..Default::default()
                    },
                )
                .await?;
            assert_eq!(refreshed.slug, "chap");
            Ok(())
        })
        .await?;
        assert_eq!(
            report.pages.created, 2,
            "both trigger.md and restored edge.md must be created: {report}"
        );
        assert!(
            report.warnings.is_empty(),
            "edge.md should not stay skipped after replanning: {report}"
        );

        let second = run(&repo, &actor, slug, folder.path(), &base_opts).await?;
        assert!(!second.has_changes(), "second run must be idempotent: {second}");
        assert!(second.warnings.is_empty(), "{second}");
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[path = "apply_tests.rs"]
mod concurrency_tests;
