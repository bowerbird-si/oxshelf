//! GitHub heading slugs and purifier-compatible anchor IDs.
//!
//! ```
//! use oxshelf_core::mirror::slug::{slug, encode_id};
//! assert_eq!(encode_id(&slug("Über uns")), "h-.c3.bcber-uns");
//! ```

// This port and the generated Unicode ranges derive from github-slugger 2.0.0.
// Copyright (c) 2015, Dan Flettre <fletd01@yahoo.com>
//
// Permission to use, copy, modify, and/or distribute this software for any purpose
// with or without fee is hereby granted, provided that the above copyright notice
// and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH
// REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY
// AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
// INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM
// LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR
// OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR
// PERFORMANCE OF THIS SOFTWARE.

use std::{collections::HashMap, fmt::Write};

/// Produces a GitHub heading slug without counting occurrences.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::slug::slug("Hello, World!"), "hello-world");
/// ```
pub fn slug(text: &str) -> String {
    slug_with_case(text, false)
}

/// Produces a GitHub heading slug with optional original casing.
///
/// ~~~
/// assert_eq!(oxshelf_core::mirror::slug::slug_with_case("Keep Me", true), "Keep-Me");
/// ~~~
pub fn slug_with_case(text: &str, maintain_case: bool) -> String {
    let lowercase;
    let text = if maintain_case {
        text
    } else {
        lowercase = text.to_lowercase();
        &lowercase
    };
    text.chars()
        .filter_map(|ch| {
            let scalar = u32::from(ch);
            let allowed = super::slug_ranges::KEPT
                .binary_search_by(|&(lo, hi)| {
                    if hi < scalar {
                        std::cmp::Ordering::Less
                    } else if lo > scalar {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .is_ok();
            allowed.then_some(if ch == ' ' { '-' } else { ch })
        })
        .collect()
}

/// Counts slug occurrences within one Markdown document.
///
/// ```
/// let mut slugger = oxshelf_core::mirror::slug::Slugger::default();
/// assert_eq!(slugger.slug("Heading"), "heading");
/// assert_eq!(slugger.slug("Heading"), "heading-1");
/// ```
#[derive(Default)]
pub struct Slugger(Occurrences);

impl Slugger {
    /// Returns the next unique heading slug in document order.
    ///
    /// ```
    /// let mut slugger = oxshelf_core::mirror::slug::Slugger::default();
    /// assert_eq!(slugger.slug("Other Heading"), "other-heading");
    /// ```
    pub fn slug(&mut self, text: &str) -> String {
        self.slug_with_case(text, false)
    }

    /// Returns the next unique heading slug with optional original casing.
    ///
    /// ~~~
    /// let mut slugger = oxshelf_core::mirror::slug::Slugger::default();
    /// assert_eq!(slugger.slug_with_case("Keep Me", true), "Keep-Me");
    /// ~~~
    pub fn slug_with_case(&mut self, text: &str, maintain_case: bool) -> String {
        self.0.next(slug_with_case(text, maintain_case))
    }

    /// Clears the occurrence counter for a new document.
    ///
    /// ~~~
    /// let mut slugger = oxshelf_core::mirror::slug::Slugger::default();
    /// assert_eq!(slugger.slug("Heading"), "heading");
    /// slugger.reset();
    /// assert_eq!(slugger.slug("Heading"), "heading");
    /// ~~~
    pub fn reset(&mut self) {
        self.0.clear();
    }
}

/// Encodes an ID the wiki purifier cannot store verbatim.
///
/// ```
/// assert_eq!(oxshelf_core::mirror::slug::encode_id("1-guide"), "h-1-guide");
/// ```
pub fn encode_id(id: &str) -> String {
    if id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-:.".contains(&byte))
    {
        return id.to_owned();
    }
    let mut encoded = String::from("h-");
    for byte in id.bytes() {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, ".{byte:02x}");
        }
    }
    encoded
}

/// Reserves unique IDs across all raw anchors and headings on one page.
///
/// ```
/// let mut ids = oxshelf_core::mirror::slug::IdAllocator::default();
/// assert_eq!(ids.reserve("title"), "title");
/// assert_eq!(ids.reserve("title"), "title-1");
/// ```
#[derive(Default)]
pub struct IdAllocator(Occurrences);

impl IdAllocator {
    /// Encodes the input and allocates its next available ID.
    ///
    /// ```
    /// let mut ids = oxshelf_core::mirror::slug::IdAllocator::default();
    /// assert_eq!(ids.reserve("3"), "h-3");
    /// ```
    pub fn reserve(&mut self, id: &str) -> String {
        self.0.next(encode_id(id))
    }
}

#[derive(Default)]
struct Occurrences(HashMap<String, usize>);

impl Occurrences {
    fn clear(&mut self) {
        self.0.clear();
    }

    fn next(&mut self, original: String) -> String {
        let mut candidate = original.clone();
        let mut counter = self.0.get(&original).copied().unwrap_or_default();
        while self.0.contains_key(&candidate) {
            counter += 1;
            candidate = format!("{original}-{counter}");
        }
        if counter != 0 {
            self.0.insert(original, counter);
        }
        self.0.insert(candidate.clone(), 0);
        candidate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_github_slugger_vectors() {
        // Generated in a fresh directory with npm install github-slugger@2.0.0.
        // Given headings.json (the first column below), run:
        // node --input-type=module -e 'import fs from "node:fs"; import Slugger,{slug} from "github-slugger"; const g = new Slugger(); console.log(JSON.stringify(JSON.parse(fs.readFileSync("headings.json")).map(s => [s,slug(s),g.slug(s)]), null, 2))'
        let vectors: Vec<[String; 3]> =
            serde_json::from_str(include_str!("../../tests/fixtures/mirror/slug-vectors.json")).unwrap();
        let mut slugger = Slugger::default();
        for [input, plain, unique] in vectors {
            assert_eq!(slug(&input), plain, "{input:?}");
            assert_eq!(slugger.slug(&input), unique, "{input:?}");
        }
    }

    #[test]
    fn escapes_purifier_ids_and_avoids_raw_collisions() {
        let mut ids = IdAllocator::default();
        assert_eq!(ids.reserve("h-.c3.bcber-uns"), "h-.c3.bcber-uns");
        assert_eq!(ids.reserve("über-uns"), "h-.c3.bcber-uns-1");
        assert_eq!(ids.reserve("über-uns"), "h-.c3.bcber-uns-2");
        assert_eq!(ids.reserve("123"), "h-123");
        assert_eq!(ids.reserve(""), "h-");
        assert_eq!(ids.reserve("A:B.c_0"), "A:B.c_0");
        assert_eq!(ids.reserve("1A"), "h-1.41");
    }
}
