use crate::{
    DomainError, DomainResult,
    models::{Entity, EntityType},
};
use std::cmp::Ordering;

macro_rules! operations {
    ($($(#[$doc:meta])* $variant:ident => $name:literal),+ $(,)?) => {
        /// The ten sorting operations defined by BookStack.
        ///
        /// ```
        /// use oxshelf_core::sorting::SortRuleOperation;
        /// assert_eq!(SortRuleOperation::ChaptersFirst.as_str(), "chapters_first");
        /// ```
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum SortRuleOperation {
            $($(#[$doc])* $variant),+
        }

        impl SortRuleOperation {
            /// All possible operations, in their configuration menu order.
            pub const ALL: [Self; 10] = [$(Self::$variant),+];

            /// Returns the stored BookStack operation name.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
        }

        impl std::str::FromStr for SortRuleOperation {
            type Err = DomainError;
            fn from_str(value: &str) -> DomainResult<Self> {
                match value {
                    $($name => Ok(Self::$variant),)+
                    _ => Err(DomainError::Invalid("unknown sort operation")),
                }
            }
        }
    };
}

operations! {
    /// Sort transliterated names ascending.
    NameAsc => "name_asc",
    /// Sort transliterated names descending.
    NameDesc => "name_desc",
    /// Sort leading numbers ascending.
    NameNumericAsc => "name_numeric_asc",
    /// Sort leading numbers descending.
    NameNumericDesc => "name_numeric_desc",
    /// Sort oldest creations first.
    CreatedDateAsc => "created_date_asc",
    /// Sort newest creations first.
    CreatedDateDesc => "created_date_desc",
    /// Sort oldest modifications first.
    UpdatedDateAsc => "updated_date_asc",
    /// Sort newest modifications first.
    UpdatedDateDesc => "updated_date_desc",
    /// Keep chapters before direct pages.
    ChaptersFirst => "chapters_first",
    /// Keep chapters after direct pages.
    ChaptersLast => "chapters_last",
}

impl SortRuleOperation {
    fn compare(self, a: &Entity, b: &Entity) -> Ordering {
        let name = |e: &Entity| deunicode::deunicode(&e.name).to_ascii_lowercase();
        let chapter = |e: &Entity| e.key.kind == EntityType::Chapter;
        match self {
            Self::NameAsc => compare_names(&name(a), &name(b)),
            Self::NameDesc => compare_names(&name(b), &name(a)),
            Self::NameNumericAsc => numeric(&a.name).total_cmp(&numeric(&b.name)),
            Self::NameNumericDesc => numeric(&b.name).total_cmp(&numeric(&a.name)),
            Self::CreatedDateAsc => a.created_at.cmp(&b.created_at),
            Self::CreatedDateDesc => b.created_at.cmp(&a.created_at),
            Self::UpdatedDateAsc => a.updated_at.cmp(&b.updated_at),
            Self::UpdatedDateDesc => b.updated_at.cmp(&a.updated_at),
            Self::ChaptersFirst => chapter(b).cmp(&chapter(a)),
            Self::ChaptersLast => chapter(a).cmp(&chapter(b)),
        }
    }
}

fn compare_names(left: &str, right: &str) -> Ordering {
    // PHP compares two numeric strings numerically, and other pairs lexically.
    // That mixed comparison is cyclic ("2" < "10" < "10a" < "2").
    // Group fully numeric strings separately to
    // preserve each group's ordering. Only NameNumeric reads numeric prefixes.
    fn key(name: &str) -> Result<(f64, i64), &str> {
        let trimmed = name.trim();
        if trimmed
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'.' | b'+' | b'-' | b'e'))
            && let Ok(value) = trimmed.parse::<f64>()
        {
            let canonical = if value == 0. { 0. } else { value };
            // Keep distinct PHP-sized integers ordered even when f64 rounds
            // them to the same value. Floats get a consistent tie-breaker too.
            let integer = trimmed.parse::<i64>().unwrap_or(canonical as i64);
            return Ok((canonical, integer));
        }
        Err(name)
    }
    // Each operation defines a Rust-valid total preorder (strict weak ordering) so
    // `BookSorter::sort` can compose multiple stable passes in sequence (e.g.,
    // `name_asc,name_numeric_asc`), matching BookStack's sequential `usort`.
    match (key(left), key(right)) {
        (Ok((a, ai)), Ok((b, bi))) => a.total_cmp(&b).then_with(|| ai.cmp(&bi)),
        (Err(a), Err(b)) => a.cmp(b),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
    }
}

fn numeric(name: &str) -> f64 {
    let n = name.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return 0.;
    }
    let rest = &name[n..];
    let end = if let Some(decimals) = rest.strip_prefix('.') {
        n + 1 + decimals.bytes().take_while(u8::is_ascii_digit).count()
    } else {
        n
    };
    name[..end].parse().unwrap_or_default()
}

pub(super) fn sort(items: &mut [Entity], sequence: &[SortRuleOperation]) {
    // Each pass is stable. Later operations take precedence, as in BookStack.
    for &op in sequence {
        items.sort_by(|a, b| op.compare(a, b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::EntityKey;

    fn entity(kind: EntityType, name: &str, created: i64, updated: i64) -> DomainResult<Entity> {
        let ts = |seconds| {
            time::OffsetDateTime::from_unix_timestamp(seconds).map_err(|_| DomainError::Invalid("test date"))
        };
        Ok(Entity {
            key: EntityKey::new(1, kind),
            name: name.into(),
            slug: String::new(),
            book_id: None,
            chapter_id: None,
            priority: None,
            created_by: None,
            updated_by: None,
            owned_by: None,
            created_at: Some(ts(created)?),
            updated_at: Some(ts(updated)?),
            deleted_at: None,
        })
    }

    #[test]
    fn mixed_names_form_a_total_preorder() -> DomainResult<()> {
        let names = [
            "2",
            "10",
            "10a",
            "02",
            "-1",
            "1.5",
            "a",
            "",
            "1e9999",
            "1e-9999",
            "-0",
            "0",
            " 2",
            "1e2",
            "NaN",
            "10.0.1",
            "999999999999999999999999",
            "+10",
            "11.5 chapter",
        ];
        for a in names {
            for b in names {
                assert_eq!(compare_names(a, b), compare_names(b, a).reverse());
                for c in names {
                    if compare_names(a, b).is_le() && compare_names(b, c).is_le() {
                        assert!(compare_names(a, c).is_le(), "{a:?}, {b:?}, {c:?}");
                    }
                }
            }
        }
        let mut rows = names
            .into_iter()
            .cycle()
            .take(512)
            .map(|name| entity(EntityType::Page, name, 1, 1))
            .collect::<DomainResult<Vec<_>>>()?;
        for op in SortRuleOperation::ALL.into_iter().take(4) {
            sort(&mut rows, &[op]);
            assert!(rows.windows(2).all(|pair| op.compare(&pair[0], &pair[1]).is_le()));
        }
        assert_eq!(compare_names("10", "10a"), Ordering::Less);
        assert_eq!(compare_names("02", "2"), Ordering::Equal);
        // BookStack compares numeric-equal names ("2" vs "02") as tied, so a prior pass keeps its order.
        let mut tied = vec![
            entity(EntityType::Page, "02", 2, 2)?,
            entity(EntityType::Page, "2", 1, 1)?,
        ];
        sort(
            &mut tied,
            &[SortRuleOperation::CreatedDateAsc, SortRuleOperation::NameAsc],
        );
        assert_eq!(
            tied.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["2", "02"]
        );
        assert_eq!(
            compare_names("9007199254740992", "9007199254740993"),
            Ordering::Less
        );
        assert_eq!(numeric("10"), numeric("10a"));
        Ok(())
    }

    #[test]
    fn exact_operations_and_comparison_directions() -> DomainResult<()> {
        let chapter = entity(EntityType::Chapter, "2.5 Section", 1, 4)?;
        let page = entity(EntityType::Page, "11 Section", 2, 3)?;
        let cases = [
            Ordering::Greater,
            Ordering::Less,
            Ordering::Less,
            Ordering::Greater,
            Ordering::Less,
            Ordering::Greater,
            Ordering::Greater,
            Ordering::Less,
            Ordering::Less,
            Ordering::Greater,
        ];
        for (op, expected) in SortRuleOperation::ALL.into_iter().zip(cases) {
            assert_eq!(op.as_str().parse::<SortRuleOperation>()?, op);
            assert_eq!(op.compare(&chapter, &page), expected, "{}", op.as_str());
        }
        let accented = entity(EntityType::Page, "Éclair", 1, 1)?;
        let same = entity(EntityType::Page, "eclair", 1, 1)?;
        assert_eq!(
            SortRuleOperation::NameAsc.compare(&accented, &same),
            Ordering::Equal
        );
        assert_eq!(compare_names("10", "2"), Ordering::Greater);
        assert_eq!(compare_names("10 page", "2 page"), Ordering::Less);
        assert_eq!(compare_names("1e2", "30"), Ordering::Greater);
        let mut rows = vec![chapter, page];
        sort(
            &mut rows,
            &[SortRuleOperation::NameAsc, SortRuleOperation::ChaptersFirst],
        );
        assert_eq!(rows[0].key.kind, EntityType::Chapter);
        Ok(())
    }
}
