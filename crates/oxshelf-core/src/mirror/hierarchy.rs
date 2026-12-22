//! Desired book hierarchy and paths available for link resolution.
//!
//! ~~~
//! use oxshelf_core::mirror::{hierarchy::build, scan::FolderIndex};
//! let tree = build(&FolderIndex::default(), "id")?;
//! assert!(tree.items.is_empty());
//! # Ok::<(), oxshelf_core::mirror::hierarchy::HierarchyError>(())
//! ~~~

use super::{
    front_matter::{self, FrontMatterError},
    render::{self, Prepared, RenderError},
    scan::{FolderIndex, MAX_FOLDER_DEPTH},
};
use crate::{collaboration::Tag, knowledge_graph::WorkflowStatus};
use serde::Serialize;
use serde_json::Value;
use std::{cmp::Ordering, collections::BTreeMap, fmt};

/// Kind of wiki entity owned by the mirror.
///
/// ~~~
/// use oxshelf_core::mirror::hierarchy::Kind;
/// assert_ne!(Kind::Page, Kind::Chapter);
/// ~~~
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Kind {
    /// A chapter representing a first-level folder.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::hierarchy::Kind::Chapter;
    /// ~~~
    Chapter,
    /// A Markdown document or generated folder index.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::hierarchy::Kind::Page;
    /// ~~~
    Page,
}

/// A desired chapter or page before link resolution.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug)]
pub struct Item {
    /// Namespaced stable identity.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.identity;
    /// # }
    /// ~~~
    pub identity: String,
    /// Wiki entity kind.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.kind;
    /// # }
    /// ~~~
    pub kind: Kind,
    /// Relative Markdown path or directory supplying this item.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.source_path;
    /// # }
    /// ~~~
    pub source_path: String,
    /// Digest of Markdown bytes, absent for generated items and chapters.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.source_hash;
    /// # }
    /// ~~~
    pub source_hash: Option<[u8; 32]>,
    /// Relative directory containing the source or represented by the item.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.folder;
    /// # }
    /// ~~~
    pub folder: String,
    /// Whether this item represents a directory in matching.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.represents_folder;
    /// # }
    /// ~~~
    pub represents_folder: bool,
    /// Normalized display name.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.name;
    /// # }
    /// ~~~
    pub name: String,
    /// Chapter description.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.description;
    /// # }
    /// ~~~
    pub description: String,
    /// Phase-one page with anchors, absent for a chapter.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.page;
    /// # }
    /// ~~~
    pub page: Option<Prepared>,
    /// Normalized page tags.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.tags;
    /// # }
    /// ~~~
    pub tags: Vec<Tag>,
    /// Recognized page status.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.status;
    /// # }
    /// ~~~
    pub status: Option<WorkflowStatus>,
    /// Page front matter object.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.front_matter;
    /// # }
    /// ~~~
    pub front_matter: Value,
    /// Unrecognized status value to report.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.unknown_status;
    /// # }
    /// ~~~
    pub unknown_status: Option<Value>,
    /// Index of the owning chapter, when within one.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.chapter;
    /// # }
    /// ~~~
    pub chapter: Option<usize>,
    /// Index of the parent page, when nested under a page.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.parent;
    /// # }
    /// ~~~
    pub parent: Option<usize>,
    /// Zero-based position in its container.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Item) {
    /// let _ = &value.priority;
    /// # }
    /// ~~~
    pub priority: u32,
}

/// Desired hierarchy in parent-before-child order.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::hierarchy::Tree) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug, Default)]
pub struct Tree {
    /// Chapters and pages in discovery and placement order.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Tree) {
    /// let _ = &value.items;
    /// # }
    /// ~~~
    pub items: Vec<Item>,
    /// Index of the target item for each mirrored path and directory.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::hierarchy::Tree) {
    /// let _ = &value.targets;
    /// # }
    /// ~~~
    pub targets: BTreeMap<String, usize>,
}

/// A file or folder problem encountered while preparing the hierarchy.
///
/// ~~~
/// use oxshelf_core::mirror::hierarchy::Problem;
/// let problem = Problem::DuplicateReadme("one/README.md".into(), "one/readme.md".into());
/// assert!(problem.to_string().contains("README"));
/// ~~~
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    /// Front matter could not be parsed.
    ///
    /// ~~~
    /// # fn example(err: oxshelf_core::mirror::front_matter::FrontMatterError) {
    /// let _ = oxshelf_core::mirror::hierarchy::Problem::FrontMatter(err);
    /// # }
    /// ~~~
    #[error(transparent)]
    FrontMatter(#[from] FrontMatterError),
    /// A page could not be rendered.
    ///
    /// ~~~
    /// # fn example(err: oxshelf_core::mirror::render::RenderError) {
    /// let _ = oxshelf_core::mirror::hierarchy::Problem::Render(err);
    /// # }
    /// ~~~
    #[error(transparent)]
    Render(#[from] RenderError),
    /// Two files asserted the same identity.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::hierarchy::Problem::DuplicateId("a.md".into(), "b.md".into());
    /// ~~~
    #[error("{0} and {1}: duplicate Markdown identity")]
    DuplicateId(String, String),
    /// Two case variants of README.md occur in one folder.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::hierarchy::Problem::DuplicateReadme("a/README.md".into(), "a/readme.md".into());
    /// ~~~
    #[error("{0} and {1}: duplicate README.md")]
    DuplicateReadme(String, String),
    /// A folder name cannot be stored.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::hierarchy::Problem::FolderName("folder".into());
    /// ~~~
    #[error("{0}: folder name must have 1–191 characters")]
    FolderName(String),
    /// The hierarchy would exceed the folder depth limit.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::hierarchy::Problem::Depth("folder".into());
    /// ~~~
    #[error("{0}: folder exceeds mirror depth limit")]
    Depth(String),
}

/// All problems found while preparing the hierarchy.
///
/// ~~~
/// # fn example(error: &oxshelf_core::mirror::hierarchy::HierarchyError) {
/// let count = error.problems().len();
/// # }
/// ~~~
#[derive(Debug)]
#[non_exhaustive]
pub struct HierarchyError(Vec<Problem>);

impl HierarchyError {
    pub(crate) fn new(problems: Vec<Problem>) -> Self {
        Self(problems)
    }

    /// Returns problems in stable traversal order.
    ///
    /// ~~~
    /// # fn example(error: &oxshelf_core::mirror::hierarchy::HierarchyError) {
    /// for problem in error.problems() { eprintln!("{problem}"); }
    /// # }
    /// ~~~
    pub fn problems(&self) -> &[Problem] {
        &self.0
    }
}

impl std::error::Error for HierarchyError {}

impl fmt::Display for HierarchyError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, problem) in self.0.iter().enumerate() {
            if index != 0 {
                writeln!(out)?;
            }
            write!(out, "{problem}")?;
        }
        Ok(())
    }
}

pub(super) fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn natural(left: &str, right: &str) -> Ordering {
    let (mut a, mut b) = (left.as_bytes(), right.as_bytes());
    while let (Some(x), Some(y)) = (a.first(), b.first()) {
        let order;
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let ar = a.iter().take_while(|byte| byte.is_ascii_digit()).count();
            let br = b.iter().take_while(|byte| byte.is_ascii_digit()).count();
            let aa = significant(&a[..ar]);
            let bb = significant(&b[..br]);
            order = aa.len().cmp(&bb.len()).then_with(|| aa.cmp(bb));
            (a, b) = (&a[ar..], &b[br..]);
        } else {
            order = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
            (a, b) = (&a[1..], &b[1..]);
        }
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len()
        .cmp(&b.len())
        .then_with(|| left.as_bytes().cmp(right.as_bytes()))
}

fn significant(digits: &[u8]) -> &[u8] {
    &digits[digits.iter().take_while(|&&byte| byte == b'0').count()..]
}

#[derive(Default)]
struct Folder<'a> {
    readme: Option<&'a str>,
    children: Vec<&'a str>,
    files: Vec<&'a str>,
    assets: Vec<&'a str>,
}

fn readme(path: &str) -> bool {
    basename(path).eq_ignore_ascii_case("README.md")
}

fn gather(index: &FolderIndex) -> (BTreeMap<&str, Folder<'_>>, Vec<Problem>) {
    let mut problems = Vec::new();
    let mut folders = BTreeMap::<_, Folder<'_>>::from([("", Folder::default())]);
    for path in index.markdown.keys().map(String::as_str) {
        let folder = dirname(path);
        if !folder.is_empty() && folder.split('/').count() > MAX_FOLDER_DEPTH {
            problems.push(Problem::Depth(folder.into()));
            continue;
        }
        let entry = folders.entry(folder).or_default();
        if readme(path) {
            if let Some(first) = entry.readme {
                problems.push(Problem::DuplicateReadme(first.into(), path.into()));
            } else {
                entry.readme = Some(path);
            }
        } else {
            entry.files.push(path);
        }
        let mut parent = folder;
        while !parent.is_empty() {
            parent = dirname(parent);
            folders.entry(parent).or_default();
        }
    }
    let children: Vec<_> = folders.keys().copied().filter(|path| !path.is_empty()).collect();
    for child in children {
        if let Some(parent) = folders.get_mut(dirname(child)) {
            parent.children.push(child);
        }
    }
    for asset in index.files.iter().map(String::as_str) {
        if let Some(parent) = folders.get_mut(dirname(asset)) {
            parent.assets.push(asset);
        }
    }
    for folder in folders.values_mut() {
        folder.children.sort_by(|a, b| natural(basename(a), basename(b)));
        folder.files.sort_by(|a, b| natural(basename(a), basename(b)));
        folder.assets.sort_by(|a, b| natural(basename(a), basename(b)));
    }
    (folders, problems)
}

fn generated(folder: &str, name: String, page: Option<Prepared>) -> Item {
    let (kind, namespace) = if page.is_some() {
        (Kind::Page, "folder")
    } else {
        (Kind::Chapter, "chapter")
    };
    Item {
        identity: format!("{namespace}:{folder}"),
        kind,
        source_path: folder.into(),
        source_hash: None,
        folder: folder.into(),
        represents_folder: true,
        name,
        description: String::new(),
        page,
        tags: Vec::new(),
        status: None,
        front_matter: Value::Object(Default::default()),
        unknown_status: None,
        chapter: None,
        parent: None,
        priority: 0,
    }
}

fn index_page(path: &str, folder: &Folder<'_>, name: &str) -> Result<Prepared, RenderError> {
    let mut html = "<ul>".to_owned();
    for child in &folder.children {
        append_link(&mut html, child, true);
    }
    let mut files: Vec<_> = folder.files.iter().chain(&folder.assets).copied().collect();
    files.sort_by(|a, b| natural(basename(a), basename(b)));
    for file in files {
        append_link(&mut html, file, false);
    }
    html.push_str("</ul>");
    render::prepare(path, &html, Some(name))
}

fn append_link(html: &mut String, path: &str, directory: bool) {
    let name = basename(path);
    html.push_str("<li><a href=\"");
    html.push_str(&render::encode_path(name));
    if directory {
        html.push('/');
    }
    html.push_str("\">");
    escape_text(name, html);
    html.push_str("</a></li>");
}

fn escape_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Placement {
    chapter: Option<usize>,
    parent: Option<usize>,
}

struct Builder<'a> {
    tree: Tree,
    folders: BTreeMap<&'a str, Folder<'a>>,
    pages: BTreeMap<&'a str, Item>,
    generated: BTreeMap<&'a str, Item>,
}

impl Builder<'_> {
    fn add(&mut self, mut item: Item, placement: Placement, priority: u32) -> usize {
        item.chapter = placement.chapter;
        item.parent = placement.parent;
        item.priority = priority;
        let id = self.tree.items.len();
        self.tree.targets.insert(item.source_path.clone(), id);
        self.tree.items.push(item);
        id
    }

    fn emit(&mut self, path: &str, placement: Placement, priority: u32) {
        let Some(folder) = self.folders.remove(path) else {
            return;
        };
        let mut place = placement;
        if !path.is_empty() {
            if path.contains('/') {
                let item = folder
                    .readme
                    .and_then(|readme| self.pages.remove(readme))
                    .or_else(|| self.generated.remove(path));
                if let Some(item) = item {
                    let page = self.add(item, placement, priority);
                    self.tree.targets.insert(path.into(), page);
                    place.parent = Some(page);
                }
            } else if let Some(item) = self.generated.remove(path) {
                place.chapter = Some(self.add(item, placement, priority));
            }
        }
        let mut order = 0;
        if let Some(page) = folder.readme.and_then(|readme| self.pages.remove(readme)) {
            let id = self.add(page, place, order);
            self.tree.targets.insert(path.into(), id);
            order += 1;
        }
        for child in folder.children {
            self.emit(child, place, order);
            order += 1;
        }
        for file in folder.files {
            if let Some(page) = self.pages.remove(file) {
                self.add(page, place, order);
                order += 1;
            }
        }
    }
}

pub(crate) fn build_partial(index: &FolderIndex, id_key: &str) -> (Tree, Vec<Problem>) {
    let (folders, mut problems) = gather(index);
    // Validate front matter and duplicate identities across every file before
    // rendering so a phase-one oversized file sharing an ID cannot disappear
    // under `--skip-oversized` before duplicate detection runs.
    let mut parsed_files = Vec::with_capacity(index.markdown.len());
    let mut identities = BTreeMap::<String, &str>::new();
    for (path, file) in &index.markdown {
        let path = path.as_str();
        match front_matter::parse(path, &file.bytes, id_key) {
            Ok(parsed) => {
                let identity = parsed.identity.clone().unwrap_or_else(|| format!("path:{path}"));
                if let Some(first) = identities.insert(identity.clone(), path) {
                    problems.push(Problem::DuplicateId(first.into(), path.into()));
                }
                parsed_files.push((path, file.hash, parsed, identity));
            }
            Err(error) => problems.push(error.into()),
        }
    }
    let mut pages = BTreeMap::new();
    for (path, hash, parsed, identity) in parsed_files {
        match render::prepare(path, parsed.body, parsed.title.as_deref()) {
            Ok(page) => {
                pages.insert(
                    path,
                    Item {
                        identity,
                        kind: Kind::Page,
                        source_path: path.into(),
                        source_hash: Some(hash),
                        folder: dirname(path).into(),
                        represents_folder: readme(path) && dirname(path).contains('/'),
                        name: page.name.clone(),
                        description: parsed.description.unwrap_or_default(),
                        page: Some(page),
                        tags: parsed.tags,
                        status: parsed.status,
                        front_matter: parsed.extra,
                        unknown_status: parsed.unknown_status,
                        chapter: None,
                        parent: None,
                        priority: 0,
                    },
                );
            }
            Err(error) => problems.push(error.into()),
        }
    }
    let mut generated_items = BTreeMap::new();
    for (&path, folder) in &folders {
        if path.is_empty() || (path.contains('/') && folder.readme.is_some()) {
            continue;
        }
        let readme = folder.readme.and_then(|name| pages.get(name));
        let name = readme.map_or_else(|| basename(path).trim(), |item| item.name.as_str());
        if crate::entities::validate_name(name).is_err() {
            problems.push(Problem::FolderName(path.into()));
            continue;
        }
        let page = if path.contains('/') {
            match index_page(path, folder, name) {
                Ok(page) => Some(page),
                Err(error) => {
                    problems.push(error.into());
                    continue;
                }
            }
        } else {
            None
        };
        let mut item = generated(path, name.into(), page);
        if let Some(readme) = readme {
            item.description.clone_from(&readme.description);
        }
        generated_items.insert(path, item);
    }
    let mut builder = Builder {
        tree: Tree::default(),
        folders,
        pages,
        generated: generated_items,
    };
    builder.emit("", Placement::default(), 0);
    (builder.tree, problems)
}

/// Builds the graph of mirrored entities and accumulates source errors.
///
/// ~~~
/// use oxshelf_core::mirror::{hierarchy::build, scan::FolderIndex};
/// let tree = build(&FolderIndex::default(), "id")?;
/// assert!(tree.targets.is_empty());
/// # Ok::<(), oxshelf_core::mirror::hierarchy::HierarchyError>(())
/// ~~~
pub fn build(index: &FolderIndex, id_key: &str) -> Result<Tree, HierarchyError> {
    let (tree, problems) = build_partial(index, id_key);
    if !problems.is_empty() {
        return Err(HierarchyError(problems));
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::super::scan::MarkdownFile;
    use super::*;

    fn index(files: &[(&str, &str)]) -> FolderIndex {
        let mut index = FolderIndex::default();
        for &(path, body) in files {
            index.markdown.insert(
                path.into(),
                MarkdownFile {
                    bytes: body.as_bytes().into(),
                    hash: [0; 32],
                },
            );
            let mut folder = dirname(path);
            while !folder.is_empty() {
                index.folders.insert(folder.into());
                folder = dirname(folder);
            }
        }
        index
    }

    #[test]
    fn builds_container_placements_in_natural_order() {
        let index = index(&[
            ("readME.md", "# Start"),
            ("topic/README.md", "---\ntitle: Topic\n description: ignored\n---"),
            ("topic/reference/2-guides.md", "body"),
            ("topic/reference/10-guides.md", "body"),
            ("topic/reference/deep/README.md", "# Deep"),
        ]);
        assert!(build(&index, "id").is_err());
        let index = self::index(&[
            ("readME.md", "# Start"),
            ("topic/README.md", "---\ntitle: Topic\ndescription: Help\n---"),
            ("topic/reference/2-guides.md", "body"),
            ("topic/reference/10-guides.md", "body"),
            ("topic/reference/deep/README.md", "# Deep"),
        ]);
        let tree = build(&index, "id").unwrap();
        let items = &tree.items;
        assert_eq!(
            items
                .iter()
                .map(|item| item.identity.as_str())
                .collect::<Vec<_>>(),
            [
                "path:readME.md",
                "chapter:topic",
                "path:topic/README.md",
                "folder:topic/reference",
                "path:topic/reference/deep/README.md",
                "path:topic/reference/2-guides.md",
                "path:topic/reference/10-guides.md",
            ]
        );
        assert_eq!(items[1].name, "Topic");
        assert_eq!(items[1].description, "Help");
        assert_eq!(items[4].parent, Some(3));
        assert_eq!(items[6].chapter, Some(1));
        assert_eq!(tree.targets["topic"], 2);
        assert_eq!(tree.targets["topic/reference/deep"], 4);
    }

    #[test]
    fn aggregates_duplicate_readme_and_identity_errors() {
        let index = index(&[
            ("one/README.md", "---\nid: unique\n---\n# One"),
            ("one/readme.MD", "# Two"),
            ("two.md", "---\nid: unique\n---\n# Three"),
        ]);
        let error = build(&index, "id").unwrap_err();
        assert_eq!(error.problems().len(), 2);
    }

    #[test]
    fn sorts_large_numeric_runs_and_breaks_ties_by_bytes() {
        let mut names = [
            "a2",
            "a0002",
            "A2",
            "a10",
            "a1000000000000000000000000000000",
            "a1",
        ];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(
            names,
            [
                "a1",
                "A2",
                "a0002",
                "a2",
                "a10",
                "a1000000000000000000000000000000"
            ]
        );
    }
}
