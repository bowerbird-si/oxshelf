use super::Comment;
use std::collections::{BTreeMap, HashSet};

/// One comment and its replies. A missing parent makes the comment a root.
pub struct CommentBranch<'a> {
    /// This node's comment.
    pub comment: &'a Comment,
    /// Replies in ascending local ID order.
    pub children: Vec<CommentBranch<'a>>,
}

/// A page's ordered discussion threads.
///
/// ```
/// use oxshelf_core::collaboration::CommentTree;
/// assert!(CommentTree::new(&[]).roots.is_empty());
/// ```
pub struct CommentTree<'a> {
    /// Top-level threads in ascending local ID order, both active and archived.
    pub roots: Vec<CommentBranch<'a>>,
}

impl<'a> CommentTree<'a> {
    /// Groups comments from one page into threads by local ID.
    pub fn new(rows: &'a [Comment]) -> Self {
        let present: HashSet<_> = rows.iter().map(|row| row.local_id).collect();
        let mut map = BTreeMap::<Option<u32>, Vec<&Comment>>::new();
        for row in rows {
            // New replies always refer back. Treat malformed imported cycles like orphans.
            let parent = row.parent_id.filter(|p| *p < row.local_id && present.contains(p));
            map.entry(parent).or_default().push(row);
        }
        for group in map.values_mut() {
            group.sort_by_key(|row| (row.local_id, row.id));
        }
        let roots = map
            .remove(&None)
            .unwrap_or_default()
            .into_iter()
            .map(|row| build(row, &mut map, 0))
            .collect();
        Self { roots }
    }
}

fn build<'a>(
    comment: &'a Comment,
    map: &mut BTreeMap<Option<u32>, Vec<&'a Comment>>,
    depth: u8,
) -> CommentBranch<'a> {
    let children = if depth < 15 {
        map.remove(&Some(comment.local_id))
            .unwrap_or_default()
            .into_iter()
            .map(|row| build(row, map, depth + 1))
            .collect()
    } else {
        // Keep deep replies inside the same thread while bounding renderer recursion.
        let mut pending = vec![comment.local_id];
        let mut tail = Vec::new();
        while let Some(parent) = pending.pop() {
            if let Some(children) = map.remove(&Some(parent)) {
                pending.extend(children.iter().map(|row| row.local_id));
                tail.extend(children);
            }
        }
        tail.sort_by_key(|row| (row.local_id, row.id));
        tail.into_iter()
            .map(|row| CommentBranch {
                comment: row,
                children: Vec::new(),
            })
            .collect()
    };
    CommentBranch { comment, children }
}
