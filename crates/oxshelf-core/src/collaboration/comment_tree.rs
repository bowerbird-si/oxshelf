use super::Comment;
use std::collections::{HashMap, HashSet};

/// One comment and its replies. A missing parent makes the comment a root.
pub struct CommentBranch<'a> {
    /// This node's comment.
    pub comment: &'a Comment,
    /// Replies in ascending local ID order.
    pub children: Vec<CommentBranch<'a>>,
}

impl Drop for CommentBranch<'_> {
    fn drop(&mut self) {
        // Drain descendants before dropping their nodes so even a long chain
        // does not recurse through Vec's generated drop code.
        let mut pending = std::mem::take(&mut self.children);
        while let Some(mut branch) = pending.pop() {
            pending.append(&mut branch.children);
        }
    }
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
        let mut ordered: Vec<_> = rows.iter().collect();
        ordered.sort_unstable_by_key(|row| (row.local_id, row.id));
        let mut waiting = HashMap::<_, Vec<_>>::new();
        let mut roots = Vec::new();
        // Replies point back to lower local IDs. Build children before parents.
        for comment in ordered.into_iter().rev() {
            let mut children = waiting.remove(&comment.local_id).unwrap_or_default();
            children.reverse();
            let branch = CommentBranch { comment, children };
            if let Some(parent) = comment
                .parent_id
                .filter(|p| *p < comment.local_id && present.contains(p))
            {
                waiting.entry(parent).or_default().push(branch);
            } else {
                roots.push(branch);
            }
        }
        roots.reverse();
        Self { roots }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_chains_preserve_every_relationship() {
        let rows: Vec<_> = (1_u32..=25)
            .rev()
            .map(|id| Comment {
                id,
                commentable_id: 1,
                local_id: id,
                parent_id: (id > 1).then_some(id - 1),
                safe_html: String::new(),
                content_ref: String::new(),
                archived: false,
                author_id: None,
                updated_by: None,
                author_name: None,
                author_slug: None,
                created_at: None,
                updated_at: None,
            })
            .collect();

        let tree = CommentTree::new(&rows);
        let mut siblings = tree.roots.as_slice();
        for id in 1..=25 {
            assert_eq!(siblings.len(), 1);
            let branch = &siblings[0];
            assert_eq!(branch.comment.local_id, id);
            assert_eq!(branch.comment.parent_id, (id > 1).then_some(id - 1));
            siblings = &branch.children;
        }
        assert!(siblings.is_empty());
    }
}
