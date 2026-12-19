//! One-to-one matching of existing mirror records to the desired hierarchy.
//!
//! ~~~
//! use oxshelf_core::mirror::matching::assign;
//! assert!(assign(&[], &[]).existing.is_empty());
//! ~~~

use super::hierarchy::{Item, Kind, dirname};
use std::{collections::HashMap, hash::Hash};

/// Mirror metadata from the last successful run.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::matching::Record) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Persisted namespaced identity.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Record) {
    /// let _ = &value.identity;
    /// # }
    /// ~~~
    pub identity: String,
    /// Chapter or page.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Record) {
    /// let _ = &value.kind;
    /// # }
    /// ~~~
    pub kind: Kind,
    /// Existing wiki entity ID.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Record) {
    /// let _ = &value.id;
    /// # }
    /// ~~~
    pub id: u64,
    /// Previous relative source path.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Record) {
    /// let _ = &value.source_path;
    /// # }
    /// ~~~
    pub source_path: String,
    /// Previous SHA-256 digest, when the source was a Markdown file.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Record) {
    /// let _ = &value.source_hash;
    /// # }
    /// ~~~
    pub source_hash: Option<[u8; 32]>,
}

/// One-to-one matching expressed as slice indices.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::matching::Assignment) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug)]
pub struct Assignment {
    /// Existing record matched to each desired item.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Assignment) {
    /// let _ = &value.existing;
    /// # }
    /// ~~~
    pub existing: Vec<Option<usize>>,
    /// Unmatched existing records in input order.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::matching::Assignment) {
    /// let _ = &value.removals;
    /// # }
    /// ~~~
    pub removals: Vec<usize>,
}

#[derive(Clone, Copy)]
enum Candidate {
    Unique(usize),
    Ambiguous,
}

fn unique<K: Eq + Hash>(entries: impl Iterator<Item = (K, usize)>) -> HashMap<K, Candidate> {
    let mut groups = HashMap::new();
    for (key, index) in entries {
        groups
            .entry(key)
            .and_modify(|candidate| *candidate = Candidate::Ambiguous)
            .or_insert(Candidate::Unique(index));
    }
    groups
}

struct Matcher<'a> {
    items: &'a [Item],
    records: &'a [Record],
    existing: Vec<Option<usize>>,
    used: Vec<bool>,
}

impl<'input> Matcher<'input> {
    fn pair(&mut self, item: usize, record: usize) {
        self.existing[item] = Some(record);
        self.used[record] = true;
    }

    fn round<K: Eq + Hash>(
        &mut self,
        desired: impl Fn(&'input Item) -> Option<K>,
        previous: impl Fn(&'input Record) -> Option<K>,
    ) {
        let left = unique(self.items.iter().enumerate().filter_map(|(i, item)| {
            self.existing[i]
                .is_none()
                .then(|| desired(item).map(|key| (key, i)))
                .flatten()
        }));
        let right = unique(self.records.iter().enumerate().filter_map(|(i, record)| {
            (!self.used[i])
                .then(|| previous(record).map(|key| (key, i)))
                .flatten()
        }));
        for (key, candidate) in left {
            if let (Candidate::Unique(item), Some(&Candidate::Unique(record))) = (candidate, right.get(&key))
            {
                self.pair(item, record);
            }
        }
    }

    fn folders(&mut self) {
        let old_folders = unique(self.records.iter().enumerate().filter_map(|(i, record)| {
            (!self.used[i] && generated_folder(&record.identity))
                .then_some(((record.kind, record.source_path.as_str()), i))
        }));
        let new_folders = unique(self.items.iter().enumerate().filter_map(|(i, item)| {
            (self.existing[i].is_none() && generated_folder(&item.identity))
                .then_some((item.folder.as_str(), i))
        }));
        let mut votes = HashMap::<(usize, usize), usize>::new();
        let mut totals = vec![0; self.items.len()];
        for (new, old) in self.items.iter().zip(&self.existing) {
            let Some(old) = old.map(|index| &self.records[index]) else {
                continue;
            };
            if new.source_hash.is_none() {
                continue;
            }
            for folder in ancestors(&new.source_path) {
                let Some(&Candidate::Unique(new_folder)) = new_folders.get(folder) else {
                    continue;
                };
                totals[new_folder] += 1;
                if old.source_hash.is_none() {
                    continue;
                }
                for previous in ancestors(&old.source_path) {
                    if let Some(&Candidate::Unique(old_folder)) =
                        old_folders.get(&(self.items[new_folder].kind, previous))
                    {
                        *votes.entry((new_folder, old_folder)).or_default() += 1;
                    }
                }
            }
        }
        let majorities = votes
            .into_iter()
            .filter_map(|((new, old), count)| (count > totals[new] / 2).then_some((new, old)))
            .collect::<Vec<_>>();
        let by_new = unique(majorities.iter().copied());
        let by_old = unique(majorities.into_iter().map(|(new, old)| (old, new)));
        for (new, candidate) in by_new {
            if let Candidate::Unique(old) = candidate
                && matches!(by_old.get(&old), Some(Candidate::Unique(_)))
            {
                self.pair(new, old);
            }
        }
    }
}

fn generated_folder(identity: &str) -> bool {
    identity.starts_with("chapter:") || identity.starts_with("folder:")
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(dirname(path)), |part| Some(dirname(part))).take_while(|part| !part.is_empty())
}

fn readme_folder(path: &str) -> Option<&str> {
    let (parent, name) = path.rsplit_once('/')?;
    (parent.contains('/') && name.eq_ignore_ascii_case("README.md")).then_some(parent)
}

/// Reserves exact identities first and performs the four ordered fallback rounds.
///
/// ~~~
/// use oxshelf_core::mirror::matching::assign;
/// assert!(assign(&[], &[]).removals.is_empty());
/// ~~~
pub fn assign(items: &[Item], records: &[Record]) -> Assignment {
    let mut matching = Matcher {
        items,
        records,
        existing: vec![None; items.len()],
        used: vec![false; records.len()],
    };
    matching.round(
        |item| Some((item.kind, item.identity.as_str())),
        |record| Some((record.kind, record.identity.as_str())),
    );
    matching.round(
        |item| {
            (item.kind == Kind::Page)
                .then(|| identity_mode(&item.identity).map(|explicit| (explicit, item.source_path.as_str())))
                .flatten()
        },
        |record| {
            (record.kind == Kind::Page)
                .then(|| {
                    identity_mode(&record.identity).map(|explicit| (!explicit, record.source_path.as_str()))
                })
                .flatten()
        },
    );
    matching.round(
        |item| folder_mode(&item.identity, &item.source_path).map(|(readme, path)| (item.kind, readme, path)),
        |record| {
            folder_mode(&record.identity, &record.source_path)
                .map(|(readme, path)| (record.kind, !readme, path))
        },
    );
    matching.round(
        |item| {
            (item.kind == Kind::Page && item.identity.starts_with("path:"))
                .then_some(item.source_hash)
                .flatten()
        },
        |record| {
            (record.kind == Kind::Page && record.identity.starts_with("path:"))
                .then_some(record.source_hash)
                .flatten()
        },
    );
    matching.folders();
    Assignment {
        existing: matching.existing,
        removals: matching
            .used
            .iter()
            .enumerate()
            .filter_map(|(i, used)| (!used).then_some(i))
            .collect(),
    }
}

fn identity_mode(identity: &str) -> Option<bool> {
    if identity.starts_with("id:") {
        Some(true)
    } else {
        identity.starts_with("path:").then_some(false)
    }
}

fn folder_mode<'a>(identity: &str, path: &'a str) -> Option<(bool, &'a str)> {
    if identity.starts_with("folder:") {
        Some((false, path))
    } else {
        identity_mode(identity)?;
        Some((true, readme_folder(path)?))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        hierarchy::{self, Tree},
        scan::{FolderIndex, MarkdownFile},
    };
    use super::*;

    fn tree(inputs: &[(&str, &str, u8)]) -> Tree {
        let mut index = FolderIndex::default();
        for &(path, body, hash) in inputs {
            index.markdown.insert(
                path.into(),
                MarkdownFile {
                    bytes: body.as_bytes().into(),
                    hash: [hash; 32],
                },
            );
        }
        hierarchy::build(&index, "id").unwrap()
    }

    fn records(tree: &Tree) -> Vec<Record> {
        tree.items
            .iter()
            .enumerate()
            .map(|(i, item)| Record {
                identity: item.identity.clone(),
                kind: item.kind,
                id: i as u64 + 1,
                source_path: item.source_path.clone(),
                source_hash: item.source_hash,
            })
            .collect()
    }

    fn old<'a>(tree: &Tree, old: &'a [Record], source: &str) -> Option<&'a str> {
        assign(&tree.items, old).existing[tree.targets[source]].map(|i| old[i].source_path.as_str())
    }

    #[test]
    fn exact_matches_reserve_ids_before_path_fallback() {
        let original = tree(&[
            ("a.md", "---\nid: alpha\n---", 1),
            ("b.md", "---\nid: bravo\n---", 2),
        ]);
        let original = records(&original);
        let new = tree(&[
            ("b.md", "---\nid: alpha\n---", 2),
            ("c.md", "---\nid: charlie\n---", 1),
        ]);
        assert_eq!(old(&new, &original, "b.md"), Some("a.md"));
        assert_eq!(old(&new, &original, "c.md"), None);
        let new = tree(&[("a.md", "---\nid: charlie\n---", 1)]);
        assert_eq!(old(&new, &original, "a.md"), None);
    }

    #[test]
    fn adding_or_removing_explicit_id_matches_a_path() {
        let plain = tree(&[("a.md", "plain", 1)]);
        let explicit = tree(&[("a.md", "---\nid: alpha\n---", 2)]);
        assert_eq!(old(&explicit, &records(&plain), "a.md"), Some("a.md"));
        assert_eq!(old(&plain, &records(&explicit), "a.md"), Some("a.md"));
    }

    #[test]
    fn matches_readme_appearance_and_disappearance() {
        let generated = tree(&[("one/two/topic.md", "plain", 1)]);
        let readme = tree(&[
            ("one/two/topic.md", "plain", 1),
            ("one/two/Readme.MD", "---\nid: home\n---", 2),
        ]);
        assert_eq!(old(&readme, &records(&generated), "one/two"), Some("one/two"));
        assert_eq!(
            old(&generated, &records(&readme), "one/two"),
            Some("one/two/Readme.MD")
        );
    }

    #[test]
    fn a_hash_requires_unique_idless_matches_on_both_sides() {
        let one = tree(&[("a.md", "plain", 1)]);
        let two = tree(&[("b.md", "plain", 1), ("c.md", "plain", 1)]);
        let renamed = tree(&[("d.md", "plain", 1)]);
        assert_eq!(old(&renamed, &records(&one), "d.md"), Some("a.md"));
        assert_eq!(old(&renamed, &records(&two), "d.md"), None);
        assert_eq!(old(&two, &records(&one), "b.md"), None);
    }

    #[test]
    fn a_renamed_folder_keeps_ids_only_with_a_unique_majority() {
        let original = tree(&[
            ("one/deep/a.md", "a", 1),
            ("one/deep/b.md", "b", 2),
            ("two/c.md", "c", 3),
        ]);
        let original = records(&original);
        let new = tree(&[
            ("other/nested/a.md", "a", 1),
            ("other/nested/b.md", "b", 2),
            ("other/nested/c.md", "c", 3),
        ]);
        assert_eq!(old(&new, &original, "other"), Some("one"));
        assert_eq!(old(&new, &original, "other/nested"), Some("one/deep"));
        let split = tree(&[("three/a.md", "a", 1), ("four/b.md", "b", 2)]);
        assert_eq!(old(&split, &original, "three"), None);
        assert_eq!(old(&split, &original, "four"), None);
        let tie = tree(&[("other/a.md", "a", 1), ("other/c.md", "c", 3)]);
        assert_eq!(old(&tie, &original, "other"), None);
    }
}
