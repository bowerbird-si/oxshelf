//! Shared parsing and SQL application for the BookStack API listing convention.

use crate::config::OxShelfConfig;
use crate::db::{DbKind, QueryBuilder};
use serde::Serialize;

/// Comparison operators supported by BookStack listing filters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListingOperator {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Greater than.
    Gt,
    /// Less than.
    Lt,
    /// Greater than or equal.
    Gte,
    /// Less than or equal.
    Lte,
    /// SQL LIKE pattern, including wildcard characters.
    Like,
}

impl ListingOperator {
    fn parse(value: &str) -> Self {
        match value {
            "ne" => Self::Ne,
            "gt" => Self::Gt,
            "lt" => Self::Lt,
            "gte" => Self::Gte,
            "lte" => Self::Lte,
            "like" => Self::Like,
            _ => Self::Eq,
        }
    }

    fn sql(self) -> &'static str {
        match self {
            Self::Eq => " = ",
            Self::Ne => " != ",
            Self::Gt => " > ",
            Self::Lt => " < ",
            Self::Gte => " >= ",
            Self::Lte => " <= ",
            Self::Like => " LIKE ",
        }
    }
}

/// Resolved ordering of one allowlisted field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListingSort {
    column: &'static str,
    descending: bool,
}

/// A filter resolved against an endpoint's allowlist, with a bound value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListingFilter {
    field: &'static str,
    column: &'static str,
    operator: ListingOperator,
    value: String,
}

/// Endpoint-owned mappings from public field names to SQL column identifiers.
///
/// The first pair is the default sort. Supply only SQL literals from application code,
/// never request input, on the right-hand side.
///
/// ```
/// use oxshelf_core::listing::ListingSpec;
/// let spec = ListingSpec { fields: &[("id", "e.id")], filterable_fields: None };
/// ```
pub struct ListingSpec {
    /// Fields available for sorting, in default sort order.
    pub fields: &'static [(&'static str, &'static str)],
    /// Optional different allowlist for filters. When absent, uses `fields`.
    pub filterable_fields: Option<&'static [(&'static str, &'static str)]>,
}

/// Parsed listing instructions ready for the SQL query builder.
#[derive(Debug, Eq, PartialEq)]
pub struct ListingQuery {
    /// Number of results to return.
    pub count: u32,
    /// First result offset.
    pub offset: u64,
    sort: Option<ListingSort>,
    filters: Vec<ListingFilter>,
}

impl ListingQuery {
    /// Resolves decoded query pairs. Duplicate keys use their final scalar value.
    ///
    /// ```
    /// use oxshelf_core::{config::OxShelfConfig, listing::{ListingQuery, ListingSpec}};
    /// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("API_MAX_ITEM_COUNT", "10")])?;
    /// let spec = ListingSpec { fields: &[("id", "e.id")], filterable_fields: None };
    /// let listing = ListingQuery::parse(&config, &spec, [("count", "99"), ("filter[id:gt]", "2")]);
    /// assert_eq!(listing.count, 10);
    /// # Ok::<(), oxshelf_core::config::ConfigError>(())
    /// ```
    pub fn parse<'a>(
        config: &OxShelfConfig,
        spec: &ListingSpec,
        query: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let mut count = i64::from(config.api_default_item_count());
        let mut offset = 0;
        let mut sort = "";
        let mut filters = Vec::new();
        let mut filter_indices = std::collections::HashMap::new();
        for (key, value) in query {
            match key {
                "count" => {
                    let value = value.trim();
                    count = value
                        .parse::<i64>()
                        .ok()
                        .or_else(|| finite_number(value).map(|value| value as i64))
                        .unwrap_or(i64::from(config.api_default_item_count()));
                }
                "offset" => {
                    let value = value.trim();
                    offset = value
                        .parse::<u64>()
                        .ok()
                        .or_else(|| finite_number(value).map(|value| value as u64))
                        .unwrap_or_default();
                }
                "sort" => sort = value.trim(),
                "filter" => {
                    // Assigning a scalar to the parent key replaces a preceding PHP array.
                    filters.clear();
                    filter_indices.clear();
                }
                key => {
                    let Some(key) = key.strip_prefix("filter[").and_then(|s| s.strip_suffix(']')) else {
                        continue;
                    };
                    let mut parts = key.split(':');
                    let field = parts.next().unwrap_or_default().to_ascii_lowercase();
                    let Some((field, column)) = spec
                        .filterable_fields
                        .unwrap_or(spec.fields)
                        .iter()
                        .find(|(name, _)| *name == field)
                    else {
                        continue;
                    };
                    let operator = ListingOperator::parse(parts.next().unwrap_or_default());
                    let filter = ListingFilter {
                        field,
                        column,
                        operator,
                        value: value.trim().to_owned(),
                    };
                    if let Some(&index) = filter_indices.get(key) {
                        filters[index] = filter;
                    } else {
                        filter_indices.insert(key, filters.len());
                        filters.push(filter);
                    }
                }
            }
        }
        let name = sort.trim_start_matches(['+', '-', ' ']);
        let sort = spec
            .fields
            .iter()
            .find(|(field, _)| *field == name)
            .or_else(|| spec.fields.first())
            .map(|(_, column)| ListingSort {
                column,
                descending: sort.starts_with('-'),
            });
        Self {
            count: count.clamp(1, i64::from(config.api_max_item_count())) as u32,
            offset,
            sort,
            filters,
        }
    }

    /// Appends bound predicates to a query that already has a WHERE condition.
    ///
    /// Apply to both the row query and its total-count query.
    pub fn push_filters(&self, query: &mut QueryBuilder) {
        for filter in &self.filters {
            query
                .push(" AND ")
                .push(filter.column)
                .push(filter.operator.sql())
                .push_bind(filter.value.clone());
        }
    }

    pub(crate) fn push_filters_for(&self, query: &mut QueryBuilder, kind: DbKind) {
        for filter in &self.filters {
            query.push(" AND ");
            if filter.field.ends_with("_at") && filter.operator != ListingOperator::Like {
                if let Some(value) = listing_timestamp(&filter.value) {
                    query
                        .push(filter.column)
                        .push(filter.operator.sql())
                        .push_bind(value);
                } else {
                    query.push("FALSE");
                }
            } else if kind.mysql_family() {
                query
                    .push(filter.column)
                    .push(filter.operator.sql())
                    .push_bind(&filter.value);
            } else if filter.operator == ListingOperator::Like {
                query
                    .push("LOWER(CAST(")
                    .push(filter.column)
                    .push(" AS TEXT)) LIKE LOWER(")
                    .push_bind(&filter.value)
                    .push(")");
            } else if matches!(filter.field, "draft" | "template" | "external" | "mfa_enforced") {
                let value = match filter.value.to_ascii_lowercase().as_str() {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => {
                        query.push("FALSE");
                        continue;
                    }
                };
                query
                    .push(filter.column)
                    .push(filter.operator.sql())
                    .push_bind(value);
            } else if filter.field == "id"
                || (filter.field.ends_with("_id") && filter.field != "external_auth_id")
                || filter.field.ends_with("_count")
                || matches!(
                    filter.field,
                    "created_by"
                        | "updated_by"
                        | "owned_by"
                        | "deleted_by"
                        | "uploaded_to"
                        | "priority"
                        | "order"
                        | "size"
                        | "usages"
                        | "values"
                )
            {
                if let Ok(value) = filter.value.parse::<i64>() {
                    query
                        .push(filter.column)
                        .push(filter.operator.sql())
                        .push_bind(value);
                } else if let Some(value) = finite_number(&filter.value) {
                    query
                        .push(filter.column)
                        .push(filter.operator.sql())
                        .push_bind(value);
                } else {
                    query.push("FALSE");
                }
            } else if filter.field == "external_auth_id" {
                query
                    .push(filter.column)
                    .push(filter.operator.sql())
                    .push_bind(&filter.value);
            } else {
                query
                    .push("LOWER(")
                    .push(filter.column)
                    .push(")")
                    .push(filter.operator.sql())
                    .push("LOWER(")
                    .push_bind(&filter.value)
                    .push(")");
            }
        }
    }

    /// Appends ordering, limit, and offset to the row query only.
    ///
    /// ```
    /// # fn example(listing: &oxshelf_core::listing::ListingQuery) {
    /// let mut query = oxshelf_core::db::QueryBuilder::new("SELECT id FROM books");
    /// listing.push_page(&mut query);
    /// # }
    /// ```
    pub fn push_page(&self, query: &mut QueryBuilder) {
        self.push_page_for(query, DbKind::MySql);
    }

    pub(crate) fn push_page_for(&self, query: &mut QueryBuilder, kind: DbKind) {
        if let Some(sort) = self.sort {
            query
                .push(" ORDER BY ")
                .push(sort.column)
                .push(if sort.descending { kind.desc() } else { kind.asc() });
        }
        query
            .push(" LIMIT ")
            .push_bind(self.count)
            .push(" OFFSET ")
            .push_bind(self.offset);
    }
}

fn listing_timestamp(value: &str) -> Option<time::OffsetDateTime> {
    use time::{
        Date, OffsetDateTime, PrimitiveDateTime, format_description::well_known::Rfc3339,
        macros::format_description,
    };
    OffsetDateTime::parse(value, &Rfc3339)
        .or_else(|_| OffsetDateTime::parse(&value.replacen(' ', "T", 1), &Rfc3339))
        .ok()
        .or_else(|| {
            PrimitiveDateTime::parse(
                value,
                format_description!("[year]-[month]-[day] [hour]:[minute]:[second][optional [.[subsecond]]]"),
            )
            .ok()
            .map(PrimitiveDateTime::assume_utc)
        })
        .or_else(|| {
            Date::parse(value, format_description!("[year]-[month]-[day]"))
                .ok()
                .map(|date| date.midnight().assume_utc())
        })
}

fn finite_number(value: &str) -> Option<f64> {
    value.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// API response containing the page and the total matching rows before paging.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ListingPage<T> {
    /// Rows in this page.
    pub data: Vec<T>,
    /// Total rows matching the same filters and permissions.
    pub total: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: ListingSpec = ListingSpec {
        fields: &[("id", "e.id"), ("name", "e.name")],
        filterable_fields: Some(&[("id", "e.id")]),
    };

    #[test]
    fn paging_and_sorting() -> Result<(), crate::config::ConfigError> {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("API_MAX_ITEM_COUNT", "50")])?;
        for (key, expected, column, descending) in [
            ("", 50, "e.id", false),
            ("+name", 50, "e.name", false),
            (" name", 50, "e.name", false),
            ("  -name  ", 50, "e.name", true),
            (" -unknown  ", 50, "e.id", true),
        ] {
            let listing = ListingQuery::parse(&config, &SPEC, [("sort", key), ("offset", "-4")]);
            assert_eq!(listing.count, expected);
            assert_eq!(listing.offset, 0);
            assert_eq!(listing.sort, Some(ListingSort { column, descending }));
        }
        for (count, offset, expected) in [
            ("-2", "123", (1, 123)),
            ("2.5", "3.5", (2, 3)),
            ("-1", "-1", (1, 0)),
            ("NaN", "inf", (50, 0)),
            ("bogus", "bogus", (50, 0)),
        ] {
            let listing = ListingQuery::parse(&config, &SPEC, [("count", count), ("offset", offset)]);
            assert_eq!((listing.count, listing.offset), expected);
        }
        Ok(())
    }

    #[test]
    fn filters_are_allowlisted_and_bound() -> Result<(), crate::config::ConfigError> {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("API_DEFAULT_ITEM_COUNT", "20")])?;
        let listing = ListingQuery::parse(
            &config,
            &SPEC,
            [
                ("filter[ID:eq]", "1"),
                ("filter[id:ne]", "2"),
                ("filter[id:gt]", "3"),
                ("filter[id:lt]", "4"),
                ("filter[id:gte]", "5"),
                ("filter[id:lte]", "6"),
                ("filter[id:like]", "7%"),
                ("filter[id:unknown]", "' OR 1=1"),
                ("filter[name]", "not filterable"),
                ("filter[bogus]", "unrecognized"),
                ("filter[ID:eq]", " 	9  "),
            ],
        );
        assert_eq!(listing.filters.len(), 8);
        assert_eq!(listing.filters[0].value, "9");
        assert_eq!(listing.count, 20);
        let mut sql = QueryBuilder::new("SELECT e.id FROM entities e WHERE 1=1");
        listing.push_filters(&mut sql);
        listing.push_page(&mut sql);
        assert_eq!(
            sql.sql(),
            "SELECT e.id FROM entities e WHERE 1=1 AND e.id = ? AND e.id != ? AND e.id > ? AND e.id < ? AND e.id >= ? AND e.id <= ? AND e.id LIKE ? AND e.id = ? ORDER BY e.id ASC LIMIT ? OFFSET ?"
        );
        Ok(())
    }
}
