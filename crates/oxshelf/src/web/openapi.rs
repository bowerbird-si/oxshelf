//! OpenAPI 3.1.0 specification generator derived from the live BookStack-compatible REST catalog.

use oxshelf_core::config::OxShelfConfig;
use serde_json::{Map, Value, json};

use super::api_docs;

/// Builds the complete OpenAPI 3.1.0 document for the mounted OxShelf REST API.
pub(super) fn spec(config: &OxShelfConfig, app_name: &str) -> Value {
    let base_url = config.url(&[]).map_or_else(
        |_| String::new(),
        |url| url.as_str().trim_end_matches('/').to_owned(),
    );
    let catalog = api_docs::docs(config);
    let mut paths = Map::new();
    let mut tags = Vec::new();

    if let Some(groups) = catalog.as_object() {
        for (group, entries) in groups {
            let Some(endpoints) = entries.as_array() else {
                continue;
            };
            let tag_description = endpoints
                .first()
                .and_then(|item| item.get("model_description"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut tag = json!({ "name": group });
            if !tag_description.is_empty() {
                tag["description"] = json!(tag_description);
            }
            tags.push(tag);

            for endpoint in endpoints {
                let Some(raw_uri) = endpoint.get("uri").and_then(Value::as_str) else {
                    continue;
                };
                let Some(raw_method) = endpoint.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let path = format!("/{}", raw_uri.trim_start_matches('/'));
                let method = raw_method.to_ascii_lowercase();
                let operation = build_operation(group, &path, raw_method, endpoint, config);
                let path_item = paths.entry(path).or_insert_with(|| Value::Object(Map::new()));
                if let Some(obj) = path_item.as_object_mut() {
                    obj.insert(method, operation);
                }
            }
        }
    }

    // Document the Wave 5 OpenAPI 3.1 and self-hosted Scalar reference routes alongside legacy docs.
    paths.insert(
        "/api/openapi.json".into(),
        json!({
            "get": {
                "operationId": "docs-openapi-json",
                "summary": "OpenAPI 3.1 specification",
                "description": "Returns the OpenAPI 3.1.0 JSON schema describing all mounted BookStack-compatible REST endpoints.",
                "tags": ["docs"],
                "security": [{ "TokenAuth": [] }, { "SessionCookie": [] }],
                "responses": {
                    "200": {
                        "description": "OpenAPI 3.1.0 JSON document.",
                        "content": {
                            "application/json": {
                                "schema": { "type": "object" }
                            }
                        }
                    },
                    "401": { "$ref": "#/components/responses/UnauthorizedError" },
                    "403": { "$ref": "#/components/responses/ForbiddenError" },
                    "429": { "$ref": "#/components/responses/RateLimitError" }
                }
            }
        }),
    );
    paths.insert(
        "/api/reference".into(),
        json!({
            "get": {
                "operationId": "docs-reference-display",
                "summary": "Interactive API Reference (Scalar)",
                "description": "Renders the self-hosted Scalar interactive API reference backed by /api/openapi.json under strict CSP.",
                "tags": ["docs"],
                "security": [{ "SessionCookie": [] }],
                "responses": {
                    "200": {
                        "description": "Interactive Scalar HTML page.",
                        "content": {
                            "text/html": {
                                "schema": { "type": "string" }
                            }
                        }
                    },
                    "403": { "$ref": "#/components/responses/ForbiddenError" }
                }
            }
        }),
    );

    let max_count = config.api_max_item_count().max(1);
    let default_count = config.api_default_item_count().clamp(1, max_count);
    let rate_limit = config.api_requests_per_min();

    json!({
        "openapi": "3.1.0",
        "jsonSchemaDialect": "https://spec.openapis.org/oas/3.1/dialect/base",
        "info": {
            "title": format!("{app_name} API"),
            "version": env!("CARGO_PKG_VERSION"),
            "description": format!(
                "BookStack v26.09.3-compatible REST API served by OxShelf. Authenticate with `Authorization: Token <token_id>:<token_secret>` on all routes, or a signed-in browser session cookie on GET requests only (non-GET requests authenticated via session cookie return HTTP 403). Rate limit: {rate_limit} requests per minute per authenticated user."
            ),
        },
        "servers": [
            {
                "url": base_url,
                "description": "Current OxShelf instance"
            }
        ],
        "security": [
            { "TokenAuth": [] }
        ],
        "tags": tags,
        "paths": paths,
        "components": {
            "securitySchemes": {
                "TokenAuth": {
                    "type": "apiKey",
                    "in": "header",
                    "name": "Authorization",
                    "description": "API token header in the form `Token <token_id>:<token_secret>`."
                },
                "SessionCookie": {
                    "type": "apiKey",
                    "in": "cookie",
                    "name": config.session_cookie_name(),
                    "description": "Signed-in OxShelf session cookie. Accepted on GET requests only; mutating methods require TokenAuth and otherwise return HTTP 403."
                }
            },
            "parameters": {
                "CountParam": {
                    "name": "count",
                    "in": "query",
                    "description": format!("Maximum items to return (default {default_count}, maximum {max_count})."),
                    "schema": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": max_count,
                        "default": default_count
                    }
                },
                "OffsetParam": {
                    "name": "offset",
                    "in": "query",
                    "description": "Zero-based pagination offset.",
                    "schema": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0
                    }
                },
                "SortParam": {
                    "name": "sort",
                    "in": "query",
                    "description": "Sort field prefixed with `+` (ascending) or `-` (descending), for example `-updated_at`.",
                    "schema": { "type": "string" }
                },
                "FilterParam": {
                    "name": "filter",
                    "in": "query",
                    "style": "deepObject",
                    "explode": true,
                    "description": "BookStack field filters such as `filter[name:like]=%guide%` or `filter[book_id:eq]=1`.",
                    "schema": {
                        "type": "object",
                        "additionalProperties": { "type": "string" }
                    }
                }
            },
            "schemas": {
                "ErrorEnvelope": {
                    "type": "object",
                    "required": ["error"],
                    "properties": {
                        "error": {
                            "type": "object",
                            "required": ["code", "message"],
                            "properties": {
                                "code": { "type": "integer" },
                                "message": { "type": "string" },
                                "validation": {
                                    "type": "object",
                                    "additionalProperties": {
                                        "type": "array",
                                        "items": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                },
                "StatusErrorEnvelope": {
                    "type": "object",
                    "required": ["message", "status"],
                    "properties": {
                        "message": { "type": "string" },
                        "status": { "type": "string", "const": "error" }
                    }
                },
                "PaginatedList": {
                    "type": "object",
                    "required": ["data", "total"],
                    "properties": {
                        "data": {
                            "type": "array",
                            "items": { "type": "object" }
                        },
                        "total": {
                            "type": "integer",
                            "minimum": 0
                        }
                    }
                }
            },
            "responses": {
                "UnauthorizedError": {
                    "description": "Missing, malformed, expired, or invalid API token.",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
                        }
                    }
                },
                "ForbiddenError": {
                    "description": "Caller lacks the required permission or attempted a non-GET request using a session cookie.",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
                        }
                    }
                },
                "NotFoundError": {
                    "description": "The requested resource does not exist or is not visible to the caller.",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
                        }
                    }
                },
                "ValidationError": {
                    "description": "Request validation failed.",
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
                        }
                    }
                },
                "RateLimitError": {
                    "description": "Per-user API rate limit exceeded.",
                    "headers": {
                        "Retry-After": {
                            "description": "Seconds until the caller may retry.",
                            "schema": { "type": "integer", "minimum": 1 }
                        }
                    },
                    "content": {
                        "application/json": {
                            "schema": { "$ref": "#/components/schemas/ErrorEnvelope" }
                        }
                    }
                }
            }
        }
    })
}

fn build_operation(
    group: &str,
    path: &str,
    raw_method: &str,
    endpoint: &Value,
    config: &OxShelfConfig,
) -> Value {
    let operation_id = endpoint
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("operation");
    let description = endpoint
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let method_kebab = endpoint
        .get("controller_method_kebab")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let summary = description
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{raw_method} {path}"));

    let mut parameters = extract_path_params(path);
    let is_list = is_listing_endpoint(path, raw_method, method_kebab);
    if is_list {
        parameters.push(json!({ "$ref": "#/components/parameters/CountParam" }));
        parameters.push(json!({ "$ref": "#/components/parameters/OffsetParam" }));
        parameters.push(json!({ "$ref": "#/components/parameters/SortParam" }));
        parameters.push(json!({ "$ref": "#/components/parameters/FilterParam" }));
    }
    if path == "/api/search" || path.starts_with("/api/search/") {
        parameters.push(json!({
            "name": "query",
            "in": "query",
            "required": true,
            "description": "BookStack search query string.",
            "schema": { "type": "string", "minLength": 1 }
        }));
        parameters.push(json!({
            "name": "page",
            "in": "query",
            "description": "1-based results page.",
            "schema": { "type": "integer", "minimum": 1, "default": 1 }
        }));
        parameters.push(json!({
            "name": "count",
            "in": "query",
            "description": "Results per page (maximum 100).",
            "schema": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 }
        }));
    } else if path == "/api/tags/values-for-name" {
        parameters.push(json!({
            "name": "name",
            "in": "query",
            "required": true,
            "description": "Exact tag name whose visible values should be listed.",
            "schema": { "type": "string", "minLength": 1 }
        }));
    } else if path == "/api/image-gallery/url/data" {
        parameters.push(json!({
            "name": "url",
            "in": "query",
            "required": true,
            "description": "Stored gallery image URL belonging to this instance.",
            "schema": { "type": "string", "minLength": 1 }
        }));
    } else if path == "/api/docs/download" {
        parameters.push(json!({
            "name": "format",
            "in": "query",
            "description": "Download format (`html` or `json`).",
            "schema": { "type": "string", "enum": ["html", "json"], "default": "html" }
        }));
    }

    let security = if matches!(path, "/api/docs" | "/api/docs/download") {
        json!([{ "SessionCookie": [] }])
    } else if raw_method == "GET" {
        json!([{ "TokenAuth": [] }, { "SessionCookie": [] }])
    } else {
        json!([{ "TokenAuth": [] }])
    };

    let mut op = json!({
        "operationId": operation_id,
        "summary": summary,
        "description": description,
        "tags": [group],
        "security": security,
    });
    if !parameters.is_empty() {
        op["parameters"] = Value::Array(parameters);
    }

    if matches!(raw_method, "POST" | "PUT")
        && let Some(request_body) = build_request_body(path, raw_method, endpoint)
    {
        op["requestBody"] = request_body;
    } else if raw_method == "DELETE" && path == "/api/users/{id}" {
        op["requestBody"] = json!({
            "required": false,
            "content": {
                "application/json": {
                    "schema": {
                        "type": "object",
                        "properties": {
                            "migrate_ownership_id": {
                                "type": ["integer", "null"],
                                "minimum": 1,
                                "description": "Optional user ID to receive ownership of entities belonging to the deleted user."
                            }
                        }
                    }
                }
            }
        });
    }

    op["responses"] = build_responses(path, raw_method, is_list, endpoint, config);
    op
}

fn extract_path_params(path: &str) -> Vec<Value> {
    let mut params = Vec::new();
    for segment in path.split('/') {
        let Some(name) = segment.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) else {
            continue;
        };
        let schema = if name == "contentType" {
            json!({
                "type": "string",
                "enum": ["bookshelf", "book", "chapter", "page"]
            })
        } else {
            json!({
                "type": "integer",
                "minimum": 1
            })
        };
        params.push(json!({
            "name": name,
            "in": "path",
            "required": true,
            "schema": schema
        }));
    }
    params
}

fn is_listing_endpoint(path: &str, method: &str, method_kebab: &str) -> bool {
    method == "GET"
        && (method_kebab.starts_with("list")
            || matches!(
                path,
                "/api/audit-log"
                    | "/api/recycle-bin"
                    | "/api/tags/names"
                    | "/api/tags/values-for-name"
                    | "/api/imports"
            ))
}

fn build_request_body(path: &str, raw_method: &str, endpoint: &Value) -> Option<Value> {
    let params = endpoint.get("body_params")?.as_object()?;
    if params.is_empty() {
        return None;
    }
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut has_binary = false;
    let mut binary_fields = std::collections::BTreeSet::new();
    let mut alternatives = std::collections::BTreeSet::<(String, String)>::new();

    // Process top-level fields first so nested wildcard/object rules refine any declared container.
    let mut entries: Vec<(&String, &Value)> = params.iter().collect();
    entries.sort_by_key(|(name, _)| (name.matches('.').count(), name.as_str()));

    for (name, raw_rules) in entries {
        let rules: Vec<String> = raw_rules
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect();
        let (field_schema, is_required, is_binary) = schema_from_rules(&rules);
        has_binary |= is_binary;

        let segments: Vec<&str> = name.split('.').collect();
        match segments.as_slice() {
            [field] => {
                if is_binary {
                    binary_fields.insert((*field).to_owned());
                }
                for rule in &rules {
                    let lower = rule.to_ascii_lowercase();
                    if let Some(other) = lower.strip_prefix("required_without:") {
                        let other = other.trim();
                        if !other.is_empty() {
                            let (a, b) = if *field <= other {
                                ((*field).to_owned(), other.to_owned())
                            } else {
                                (other.to_owned(), (*field).to_owned())
                            };
                            alternatives.insert((a, b));
                        }
                    }
                }
                if is_required {
                    push_unique_required(&mut required, field);
                }
                properties.insert((*field).to_owned(), field_schema);
            }
            [parent, "*"] => {
                let container = ensure_array_container(&mut properties, parent);
                container.insert("items".into(), field_schema);
            }
            [parent, "*", child] => {
                let container = ensure_array_container(&mut properties, parent);
                let items = ensure_object_subschema(container, "items");
                insert_object_property(items, child, field_schema, is_required);
            }
            [parent, child] => {
                let container = ensure_object_container(&mut properties, parent);
                let required_with_parent = rules.iter().any(|rule| {
                    rule.to_ascii_lowercase() == format!("required_with:{}", parent.to_ascii_lowercase())
                });
                insert_object_property(
                    container,
                    child,
                    field_schema,
                    is_required || required_with_parent,
                );
                let parent_prefix = format!("required_if:{}.", parent.to_ascii_lowercase());
                for rule in &rules {
                    let lower = rule.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix(&parent_prefix)
                        && let Some((flag, raw_val)) = rest.split_once(',')
                    {
                        let const_val = match raw_val.trim() {
                            "true" => Value::Bool(true),
                            "false" => Value::Bool(false),
                            other => Value::String(other.to_owned()),
                        };
                        container.entry("if".to_owned()).or_insert_with(|| {
                            json!({
                                "type": "object",
                                "properties": { flag: { "const": const_val } },
                                "required": [flag]
                            })
                        });
                        let then_obj = container
                            .entry("then".to_owned())
                            .or_insert_with(|| json!({ "required": [] }));
                        if let Some(req_arr) = then_obj
                            .as_object_mut()
                            .and_then(|m| m.get_mut("required"))
                            .and_then(Value::as_array_mut)
                        {
                            push_unique_required(req_arr, child);
                        }
                    }
                }
            }
            _ => {
                if is_required {
                    push_unique_required(&mut required, name);
                }
                properties.insert(name.clone(), field_schema);
            }
        }
    }

    let mut schema = json!({
        "type": "object",
        "properties": properties,
    });
    if !required.is_empty() {
        schema["required"] = Value::Array(required.clone());
    }
    if !alternatives.is_empty() {
        let all_of: Vec<Value> = alternatives
            .iter()
            .map(|(a, b)| {
                json!({
                    "anyOf": [
                        { "required": [a] },
                        { "required": [b] }
                    ]
                })
            })
            .collect();
        schema["allOf"] = Value::Array(all_of);
    }

    let example = endpoint
        .get("example_request")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());

    let mut content = Map::new();
    if has_binary {
        content.insert("multipart/form-data".into(), json!({ "schema": schema }));
        // ZIP import upload (`POST /api/imports`) and gallery image creation (`POST /api/image-gallery`)
        // require a multipart file upload and reject application/json payloads.
        let multipart_only = path == "/api/imports"
            || (path == "/api/image-gallery" && raw_method == "POST");
        if !multipart_only {
            let mut json_properties = schema["properties"].as_object().cloned().unwrap_or_default();
            for field in &binary_fields {
                json_properties.remove(field);
            }
            let mut json_required: Vec<Value> = required
                .iter()
                .filter(|v| v.as_str().is_none_or(|name| !binary_fields.contains(name)))
                .cloned()
                .collect();
            let mut json_all_of = Vec::new();
            for (a, b) in &alternatives {
                match (binary_fields.contains(a), binary_fields.contains(b)) {
                    (true, true) => {}
                    (true, false) => push_unique_required(&mut json_required, b),
                    (false, true) => push_unique_required(&mut json_required, a),
                    (false, false) => json_all_of.push(json!({
                        "anyOf": [
                            { "required": [a] },
                            { "required": [b] }
                        ]
                    })),
                }
            }
            let mut json_schema = json!({
                "type": "object",
                "properties": json_properties,
            });
            if !json_required.is_empty() {
                json_schema["required"] = Value::Array(json_required);
            }
            if !json_all_of.is_empty() {
                json_schema["allOf"] = Value::Array(json_all_of);
            }
            let mut json_media = json!({ "schema": json_schema });
            if let Some(example) = example {
                json_media["example"] = example;
            }
            content.insert("application/json".into(), json_media);
        }
    } else {
        let mut json_media = json!({ "schema": schema });
        if let Some(example) = example {
            json_media["example"] = example;
        }
        content.insert("application/json".into(), json_media);
    }

    Some(json!({
        "required": true,
        "content": content,
    }))
}

fn push_unique_required(required: &mut Vec<Value>, field: &str) {
    if !required.iter().any(|item| item.as_str() == Some(field)) {
        required.push(Value::String(field.to_owned()));
    }
}

fn schema_is_nullable(map: &Map<String, Value>) -> bool {
    map.get("type")
        .and_then(Value::as_array)
        .is_some_and(|types| types.iter().any(|t| t.as_str() == Some("null")))
}

fn set_schema_type(map: &mut Map<String, Value>, ty: &str, nullable: bool) {
    if nullable {
        map.insert("type".into(), json!([ty, "null"]));
    } else {
        map.insert("type".into(), json!(ty));
    }
}

fn ensure_array_container<'a>(
    properties: &'a mut Map<String, Value>,
    parent: &str,
) -> &'a mut Map<String, Value> {
    let entry = properties
        .entry(parent.to_owned())
        .or_insert_with(|| json!({ "type": "array" }));
    if !entry.is_object() {
        *entry = json!({ "type": "array" });
    }
    let Value::Object(map) = entry else {
        unreachable!("object inserted above");
    };
    let nullable = schema_is_nullable(map);
    set_schema_type(map, "array", nullable);
    map
}

fn ensure_object_container<'a>(
    properties: &'a mut Map<String, Value>,
    parent: &str,
) -> &'a mut Map<String, Value> {
    let entry = properties
        .entry(parent.to_owned())
        .or_insert_with(|| json!({ "type": "object", "properties": {} }));
    if !entry.is_object() {
        *entry = json!({ "type": "object", "properties": {} });
    }
    let Value::Object(map) = entry else {
        unreachable!("object inserted above");
    };
    let nullable = schema_is_nullable(map);
    set_schema_type(map, "object", nullable);
    map.remove("items");
    map.entry("properties".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    map
}

fn ensure_object_subschema<'a>(parent: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = parent
        .entry(key.to_owned())
        .or_insert_with(|| json!({ "type": "object", "properties": {} }));
    if !entry.is_object() {
        *entry = json!({ "type": "object", "properties": {} });
    }
    let Value::Object(map) = entry else {
        unreachable!("object inserted above");
    };
    map.insert("type".into(), json!("object"));
    map.entry("properties".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    map
}

fn insert_object_property(
    object_schema: &mut Map<String, Value>,
    field: &str,
    field_schema: Value,
    is_required: bool,
) {
    let props = object_schema
        .entry("properties".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !props.is_object() {
        *props = Value::Object(Map::new());
    }
    if let Value::Object(map) = props {
        map.insert(field.to_owned(), field_schema);
    }
    if is_required {
        let req = object_schema
            .entry("required".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !req.is_array() {
            *req = Value::Array(Vec::new());
        }
        if let Value::Array(arr) = req {
            push_unique_required(arr, field);
        }
    }
}

fn schema_from_rules(rules: &[String]) -> (Value, bool, bool) {
    let mut schema = Map::new();
    let mut is_required = false;
    let mut is_binary = false;
    let mut is_nullable = false;
    let mut ty = "string";

    for rule in rules {
        let lower = rule.to_ascii_lowercase();
        if lower == "required" {
            is_required = true;
        } else if lower == "nullable" {
            is_nullable = true;
        } else if lower == "integer" || lower == "int" {
            ty = "integer";
        } else if lower == "boolean" {
            ty = "boolean";
        } else if lower == "array" {
            ty = "array";
        } else if lower == "file" || lower == "image" || lower.starts_with("mimes:") {
            ty = "string";
            is_binary = true;
            schema.insert("format".into(), json!("binary"));
        } else if lower == "email" {
            schema.insert("format".into(), json!("email"));
        } else if lower == "date" {
            schema.insert("format".into(), json!("date-time"));
        } else if let Some(min) = lower.strip_prefix("min:").and_then(|n| n.parse::<u64>().ok()) {
            if ty == "integer" {
                schema.insert("minimum".into(), json!(min));
            } else if ty == "string" && !is_binary {
                schema.insert("minLength".into(), json!(min));
            }
        } else if let Some(max) = lower.strip_prefix("max:").and_then(|n| n.parse::<u64>().ok()) {
            if ty == "integer" {
                schema.insert("maximum".into(), json!(max));
            } else if ty == "string" && !is_binary {
                schema.insert("maxLength".into(), json!(max));
            }
        } else if lower.starts_with("in:") {
            let allowed: Vec<Value> = rule[3..]
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| Value::String(v.to_owned()))
                .collect();
            if !allowed.is_empty() {
                schema.insert("enum".into(), Value::Array(allowed));
            }
        }
    }

    set_schema_type(&mut schema, ty, is_nullable);
    if ty == "array" {
        schema.insert("items".into(), json!({}));
    }
    if !rules.is_empty() {
        schema.insert(
            "description".into(),
            json!(format!("Validation: {}", rules.join(", "))),
        );
    }
    (Value::Object(schema), is_required, is_binary)
}

fn build_responses(
    path: &str,
    raw_method: &str,
    is_list: bool,
    endpoint: &Value,
    _config: &OxShelfConfig,
) -> Value {
    let mut responses = Map::new();
    let example = endpoint
        .get("example_response")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());

    if raw_method == "DELETE" && !path.starts_with("/api/recycle-bin/") {
        responses.insert(
            "204".into(),
            json!({ "description": "Resource deleted successfully." }),
        );
    } else if let Some((export_label, ext)) = export_format_info(path) {
        responses.insert(
            "200".into(),
            json!({
                "description": format!("Exported {export_label} file (`.{ext}`), served as a forced download (`application/octet-stream`)."),
                "headers": {
                    "Content-Disposition": {
                        "description": format!("Attachment filename ending in `.{ext}`."),
                        "schema": { "type": "string" }
                    }
                },
                "content": {
                    "application/octet-stream": {
                        "schema": { "type": "string", "format": "binary" }
                    }
                }
            }),
        );
        if ext == "zip" {
            responses.insert(
                "206".into(),
                json!({
                    "description": "Partial ZIP archive byte range.",
                    "headers": {
                        "Content-Range": {
                            "description": "Served byte range and total archive length.",
                            "schema": { "type": "string" }
                        },
                        "Accept-Ranges": {
                            "description": "Indicates byte range support.",
                            "schema": { "type": "string" }
                        },
                        "ETag": {
                            "description": "Strong SHA-256 validator for the archive.",
                            "schema": { "type": "string" }
                        }
                    },
                    "content": {
                        "application/octet-stream": {
                            "schema": { "type": "string", "format": "binary" }
                        }
                    }
                }),
            );
            responses.insert(
                "416".into(),
                json!({
                    "description": "Requested byte range is not satisfiable for the ZIP archive.",
                    "headers": {
                        "Content-Range": {
                            "description": "Total archive length in the form `bytes */<len>`.",
                            "schema": { "type": "string" }
                        }
                    }
                }),
            );
        }
    } else if path == "/api/image-gallery/{id}/data" || path == "/api/image-gallery/url/data" {
        responses.insert(
            "200".into(),
            json!({
                "description": "Raw image bytes.",
                "content": {
                    "application/octet-stream": {
                        "schema": { "type": "string", "format": "binary" }
                    },
                    "image/*": {
                        "schema": { "type": "string", "format": "binary" }
                    }
                }
            }),
        );
    } else if path == "/api/docs" {
        responses.insert(
            "200".into(),
            json!({
                "description": "BookStack API documentation HTML page.",
                "content": {
                    "text/html": { "schema": { "type": "string" } }
                }
            }),
        );
    } else if path == "/api/docs/download" {
        responses.insert(
            "200".into(),
            json!({
                "description": "Downloaded API documentation archive (HTML or JSON).",
                "content": {
                    "application/octet-stream": {
                        "schema": { "type": "string", "format": "binary" }
                    }
                }
            }),
        );
    } else if is_list || path == "/api/search" || path.starts_with("/api/search/") {
        let mut media = json!({
            "schema": { "$ref": "#/components/schemas/PaginatedList" }
        });
        if let Some(example) = example {
            media["example"] = example;
        }
        responses.insert(
            "200".into(),
            json!({
                "description": "Paginated response.",
                "content": { "application/json": media }
            }),
        );
    } else {
        let mut media = json!({
            "schema": { "type": "object" }
        });
        if let Some(example) = example {
            media["example"] = example;
        }
        responses.insert(
            "200".into(),
            json!({
                "description": "Successful JSON response.",
                "content": { "application/json": media }
            }),
        );
    }

    if !matches!(path, "/api/docs" | "/api/docs/download") {
        responses.insert(
            "401".into(),
            json!({ "$ref": "#/components/responses/UnauthorizedError" }),
        );
        responses.insert(
            "429".into(),
            json!({ "$ref": "#/components/responses/RateLimitError" }),
        );
    }
    if export_format_info(path).is_some() {
        responses.insert(
            "403".into(),
            json!({
                "description": "Caller lacks export permission or attempted a disallowed export.",
                "content": {
                    "application/json": {
                        "schema": {
                            "oneOf": [
                                { "$ref": "#/components/schemas/ErrorEnvelope" },
                                { "$ref": "#/components/schemas/StatusErrorEnvelope" }
                            ]
                        }
                    }
                }
            }),
        );
    } else {
        responses.insert(
            "403".into(),
            json!({ "$ref": "#/components/responses/ForbiddenError" }),
        );
    }
    if path.contains('{') {
        responses.insert(
            "404".into(),
            json!({ "$ref": "#/components/responses/NotFoundError" }),
        );
    }
    if raw_method == "POST" && path == "/api/imports" {
        responses.insert(
            "422".into(),
            json!({
                "description": "Missing file or ZIP archive validation errors.",
                "content": {
                    "application/json": {
                        "schema": {
                            "oneOf": [
                                { "$ref": "#/components/schemas/ErrorEnvelope" },
                                { "$ref": "#/components/schemas/StatusErrorEnvelope" }
                            ]
                        }
                    }
                }
            }),
        );
    } else if matches!(raw_method, "POST" | "PUT")
        || path == "/api/search"
        || path.starts_with("/api/search/")
        || matches!(path, "/api/tags/values-for-name" | "/api/image-gallery/url/data")
    {
        responses.insert(
            "422".into(),
            json!({ "$ref": "#/components/responses/ValidationError" }),
        );
    }
    if raw_method == "POST" && path == "/api/imports/{id}" {
        responses.insert(
            "500".into(),
            json!({
                "description": "ZIP import execution failed.",
                "content": {
                    "application/json": {
                        "schema": { "$ref": "#/components/schemas/StatusErrorEnvelope" }
                    }
                }
            }),
        );
    }

    Value::Object(responses)
}

fn export_format_info(path: &str) -> Option<(&'static str, &'static str)> {
    if path.ends_with("/export/html") {
        Some(("HTML", "html"))
    } else if path.ends_with("/export/pdf") {
        Some(("PDF", "pdf"))
    } else if path.ends_with("/export/plaintext") {
        Some(("plain text", "txt"))
    } else if path.ends_with("/export/markdown") {
        Some(("Markdown", "md"))
    } else if path.ends_with("/export/zip") {
        Some(("ZIP archive", "zip"))
    } else {
        None
    }
}
