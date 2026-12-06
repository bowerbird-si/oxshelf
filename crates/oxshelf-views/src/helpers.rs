use crate::{IconRegistry, constants};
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

fn url(base: &str, path: &str) -> String {
    if url::Url::parse(path).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) {
        return path.to_owned();
    }
    format!("{base}/{}", path.trim_start_matches('/'))
}

fn asset(base: &str, version: &str, path: &str) -> String {
    let path = url(base, path);
    if version.is_empty() {
        return path;
    }
    let version = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("version", version)
        .finish();
    format!("{path}?{version}")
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
                let parent = current.and_then(|entity| entity.field("parent"));
                Ok(Value::Bool(
                    same_entity(args.first(), current) || same_entity(args.first(), parent.as_ref()),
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
                    url(text(args, 0), path)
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
                let suffix = text(args, 2);
                let path = if suffix.is_empty() {
                    path.to_owned()
                } else if suffix.starts_with(['?', '#']) {
                    format!("{path}{suffix}")
                } else {
                    format!(
                        "{}/{}",
                        path.trim_end_matches('/'),
                        suffix.trim_start_matches('/')
                    )
                };
                Ok(Value::string(url(text(args, 0), &path)))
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
