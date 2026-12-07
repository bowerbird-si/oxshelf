use super::{ApiError, ApiRequest, ApiResult};
use serde_json::{Map, Value, json};

pub(super) fn query_value(request: &ApiRequest<'_>, name: &str) -> Option<Value> {
    let mut value = None;
    for (key, entry) in request.query.iter() {
        if key == name {
            value = Some(json!(entry));
        } else if key.strip_prefix(name).is_some_and(|key| key.starts_with('[')) {
            value = Some(json!([]));
        }
    }
    value
}

pub(super) fn body(request: &ApiRequest<'_>) -> ApiResult<Value> {
    if let Some(data) = &request.body.json_body {
        return match data {
            Value::Object(_) => Ok(data.clone()),
            Value::Array(values) if values.is_empty() => Ok(json!({})),
            _ => Err(ApiError::validation(
                json!({"request":["The request must be an object."]}),
            )),
        };
    }
    let mut root = Value::Object(Map::new());
    for (key, value) in &request.body.form.0 {
        let mut parts = key.split('[');
        let Some(name) = parts.next() else { continue };
        let Some(path) = parts
            .map(|part| part.strip_suffix(']'))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        if path.len() > 2 {
            continue;
        }
        set(&mut root, name, &path, value);
    }
    Ok(root)
}

fn set(root: &mut Value, key: &str, path: &[&str], value: &str) {
    if !root.is_object() {
        *root = json!({});
    }
    let Some(map) = root.as_object_mut() else { return };
    let key = if key.is_empty() {
        // Append after the largest submitted index. Never allocate a sparse array.
        let next = map
            .keys()
            .filter_map(|key| key.parse::<usize>().ok())
            .max()
            .map_or(0, |n| n.saturating_add(1));
        next.to_string()
    } else {
        key.to_owned()
    };
    if let Some((child, rest)) = path.split_first() {
        set(map.entry(key).or_insert(Value::Null), child, rest, value);
    } else {
        map.insert(key, json!(value));
    }
}

pub(super) fn label(field: &str) -> String {
    field.replace('_', " ")
}

#[derive(Default)]
pub(super) struct Validation(Map<String, Value>);

impl Validation {
    pub(super) fn error(&mut self, field: &str, message: impl Into<String>) {
        self.0.insert(field.to_owned(), json!([message.into()]));
    }

    pub(super) fn finish(self) -> ApiResult<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ApiError::validation(Value::Object(self.0)))
        }
    }

    pub(super) fn string<'a>(
        &mut self,
        value: Option<&'a Value>,
        field: &str,
        required: bool,
        min: usize,
        max: usize,
    ) -> Option<&'a str> {
        self.string_inner(value, field, required, min, max, true)
    }

    pub(super) fn raw_string<'a>(
        &mut self,
        value: Option<&'a Value>,
        field: &str,
        required: bool,
        min: usize,
        max: usize,
    ) -> Option<&'a str> {
        self.string_inner(value, field, required, min, max, false)
    }

    fn string_inner<'a>(
        &mut self,
        value: Option<&'a Value>,
        field: &str,
        required: bool,
        min: usize,
        max: usize,
        trim: bool,
    ) -> Option<&'a str> {
        let name = label(field);
        match value {
            None if !required => None,
            None | Some(Value::Null) if required => {
                self.error(field, format!("The {name} field is required."));
                None
            }
            Some(Value::String(value)) => {
                let value = if trim { value.trim() } else { value.as_str() };
                let len = value.chars().count();
                if len == 0 && required {
                    self.error(field, format!("The {name} field is required."));
                } else if len < min {
                    self.error(field, format!("The {name} must be at least {min} characters."));
                } else if len > max {
                    self.error(
                        field,
                        format!("The {name} may not be greater than {max} characters."),
                    );
                } else {
                    return Some(value);
                }
                None
            }
            _ => {
                self.error(field, format!("The {name} must be a string."));
                None
            }
        }
    }

    pub(super) fn boolean(&mut self, value: Option<&Value>, field: &str, required: bool) -> Option<bool> {
        match value {
            Some(Value::Bool(value)) => Some(*value),
            Some(value) if value.as_i64() == Some(1) || value.as_str() == Some("1") => Some(true),
            Some(value) if value.as_i64() == Some(0) || value.as_str() == Some("0") => Some(false),
            None if !required => None,
            None | Some(Value::Null) if required => {
                self.error(field, format!("The {} field is required.", label(field)));
                None
            }
            _ => {
                self.error(
                    field,
                    format!("The {} field must be true or false.", label(field)),
                );
                None
            }
        }
    }

    pub(super) fn integer(
        &mut self,
        value: Option<&Value>,
        field: &str,
        required: bool,
        min: i64,
        max: i64,
    ) -> Option<i64> {
        let name = label(field);
        let number = match value {
            None if !required => return None,
            None | Some(Value::Null) if required => {
                self.error(field, format!("The {name} field is required."));
                return None;
            }
            Some(value) => value.as_i64().or_else(|| value.as_str()?.trim().parse().ok()),
            _ => None,
        };
        match number {
            Some(number) if number < min => self.error(field, format!("The {name} must be at least {min}.")),
            Some(number) if number > max => {
                self.error(field, format!("The {name} may not be greater than {max}."))
            }
            Some(number) => return Some(number),
            None => self.error(field, format!("The {name} must be an integer.")),
        }
        None
    }

    pub(super) fn array<'a>(
        &mut self,
        value: Option<&'a Value>,
        field: &str,
    ) -> Option<Vec<(String, &'a Value)>> {
        match value? {
            Value::Array(items) => Some(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v))
                    .collect(),
            ),
            Value::Object(items) => {
                let mut entries: Vec<_> = items.iter().map(|(i, v)| (i.clone(), v)).collect();
                entries.sort_by_key(|(i, _)| i.parse::<usize>().unwrap_or(usize::MAX));
                Some(entries)
            }
            _ => {
                self.error(field, format!("The {} must be an array.", label(field)));
                None
            }
        }
    }
}
