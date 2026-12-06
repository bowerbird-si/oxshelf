use crate::{DEFAULT_ASSET_VERSION, IconRegistry, constants};
use oxblade::{
    encode::escape_html_bytes,
    engine::EnvironmentBuilder,
    error::{Error, ErrorKind, Result},
    loader::Loader,
    value::Value,
};
use oxblade_icons::Attributes;
use std::sync::Arc;

pub(crate) fn fault(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Render, message, None)
}

fn text<'a>(args: &'a [Value<'_>], index: usize) -> &'a str {
    args.get(index).and_then(Value::as_str).unwrap_or_default()
}

fn lookup<'a>(args: &[Value<'a>]) -> Result<Value<'a>> {
    Ok(args
        .first()
        .and_then(|map| map.field(text(args, 1)))
        .or_else(|| args.get(2).cloned())
        .unwrap_or(Value::Null))
}

fn clean_url_text(path: &str) -> bool {
    path.trim() == path && !path.chars().any(|ch| ch == '\\' || ch.is_control())
}

fn split_url_tail(path: &str) -> (&str, &str) {
    path.split_at(path.find(['?', '#']).unwrap_or(path.len()))
}

fn valid_internal(path: &str) -> bool {
    let (route, _) = split_url_tail(path);
    clean_url_text(path)
        && !route.starts_with("//")
        && !route.split('/').next().is_some_and(|part| part.contains(':'))
        && route.split('/').all(|segment| {
            let mut rest = segment.as_bytes();
            let mut dots = 0;
            let mut only_dots = true;
            while let Some((&first, remaining)) = rest.split_first() {
                let (byte, consumed) = match (first, remaining) {
                    (b'%', [high, low, ..]) => {
                        let decoded = char::from(*high).to_digit(16).zip(char::from(*low).to_digit(16));
                        match decoded {
                            Some((high, low)) => (high * 16 + low, 2),
                            None => (u32::from(first), 0),
                        }
                    }
                    _ => (u32::from(first), 0),
                };
                if matches!(byte, 0..=31 | 47 | 92 | 127) {
                    return false;
                }
                only_dots &= byte == u32::from(b'.');
                dots += usize::from(byte == u32::from(b'.'));
                rest = &remaining[consumed..];
            }
            !(only_dots && matches!(dots, 1 | 2))
        })
}

fn url(base: &str, path: &str) -> String {
    // Use only the mount path from APP_URL for same-origin links.
    let absolute = url::Url::parse(base).ok().filter(url::Url::has_host);
    let mount = absolute
        .as_ref()
        .map_or(base, url::Url::path)
        .trim_end_matches('/');
    let mount = if mount.starts_with('/') && valid_internal(mount) {
        mount
    } else {
        ""
    };
    if !valid_internal(path) {
        // Never fall back to an empty (current-document) form action.
        return format!("{mount}/");
    }
    let (route, tail) = split_url_tail(path);
    // The route is application-relative even if its first segments match the mount.
    let route = route.trim_start_matches('/');
    let mut result = format!("{mount}/");
    let mut segments = route.split('/').filter(|part| !part.is_empty()).peekable();
    while let Some(segment) = segments.next() {
        result.push_str(segment);
        if segments.peek().is_some() || route.ends_with('/') {
            result.push('/');
        }
    }
    result.push_str(tail);
    result
}

fn external_url(base: &str, path: &str) -> String {
    if clean_url_text(path)
        && let Some((scheme, _)) = path.split_once("://")
        && (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && let Ok(parsed) = url::Url::parse(path)
        && parsed.has_host()
        && parsed.username().is_empty()
        && parsed.password().is_none()
    {
        return parsed.into();
    }
    url(base, path)
}

fn asset(base: &str, version: &str, path: &str) -> String {
    let path = url(base, path);
    let version = if version.is_empty() {
        DEFAULT_ASSET_VERSION
    } else {
        version
    };
    let version = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("version", version)
        .finish();
    let (query, fragment) = path.split_at(path.find('#').unwrap_or(path.len()));
    let separator = if query.contains('?') { '&' } else { '?' };
    format!("{query}{separator}{version}{fragment}")
}

fn int(value: &Value<'_>) -> Option<i64> {
    match value.scalar() {
        Value::Int(n) => Some(n),
        other => other.as_str()?.parse().ok(),
    }
}

fn same_entity(first: Option<&Value<'_>>, second: Option<&Value<'_>>) -> bool {
    let identity = |value: Option<&Value<'_>>| {
        let entity = value?;
        let kind = entity.field("type")?;
        let id = entity.field("id")?;
        Some((kind.as_str()?.to_owned(), int(&id)?))
    };
    identity(first).is_some_and(|id| Some(id) == identity(second))
}

pub(crate) fn register<L: Loader>(
    builder: EnvironmentBuilder<L>,
    icons: IconRegistry,
) -> Result<EnvironmentBuilder<L>> {
    let builder = oxblade_icons::blade::register(builder, icons.shared())?;
    let icon = move |args: &[Value<'_>]| {
        let name = text(args, 0);
        let mut attrs = Attributes::new();
        if let Some(fields) = args.get(1) {
            for (key, value) in fields.entries(16)? {
                let key = key.display()?;
                if !matches!(
                    key.as_str(),
                    "class" | "style" | "refs" | "aria-label" | "aria-hidden"
                ) {
                    return Err(fault("unsupported icon attribute"));
                }
                attrs = attrs.set(key, value.display()?);
            }
        }
        let html = icons
            .render(name, attrs)
            .map_err(|error| fault(error.to_string()))?;
        Ok(html)
    };
    let builder = builder
        .helper("icon", Arc::new(move |args| icon(args).map(Value::html)))
        .helper(
            "url",
            Arc::new(|args| Ok(Value::string(url(text(args, 0), text(args, 1))))),
        )
        .helper(
            "external_url",
            Arc::new(|args| Ok(Value::string(external_url(text(args, 0), text(args, 1))))),
        )
        .helper(
            "versioned_asset",
            Arc::new(|args| Ok(Value::string(asset(text(args, 0), text(args, 1), text(args, 2))))),
        )
        .helper("setting", Arc::new(lookup))
        .helper("preference", Arc::new(lookup))
        .helper(
            "integer_setting",
            Arc::new(|args| {
                let value = lookup(args)?;
                let fallback = args.get(2).and_then(int).unwrap_or_default();
                let min = args.get(3).and_then(int).unwrap_or(i64::MIN);
                let max = args.get(4).and_then(int).unwrap_or(i64::MAX).max(min);
                Ok(Value::Int(int(&value).unwrap_or(fallback).clamp(min, max)))
            }),
        )
        .helper(
            "permission",
            Arc::new(|args| Ok(Value::string(constants::permission(text(args, 0)).to_owned()))),
        )
        .helper(
            "supported_editor",
            Arc::new(|args| {
                Ok(Value::string(match text(args, 0) {
                    "markdown" => "markdown",
                    "wysiwyg2024" => "wysiwyg2024",
                    _ => "wysiwyg",
                }))
            }),
        )
        .helper(
            "page_editor_type",
            Arc::new(|args| {
                Ok(Value::string(
                    constants::page_editor_type(text(args, 0)).to_owned(),
                ))
            }),
        )
        .helper(
            "is_empty",
            Arc::new(|args| {
                let empty = match args.first().map(Value::scalar) {
                    None | Some(Value::Null) => true,
                    Some(Value::Str(s)) => s.is_empty(),
                    Some(Value::Json(serde_json::Value::Object(o))) => o.is_empty(),
                    Some(Value::Json(serde_json::Value::Array(a))) => a.is_empty(),
                    Some(Value::List(list)) => list.is_empty(),
                    Some(Value::Map(map)) => map.is_empty(),
                    _ => false,
                };
                Ok(Value::Bool(empty))
            }),
        )
        .helper(
            "first_key",
            Arc::new(|args| {
                let Some(map) = args.first() else {
                    return Ok(Value::Null);
                };
                Ok(map
                    .entries(64)?
                    .into_iter()
                    .next()
                    .map_or(Value::Null, |(key, _)| key))
            }),
        )
        .helper(
            "append_items",
            Arc::new(|args| {
                let mut list = Vec::new();
                for collection in args {
                    list.extend(collection.entries(2_000)?.into_iter().map(|(_, value)| value));
                }
                Ok(Value::List(list))
            }),
        )
        .helper(
            "matches",
            Arc::new(|args| Ok(Value::Bool(same_entity(args.first(), args.get(1))))),
        )
        .helper(
            "matches_or_contains",
            Arc::new(|args| {
                let current = args.get(1);
                let entity = args.first();
                let kind = entity.and_then(|entity| entity.field("type"));
                let ancestor = match kind.as_ref().and_then(Value::as_str) {
                    Some("chapter") => "chapter",
                    Some("book") => "book",
                    _ => "parent",
                };
                let matches_field = |field| {
                    let relative = current.and_then(|current| current.field(field));
                    same_entity(entity, relative.as_ref())
                };
                Ok(Value::Bool(
                    same_entity(entity, current) || matches_field("parent") || matches_field(ancestor),
                ))
            }),
        )
        .helper("config", Arc::new(lookup))
        .helper(
            "current_user",
            Arc::new(|args| Ok(args.first().cloned().unwrap_or(Value::Null))),
        )
        .helper(
            "trusted_html",
            Arc::new(|args| Ok(Value::html(text(args, 0).to_owned()))),
        )
        .helper(
            "css_url",
            Arc::new(|args| {
                let path = text(args, 1);
                let result = if path.is_empty() {
                    String::new()
                } else {
                    external_url(text(args, 0), path)
                };
                Ok(Value::string(
                    result
                        .replace('\\', "%5C")
                        .replace('\'', "%27")
                        .replace(['\n', '\r', '\x0c'], ""),
                ))
            }),
        )
        .helper(
            "theme",
            Arc::new(|args| {
                Ok(lookup(args)?
                    .as_str()
                    .map(|value| Value::html(value.to_owned()))
                    .unwrap_or_else(|| Value::html("")))
            }),
        )
        .helper(
            "user_can",
            Arc::new(|args| {
                let ability = text(args, 1);
                let key = match args.get(2) {
                    Some(entity) => match (entity.field("type"), entity.field("id")) {
                        (Some(kind), Some(id)) if !id.is_null() && kind.as_str().is_some() => {
                            format!("{ability}:{}:{}", kind.display()?, id.display()?)
                        }
                        _ => return Ok(Value::Bool(false)),
                    },
                    None => ability.to_owned(),
                };
                let allowed = args.first().and_then(|map| map.field(&key));
                Ok(Value::Bool(allowed.is_some_and(|value| {
                    matches!(value.scalar(), Value::Bool(true))
                })))
            }),
        )
        .helper(
            "method_field",
            Arc::new(|args| {
                let method = text(args, 0);
                if !matches!(method, "PUT" | "PATCH" | "DELETE" | "put" | "patch" | "delete") {
                    return Err(fault("invalid form method"));
                }
                Ok(Value::html(format!(
                    r#"<input type="hidden" name="_method" value="{}">"#,
                    method.to_ascii_uppercase()
                )))
            }),
        )
        .helper(
            "title",
            Arc::new(|args| {
                let mut first = true;
                let mut out = String::new();
                for c in text(args, 0).chars() {
                    if first {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    first = c.is_whitespace();
                }
                Ok(Value::string(out))
            }),
        )
        .helper(
            "limit",
            Arc::new(|args| {
                let limit = match args.get(1).map(Value::scalar) {
                    Some(Value::Int(n)) => usize::try_from(n).unwrap_or_default(),
                    _ => 100,
                };
                let value = text(args, 0);
                Ok(Value::string(match value.char_indices().nth(limit) {
                    Some((cut, _)) => format!(
                        "{}{}",
                        value[..cut].trim_end(),
                        args.get(2).and_then(Value::as_str).unwrap_or("...")
                    ),
                    None => value.to_owned(),
                }))
            }),
        )
        .helper(
            "entity_url",
            Arc::new(|args| {
                let path = args.get(1).and_then(|entity| entity.field("url"));
                let Some(path) = path.as_ref().and_then(Value::as_str) else {
                    return Ok(Value::Null);
                };
                let base = text(args, 0);
                let suffix = text(args, 2);
                if !valid_internal(path) || !valid_internal(suffix) {
                    return Ok(Value::string(url(base, "/")));
                }
                let (route, tail) = split_url_tail(path);
                let path = if suffix.is_empty() {
                    path.to_owned()
                } else if suffix.starts_with(['?', '#']) {
                    format!("{route}{suffix}")
                } else {
                    let (extra, extra_tail) = split_url_tail(suffix);
                    let tail = if extra_tail.is_empty() { tail } else { extra_tail };
                    format!(
                        "{}/{}{tail}",
                        route.trim_end_matches('/'),
                        extra.trim_start_matches('/')
                    )
                };
                Ok(Value::string(url(base, &path)))
            }),
        )
        .helper(
            "flash_html",
            Arc::new(|args| {
                let value = text(args, 0);
                Ok(Value::html(
                    escape_html_bytes(value.as_bytes(), true)
                        .replace("\r\n", "\n")
                        .replace(['\r', '\n'], "<br>\n"),
                ))
            }),
        );
    builder.directive_helper("icon", false)
}

#[cfg(test)]
mod tests {
    use super::{asset, external_url, url};

    #[test]
    fn internal_urls_confine_paths_to_the_configured_mount() {
        for (base, mount) in [
            ("", ""),
            ("/", ""),
            ("/kb", "/kb"),
            ("https://app.example.test/kb/", "/kb"),
        ] {
            for invalid in [
                "https://evil.test/",
                "http://evil.test/",
                "//evil.test/",
                "..\\evil.test",
                "javascript:alert(1)",
                "/kb/../outside",
                "/kb/./inside",
                "/kb/%2e%2E/outside",
                "/kb/.%2e/outside",
                "/%2f%2fevil.test",
                "/books/%5cevil.test",
                "/books/%00",
                "/books\t/hidden",
                " /books",
            ] {
                assert_eq!(url(base, invalid), format!("{mount}/"), "{invalid:?}");
            }
            assert_eq!(
                url(base, "/books//guide/?next=%2F%2Fexample.test#title"),
                format!("{mount}/books/guide/?next=%2F%2Fexample.test#title")
            );
        }
        assert_eq!(url("/kb", "/kb/books"), "/kb/kb/books");
        assert_eq!(url("/kb", "/kb?x=3"), "/kb/kb?x=3");
        assert_eq!(url("/kb", "/kb2"), "/kb/kb2");
        assert_eq!(url("https://app.example.test/kb", "/kb/books"), "/kb/kb/books");
        assert_eq!(url("http://localhost//example.test", "/books"), "/books");
    }

    #[test]
    fn route_matching_the_mount_is_not_stripped() {
        assert_eq!(url("http://localhost/books", "/books"), "/books/books");
    }

    #[test]
    fn versioned_asset_preserves_query_and_fragment() {
        for (path, expected) in [
            ("dist/styles.css", "/dist/styles.css?version=v26.09.3"),
            (
                "dist/styles.css?theme=dark",
                "/dist/styles.css?theme=dark&version=v26.09.3",
            ),
            ("dist/styles.css#print", "/dist/styles.css?version=v26.09.3#print"),
            (
                "dist/styles.css?theme=dark#print",
                "/dist/styles.css?theme=dark&version=v26.09.3#print",
            ),
        ] {
            assert_eq!(asset("", "v26.09.3", path), expected);
        }
    }

    #[test]
    fn external_urls_require_explicit_http_or_https() {
        assert_eq!(
            external_url("/kb", "https://cdn.example.test/logo.png"),
            "https://cdn.example.test/logo.png"
        );
        assert_eq!(
            external_url("/kb", "http://cdn.example.test/logo.png"),
            "http://cdn.example.test/logo.png"
        );
        assert_eq!(external_url("/kb", "/uploads/logo.png"), "/kb/uploads/logo.png");
        for invalid in ["//evil.test", "javascript:alert(1)", "data:image/svg+xml,test"] {
            assert_eq!(external_url("/kb", invalid), "/kb/");
        }
    }
}
