use super::{Failure, Result};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, StatusCode, header},
};
use serde_json::{Map, Value};
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt},
};

const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_FIELDS: usize = 1024;
const MAX_KEY: usize = 256;
const MAX_VALUE: usize = 1024 * 1024;
const MAX_FILES: usize = 32;

#[derive(Default)]
pub(super) struct Fields(pub(super) Vec<(String, String)>);

impl Fields {
    fn bounded(pairs: impl IntoIterator<Item = (String, String)>) -> Result<Self> {
        let mut fields = Vec::new();
        for (key, value) in pairs {
            if fields.len() >= MAX_FIELDS || key.len() > MAX_KEY || value.len() > MAX_VALUE {
                return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
            }
            fields.push((key, value));
        }
        Ok(Self(fields))
    }

    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find_map(|(k, v)| (k == key).then_some(v.as_str()))
    }

    pub(super) fn text(&self, key: &str) -> &str {
        self.get(key).unwrap_or_default()
    }
}

/// Query keys are literal (including brackets). Repeated values keep wire order.
pub(super) struct QueryParams(Vec<(String, String)>);

impl QueryParams {
    pub(super) fn parse(value: &[u8]) -> Self {
        Self(url::form_urlencoded::parse(value).into_owned().collect())
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub(super) fn get_all<'a>(&'a self, key: &'a str) -> impl DoubleEndedIterator<Item = &'a str> {
        self.0
            .iter()
            .filter_map(move |(k, v)| (k == key).then_some(v.as_str()))
    }

    // M1 single-value reads retain their last-wins behavior.
    pub(super) fn get<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        self.get_all(key).next_back()
    }

    pub(super) fn text<'a>(&'a self, key: &'a str) -> &'a str {
        self.get(key).unwrap_or_default()
    }
}

/// A request-owned anonymous temporary file, positioned at byte zero.
/// The name and media type are client claims, not safe paths or validated MIME.
#[allow(
    dead_code,
    reason = "upload metadata and stream are for the M2 media handlers"
)]
pub(super) struct UploadedFile {
    pub field_name: String,
    pub file_name: String,
    pub content_type: Option<String>,
    pub len: u64,
    pub file: File,
}

#[derive(Default)]
pub(super) struct ParsedBody {
    pub form: Fields,
    // Only browser form encodings may supply an inline CSRF token or method override.
    pub is_form: bool,
    pub json_body: Option<Value>,
    pub files: Vec<UploadedFile>,
}

fn too_large() -> Failure {
    Failure::Status(StatusCode::PAYLOAD_TOO_LARGE)
}

fn bad_request() -> Failure {
    Failure::Status(StatusCode::BAD_REQUEST)
}

fn multipart_error(error: multer::Error) -> Failure {
    match error {
        multer::Error::FieldSizeExceeded { .. }
        | multer::Error::HeaderSizeExceeded { .. }
        | multer::Error::StreamSizeExceeded { .. }
        | multer::Error::TooManyFields { .. } => too_large(),
        _ => bad_request(),
    }
}

pub(super) async fn parse_body(headers: &HeaderMap, body: Body, upload_limit: u64) -> Result<ParsedBody> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    if mime.eq_ignore_ascii_case("multipart/form-data") {
        return multipart(content_type, headers, body, upload_limit).await;
    }

    let bytes = to_bytes(body, MAX_BODY).await.map_err(|_| too_large())?;
    match mime {
        "application/x-www-form-urlencoded" => Ok(ParsedBody {
            form: Fields::bounded(url::form_urlencoded::parse(&bytes).into_owned())?,
            is_form: true,
            ..Default::default()
        }),
        "application/json" if !bytes.is_empty() => {
            let json_body: Value = serde_json::from_slice(&bytes).map_err(|_| bad_request())?;
            let form = match &json_body {
                Value::Object(object) => scalar_fields(object)?,
                Value::Array(_) => Fields::default(),
                _ => return Err(bad_request()),
            };
            Ok(ParsedBody {
                form,
                json_body: Some(json_body),
                ..Default::default()
            })
        }
        _ => Ok(ParsedBody::default()),
    }
}

fn scalar_fields(object: &Map<String, Value>) -> Result<Fields> {
    if object.len() > MAX_FIELDS || object.keys().any(|key| key.len() > MAX_KEY) {
        return Err(too_large());
    }
    Fields::bounded(object.iter().filter_map(|(key, value)| {
        let scalar = match value {
            Value::String(value) => value.clone(),
            Value::Bool(_) | Value::Number(_) => value.to_string(),
            _ => return None,
        };
        Some((key.clone(), scalar))
    }))
}

async fn multipart(
    content_type: &str,
    headers: &HeaderMap,
    body: Body,
    upload_limit: u64,
) -> Result<ParsedBody> {
    // The upload allowance is for file data, with a separate budget for form data and framing.
    let stream_limit = upload_limit.saturating_add(MAX_BODY as u64);
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|len| len.parse::<u64>().ok())
        .is_some_and(|len| len > stream_limit)
    {
        return Err(too_large());
    }
    let boundary = multer::parse_boundary(content_type).map_err(multipart_error)?;
    if boundary.is_empty() || boundary.len() > 70 {
        return Err(bad_request());
    }
    let constraints = multer::Constraints::new().max_fields(MAX_FIELDS).size_limit(
        multer::SizeLimit::new()
            .whole_stream(stream_limit)
            .per_header(8 * 1024),
    );
    let mut multipart = multer::Multipart::with_constraints(body.into_data_stream(), boundary, constraints);
    let mut pairs = Vec::new();
    let mut files = Vec::new();
    let mut file_budget = upload_limit;
    let mut text_budget = MAX_BODY;
    while let Some(mut part) = multipart.next_field().await.map_err(multipart_error)? {
        let Some(name) = part.name().map(str::to_owned) else {
            // Drain skipped parts through the same stream/part-count bounds.
            continue;
        };
        if name.len() > MAX_KEY {
            return Err(too_large());
        }
        if let Some(file_name) = part.file_name().map(str::to_owned) {
            if files.len() == MAX_FILES || file_name.len() > 1024 {
                return Err(too_large());
            }
            let content_type = part.content_type().map(ToString::to_string);
            let mut file = File::from_std(tempfile::tempfile().map_err(|_| Failure::Internal)?);
            let mut len = 0;
            while let Some(chunk) = part.chunk().await.map_err(multipart_error)? {
                file_budget = file_budget
                    .checked_sub(chunk.len() as u64)
                    .ok_or_else(too_large)?;
                len += chunk.len() as u64;
                file.write_all(&chunk).await.map_err(|_| Failure::Internal)?;
            }
            file.flush().await.map_err(|_| Failure::Internal)?;
            file.rewind().await.map_err(|_| Failure::Internal)?;
            files.push(UploadedFile {
                field_name: name,
                file_name,
                content_type,
                len,
                file,
            });
        } else {
            let mut bytes = Vec::new();
            while let Some(chunk) = part.chunk().await.map_err(multipart_error)? {
                if bytes.len() + chunk.len() > MAX_VALUE {
                    return Err(too_large());
                }
                text_budget = text_budget.checked_sub(chunk.len()).ok_or_else(too_large)?;
                bytes.extend_from_slice(&chunk);
            }
            // Multer previously decoded text with the part's declared charset (UTF-8 by default).
            let charset = part.content_type().and_then(|mime| mime.get_param("charset"));
            let encoding = charset
                .and_then(|label| encoding_rs::Encoding::for_label(label.as_str().as_bytes()))
                .unwrap_or(encoding_rs::UTF_8);
            let (value, _, _) = encoding.decode(&bytes);
            text_budget = text_budget
                .checked_sub(name.len() + value.len().saturating_sub(bytes.len()))
                .ok_or_else(too_large)?;
            if value.len() > MAX_VALUE {
                return Err(too_large());
            }
            pairs.push((name, value.into_owned()));
        }
    }
    Ok(ParsedBody {
        form: Fields(pairs),
        is_form: true,
        files,
        json_body: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use futures_util::stream;
    use serde_json::json;
    use std::convert::Infallible;
    use tokio::io::AsyncReadExt;

    #[test]
    fn query_keeps_repeated_and_bracketed_values() {
        let params = QueryParams::parse(
            b"types[]=page&types%5B%5D=book&exact[]=hello+world&tags[]=one&tags[]=two&filters[created_by]=me&sort=a&sort=b",
        );
        assert_eq!(params.get_all("types[]").collect::<Vec<_>>(), ["page", "book"]);
        assert_eq!(params.get_all("tags[]").collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(params.get("exact[]"), Some("hello world"));
        assert_eq!(params.get("filters[created_by]"), Some("me"));
        assert_eq!(params.get("sort"), Some("b"));
    }

    #[tokio::test]
    async fn typed_json_preserves_structure_and_projects_m1_scalars() -> std::result::Result<(), &'static str>
    {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "application/json".parse().map_err(|_| "MIME")?,
        );
        let source =
            json!({"order":[3,1,2],"nested":{"list":[true,null]},"name":"Heading","flag":true,"id":23});
        let parsed = parse_body(&headers, Body::from(source.to_string()), 0)
            .await
            .map_err(|_| "JSON was rejected")?;
        assert_eq!(parsed.json_body.as_ref(), Some(&source));
        assert_eq!(parsed.form.get("name"), Some("Heading"));
        assert_eq!(parsed.form.get("flag"), Some("true"));
        assert_eq!(parsed.form.get("id"), Some("23"));
        assert_eq!(parsed.form.get("order"), None);
        assert!(!parsed.is_form);
        Ok(())
    }

    #[tokio::test]
    async fn urlencoded_and_json_limits_are_independent_of_the_upload_limit()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let cases = [
            ("application/x-www-form-urlencoded", "x".repeat(MAX_BODY + 1)),
            ("application/x-www-form-urlencoded", "k=v&".repeat(MAX_FIELDS + 1)),
            (
                "application/x-www-form-urlencoded",
                format!("{}=v", "k".repeat(MAX_KEY + 1)),
            ),
            (
                "application/json",
                json!({"value":"x".repeat(MAX_VALUE + 1)}).to_string(),
            ),
        ];
        for (mime, source) in cases {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, mime.parse()?);
            assert!(
                matches!(
                    parse_body(&headers, Body::from(source), 50 * 1024 * 1024).await,
                    Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
                ),
                "{mime}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn multipart_preserves_binary_and_form_fields_across_chunk_boundaries()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=boundary".parse()?,
        );
        let bytes = b"--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"image.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\xff\r\n--boundary\r\nContent-Disposition: form-data; name=\"_token\"\r\n\r\nabc\r\n--boundary\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nPATCH\r\n--boundary--\r\n";
        let chunked = || {
            Body::from_stream(stream::iter(
                bytes
                    .chunks(7)
                    .map(|part| Ok::<_, Infallible>(Bytes::from_static(part))),
            ))
        };
        assert!(matches!(
            parse_body(&headers, chunked(), 1).await,
            Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
        ));
        let mut parsed = parse_body(&headers, chunked(), 2)
            .await
            .map_err(|_| "valid multipart rejected")?;
        assert!(parsed.is_form);
        assert_eq!(parsed.form.get("_token"), Some("abc"));
        assert_eq!(parsed.form.get("_method"), Some("PATCH"));
        assert_eq!(parsed.files.len(), 1);
        let upload = parsed.files.first_mut().ok_or("upload lost")?;
        assert_eq!(upload.field_name, "file");
        assert_eq!(upload.file_name, "image.bin");
        assert_eq!(upload.content_type.as_deref(), Some("application/octet-stream"));
        assert_eq!(upload.len, 2);
        let mut contents = Vec::new();
        upload.file.read_to_end(&mut contents).await?;
        assert_eq!(contents, [0x00, 0xff]);
        Ok(())
    }
}
