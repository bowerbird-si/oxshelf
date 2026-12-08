use super::index::{DELIMITERS, SOFT};
use regex::Regex;
use std::{fmt, sync::LazyLock};

#[derive(Clone, Debug)]
pub(super) struct OptionValue {
    pub value: String,
    pub negated: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Filter {
    pub key: String,
    pub option: OptionValue,
}

/// Parsed terms, exact phrases, tags and named filters from a BookStack search.
///
/// ```
/// use oxshelf_core::search::SearchOptions;
/// let options = SearchOptions::parse(r#"wiki -"obsolete manual" [status=ready]"#, true);
/// assert_eq!(options.counts(), [1, 1, 1, 0]);
/// ```
#[derive(Default, Debug)]
pub struct SearchOptions {
    pub(super) terms: Vec<String>,
    pub(super) exacts: Vec<OptionValue>,
    pub(super) tags: Vec<OptionValue>,
    pub(super) filters: Vec<Filter>,
}

static EXACT: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#"(-?)"((?:\\.|[^"\\])*)""#).ok());
static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(-?)\[((?:\\.|[^\]\\\r\n])*)\]").ok());
static FILTER: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(-?)\{((?:\\.|[^}\\\r\n])*)\}").ok());
static OPERATOR: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"<=|>=|!=|=|<|>|like").ok());

fn decode_escapes(text: &str) -> String {
    let mut chars = text.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
        } else if let Some(escaped) = chars.next() {
            out.push(escaped);
        }
    }
    out
}

fn decode_brace_escapes(text: &str, close: char) -> String {
    let mut chars = text.chars().peekable();
    let mut decoded = String::new();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(|next| *next == close || *next == '\\') {
            if let Some(next) = chars.next() {
                decoded.push(next);
            }
        } else {
            decoded.push(c);
        }
    }
    decoded
}

fn value(value: &str, negated: bool) -> OptionValue {
    OptionValue {
        value: value.to_owned(),
        negated,
    }
}

impl Filter {
    fn parse(text: &str, negated: bool) -> Self {
        let (key, val) = text.split_once(':').unwrap_or((text, ""));
        Self {
            key: key.to_owned(),
            option: value(val, negated),
        }
    }
}

impl SearchOptions {
    /// Parses the compact query syntax. Pass `true` for signed-in limits.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::search::SearchOptions::parse("one two", false).counts()[0], 2);
    /// ```
    pub fn parse(query: &str, signed_in: bool) -> Self {
        let mut options = Self::default();
        options.add_string(query);
        options.limit(signed_in);
        options
    }

    /// Parses form-urlencoded pairs in wire order, keeping repeated array fields.
    ///
    /// ```
    /// use oxshelf_core::search::SearchOptions;
    /// let opts = SearchOptions::from_pairs([("APP_ENV", "local"), ("search", "one"), ("types[]", "page")], false);
    /// assert_eq!(opts.counts(), [1, 0, 0, 1]);
    /// ```
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>, signed_in: bool) -> Self {
        let mut term = None;
        let mut search = None;
        let mut extras = "";
        let mut types = Vec::new();
        let mut filters: Vec<(&str, &str)> = Vec::new();
        let mut advanced = Self::default();
        for (key, input) in pairs {
            match key {
                "term" => term = Some(input),
                "search" => search = Some(input),
                "extras" => extras = input,
                "types[]" => types.push(input),
                "exact[]" if !matches!(input, "" | "0") => advanced.exacts.push(value(input, false)),
                "tags[]" if !matches!(input, "" | "0") => advanced.tags.push(value(input, false)),
                _ => {
                    if let Some(name) = key.strip_prefix("filters[").and_then(|k| k.strip_suffix(']')) {
                        if let Some(existing) = filters.iter_mut().find(|f| f.0 == name) {
                            existing.1 = input;
                        } else {
                            filters.push((name, input));
                        }
                    }
                }
            }
        }
        if let Some(term) = term {
            return Self::parse(term, signed_in);
        }
        let Some(search) = search else {
            return Self::default();
        };
        let mut result = Self::default();
        result.add_standard(search);
        result.exacts.append(&mut advanced.exacts);
        result.tags = advanced.tags;
        for (name, val) in filters {
            let date_filter = matches!(
                name,
                "created_after" | "created_before" | "updated_after" | "updated_before"
            );
            if !val.is_empty() && (val != "0" || date_filter) {
                result.filters.push(Filter {
                    key: name.to_owned(),
                    option: value(if val == "true" { "" } else { val }, false),
                });
            }
        }
        if !types.is_empty() && types.len() < 4 {
            result.filters.push(Filter {
                key: "type".into(),
                option: value(&types.join("|"), false),
            });
        }
        result.add_string(extras);
        result.limit(signed_in);
        result
    }

    fn add_string(&mut self, query: &str) {
        let mut query = std::borrow::Cow::Borrowed(query);
        for (regex, category) in [(&EXACT, "exact"), (&TAG, "tag"), (&FILTER, "filter")] {
            let Some(regex) = regex.as_ref() else { continue };
            for cap in regex.captures_iter(&query) {
                let Some(text) = cap.get(2).map(|m| m.as_str()) else {
                    continue;
                };
                let negated = cap.get(1).is_some_and(|m| m.as_str() == "-");
                match category {
                    "exact" => {
                        let decoded = decode_escapes(text);
                        if !matches!(decoded.as_str(), "" | "0") {
                            self.exacts.push(value(&decoded, negated));
                        }
                    }
                    "tag" => self.tags.push(value(&decode_brace_escapes(text, ']'), negated)),
                    _ => self
                        .filters
                        .push(Filter::parse(&decode_brace_escapes(text, '}'), negated)),
                }
            }
            if regex.is_match(&query) {
                query = std::borrow::Cow::Owned(regex.replace_all(&query, "").into_owned());
            }
        }
        self.add_standard(&query);
    }

    fn add_standard(&mut self, query: &str) {
        for part in query.split(' ').filter(|s| !matches!(*s, "" | "0")) {
            if part.chars().any(|c| DELIMITERS.contains(c) && !SOFT.contains(c)) {
                self.exacts.push(value(part, false));
            } else {
                self.terms.push(part.to_owned());
            }
        }
    }

    fn limit(&mut self, signed_in: bool) {
        let [terms, exacts, tags, filters] = if signed_in { [10, 4, 8, 10] } else { [5, 2, 4, 5] };
        self.terms.truncate(terms);
        self.exacts.truncate(exacts);
        self.tags.truncate(tags);
        self.filters.truncate(filters);
    }

    /// Projects the query into advanced-form fields, preserving unsupported or negated options in extras.
    ///
    /// ```
    /// let options = oxshelf_core::search::SearchOptions::parse("wiki", false);
    /// assert_eq!(options.form_fields()[0], ("search".to_owned(), "wiki".to_owned()));
    /// ```
    pub fn form_fields(&self) -> Vec<(String, String)> {
        let mut fields = vec![("search".into(), self.terms.join(" "))];
        let mut extras = Self::default();
        for exact in &self.exacts {
            if exact.negated {
                extras.exacts.push(exact.clone());
            } else {
                fields.push(("exact[]".into(), exact.value.clone()));
            }
        }
        for tag in &self.tags {
            if tag.negated {
                extras.tags.push(tag.clone());
            } else {
                fields.push(("tags[]".into(), tag.value.clone()));
            }
        }
        for f in &self.filters {
            let val = &f.option.value;
            if !f.option.negated && f.key == "type" {
                fields.extend(val.split('|').map(|s| ("types[]".into(), s.to_owned())));
            } else if !f.option.negated
                && matches!(
                    f.key.as_str(),
                    "created_after"
                        | "created_before"
                        | "updated_after"
                        | "updated_before"
                        | "viewed_by_me"
                        | "not_viewed_by_me"
                        | "is_restricted"
                        | "is_template"
                        | "created_by"
                        | "updated_by"
                        | "owned_by"
                        | "in_title"
                        | "in_body"
                        | "sort_by"
                )
            {
                fields.push((
                    format!("filters[{}]", f.key),
                    if val.is_empty() {
                        "true".into()
                    } else {
                        val.clone()
                    },
                ));
            } else {
                extras.filters.push(f.clone());
            }
        }
        fields.push(("extras".into(), extras.to_string()));
        fields
    }

    /// Enforces a fixed selector type list, ignoring conflicting filters supplied by the caller.
    ///
    /// ```
    /// use oxshelf_core::{models::EntityType, search::SearchOptions};
    /// let options = SearchOptions::parse("wiki {type:book}", false).for_types(&[EntityType::Page]);
    /// assert_eq!(options.to_string(), "wiki {type:page}");
    /// ```
    pub fn for_types(mut self, kinds: &[crate::models::EntityType]) -> Self {
        self.filters.retain(|f| f.key != "type");
        let kinds = kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>().join("|");
        self.filters.push(Filter {
            key: "type".into(),
            option: value(&kinds, false),
        });
        self
    }

    /// Returns option counts, ordered as terms, exacts, tags and filters.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::search::SearchOptions::default().counts(), [0; 4]);
    /// ```
    pub fn counts(&self) -> [usize; 4] {
        [
            self.terms.len(),
            self.exacts.len(),
            self.tags.len(),
            self.filters.len(),
        ]
    }

    /// Splits a raw tag filter expression into `(name, sql_operator, value)`.
    ///
    /// ```
    /// use oxshelf_core::search::SearchOptions;
    /// assert_eq!(SearchOptions::parse_tag_filter("priority>=2"), ("priority", ">=", "2"));
    /// ```
    pub fn parse_tag_filter(tag: &str) -> (&str, &'static str, &str) {
        tag_parts(tag)
    }
}

impl fmt::Display for SearchOptions {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = self.terms.clone();
        let sign = |negated| if negated { "-" } else { "" };
        parts.extend(self.exacts.iter().map(|o| {
            format!(
                r#"{}"{}""#,
                sign(o.negated),
                o.value.replace('\\', "\\\\").replace('"', "\\\"")
            )
        }));
        parts.extend(self.tags.iter().map(|o| {
            format!(
                "{}[{}]",
                sign(o.negated),
                o.value.replace('\\', "\\\\").replace(']', "\\]")
            )
        }));
        parts.extend(self.filters.iter().map(|f| {
            let colon = if f.option.value.is_empty() { "" } else { ":" };
            format!(
                "{}{{{}{colon}{}}}",
                sign(f.option.negated),
                f.key,
                f.option.value.replace('\\', "\\\\").replace('}', "\\}")
            )
        }));
        out.write_str(&parts.join(" "))
    }
}

pub(super) fn tag_parts(tag: &str) -> (&str, &'static str, &str) {
    if let Some(found) = OPERATOR.as_ref().and_then(|re| re.find(tag)) {
        let right = tag[found.end()..].trim();
        if !right.is_empty() {
            let op = match found.as_str() {
                "<=" => "<=",
                ">=" => ">=",
                "!=" => "!=",
                "<" => "<",
                ">" => ">",
                "like" => "LIKE",
                _ => "=",
            };
            return (tag[..found.start()].trim(), op, right);
        }
        return (tag[..found.start()].trim(), "=", "");
    }
    (tag.trim(), "=", "")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn advanced_queries_and_limits() {
        for (member, expected) in [(true, [10, 4, 8, 10]), (false, [5, 2, 4, 5])] {
            let query = "one \"two words\" [tag] {in_body:body} ".repeat(20);
            assert_eq!(SearchOptions::parse(&query, member).counts(), expected);
        }
        let parsed = SearchOptions::from_pairs(
            [
                ("search", "vite v1.2"),
                ("types[]", "page"),
                ("exact[]", "citation"),
                ("filters[is_template]", "true"),
                ("extras", r#"-"a\"b" -[some\]tag] -{in_name:old}"#),
            ],
            true,
        );
        assert_eq!(parsed.counts(), [2, 2, 1, 3]);
        assert_eq!(parsed.exacts[1].value, "a\"b");
        assert!(parsed.exacts[1].negated);
        assert_eq!(parsed.tags[0].value, "some]tag");
        assert_eq!(parsed.filters[1].option.value, "page");
    }

    #[test]
    fn advanced_form_keeps_zero_dates_but_not_false_checkboxes() {
        let parsed = SearchOptions::from_pairs(
            [
                ("search", ""),
                ("filters[created_after]", "0"),
                ("filters[created_before]", "0"),
                ("filters[updated_after]", "0"),
                ("filters[updated_before]", "0"),
                ("filters[is_template]", "0"),
            ],
            true,
        );
        assert_eq!(parsed.filters.len(), 4);
        assert!(parsed.filters.iter().all(|f| f.option.value == "0"));
    }

    #[test]
    fn tag_operators() {
        for (input, op) in [
            ("=", "="),
            ("!=", "!="),
            (">", ">"),
            ("<", "<"),
            (">=", ">="),
            ("<=", "<="),
            ("like", "LIKE"),
        ] {
            assert_eq!(tag_parts(&format!("size{input}12")), ("size", op, "12"));
        }
    }
}
