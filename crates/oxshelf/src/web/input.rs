use super::{Failure, Result};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, StatusCode, header},
};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::{fmt, sync::Arc, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_FIELDS: usize = 1024;
const MAX_KEY: usize = 256;
pub(super) const DRAWIO_PREFIX: &str = "data:image/png;base64,";
const MAX_VALUE: usize = 1024 * 1024;
const MAX_PAGE_VALUE: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 32;
const MAX_CONCURRENT_UPLOADS: usize = 8;
const MAX_JSON_NODES: usize = 16_384;
const MAX_QUERY_BYTES: usize = 16 * 1024;
const MAX_QUERY_PAIRS: usize = 256;
const MAX_QUERY_KEY: usize = 256;
const MAX_QUERY_VALUE: usize = 4 * 1024;
const DEFAULT_BODY_TIMEOUT: Duration = Duration::from_secs(30);
const JSON_BUDGET_SENTINEL: &str = "oxshelf_json_node_budget_exceeded";

/// Shared admission controller bounding concurrent multipart spool bytes, open file
/// descriptors, and body read duration across requests.
#[derive(Clone)]
pub(super) struct UploadLimiter {
    spool_mib: Arc<Semaphore>,
    slots: Arc<Semaphore>,
    permits_per_upload: u32,
    body_timeout: Duration,
}

pub(super) struct UploadPermit {
    _spool: OwnedSemaphorePermit,
    _slot: OwnedSemaphorePermit,
}

impl UploadLimiter {
    pub(super) fn new(spool_limit_bytes: u64, upload_limit_bytes: u64) -> Option<Self> {
        if upload_limit_bytes == 0 || upload_limit_bytes > spool_limit_bytes {
            return None;
        }
        let spool_mib = usize::try_from(spool_limit_bytes.div_ceil(1024 * 1024)).ok()?;
        let permits_per_upload = u32::try_from(upload_limit_bytes.div_ceil(1024 * 1024)).ok()?;
        if spool_mib == 0 || permits_per_upload == 0 || (permits_per_upload as usize) > spool_mib {
            return None;
        }
        Some(Self {
            spool_mib: Arc::new(Semaphore::new(spool_mib)),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOADS)),
            permits_per_upload,
            body_timeout: DEFAULT_BODY_TIMEOUT,
        })
    }

    pub(super) fn acquire(&self) -> Result<UploadPermit> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Status(StatusCode::SERVICE_UNAVAILABLE))?;
        let spool = self
            .spool_mib
            .clone()
            .try_acquire_many_owned(self.permits_per_upload)
            .map_err(|_| Failure::Status(StatusCode::SERVICE_UNAVAILABLE))?;
        Ok(UploadPermit {
            _spool: spool,
            _slot: slot,
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct BodyOptions {
    pub(super) drawio: bool,
    pub(super) page_content: bool,
}

fn field_value_limit(key: &str, page_content: bool) -> usize {
    if page_content && matches!(key, "html" | "markdown") {
        MAX_PAGE_VALUE
    } else {
        MAX_VALUE
    }
}

#[derive(Default)]
pub(super) struct Fields(pub(super) Vec<(String, String)>);

impl Fields {
    fn bounded(
        pairs: impl IntoIterator<Item = (String, String)>,
        drawio: Option<usize>,
        page_content: bool,
    ) -> Result<Self> {
        let mut fields = Vec::new();
        let mut ordinary_budget = MAX_BODY;
        let mut drawing_seen = false;
        for (key, value) in pairs {
            if fields.len() >= MAX_FIELDS || key.len() > MAX_KEY {
                return Err(too_large());
            }
            let limit = if let Some(limit) = drawio.filter(|_| key == "image") {
                if std::mem::replace(&mut drawing_seen, true) {
                    return Err(bad_request());
                }
                limit
            } else {
                ordinary_budget = ordinary_budget
                    .checked_sub(key.len() + value.len())
                    .ok_or_else(too_large)?;
                field_value_limit(&key, page_content)
            };
            if value.len() > limit {
                return Err(too_large());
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
#[derive(Default)]
pub(super) struct QueryParams(Vec<(String, String)>);

impl QueryParams {
    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        if value.len() > MAX_QUERY_BYTES {
            return Err(Failure::Status(StatusCode::URI_TOO_LONG));
        }
        let mut pairs = Vec::new();
        for (key, val) in url::form_urlencoded::parse(value) {
            if pairs.len() >= MAX_QUERY_PAIRS || key.len() > MAX_QUERY_KEY || val.len() > MAX_QUERY_VALUE {
                return Err(Failure::Status(StatusCode::URI_TOO_LONG));
            }
            pairs.push((key.into_owned(), val.into_owned()));
        }
        Ok(Self(pairs))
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

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

struct FormUrlEncodedBytes<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Iterator for FormUrlEncodedBytes<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.pos)?;
        if byte == b'+' {
            self.pos += 1;
            return Some(b' ');
        }
        if byte == b'%'
            && let Some(&hi_b) = self.bytes.get(self.pos + 1)
            && let Some(&lo_b) = self.bytes.get(self.pos + 2)
            && let Some(hi) = hex_val(hi_b)
            && let Some(lo) = hex_val(lo_b)
        {
            self.pos += 3;
            return Some((hi << 4) | lo);
        }
        self.pos += 1;
        Some(byte)
    }
}

/// Decodes one `application/x-www-form-urlencoded` component on the stack with
/// zero heap allocation, returning `(decoded_utf8_len, decoded_equals_version)`
/// when the lossy UTF-8 byte length stays within `max_utf8_len`.
fn decode_form_component(raw: &[u8], max_utf8_len: usize) -> Option<(usize, bool)> {
    const VERSION: &[u8] = b"version";
    let mut iter = FormUrlEncodedBytes { bytes: raw, pos: 0 };
    let mut buf = [0u8; 256];
    let mut len = 0usize;
    let mut utf8_len = 0usize;
    let mut raw_idx = 0usize;
    let mut matches_version = true;

    loop {
        while len < buf.len() {
            let Some(byte) = iter.next() else {
                break;
            };
            if raw_idx < VERSION.len() {
                if byte != VERSION[raw_idx] {
                    matches_version = false;
                }
            } else {
                matches_version = false;
            }
            raw_idx += 1;
            buf[len] = byte;
            len += 1;
        }
        let eof = len < buf.len();
        let mut pos = 0usize;
        while pos < len {
            match std::str::from_utf8(&buf[pos..len]) {
                Ok(valid) => {
                    utf8_len += valid.len();
                    pos = len;
                }
                Err(err) => {
                    utf8_len += err.valid_up_to();
                    pos += err.valid_up_to();
                    if let Some(invalid_len) = err.error_len() {
                        utf8_len += '\u{FFFD}'.len_utf8();
                        pos += invalid_len;
                    } else if eof {
                        utf8_len += '\u{FFFD}'.len_utf8();
                        pos = len;
                    } else {
                        break;
                    }
                }
            }
            if utf8_len > max_utf8_len {
                return None;
            }
        }
        let carry = len - pos;
        buf.copy_within(pos..len, 0);
        len = carry;
        if eof {
            break;
        }
    }
    Some((utf8_len, matches_version && raw_idx == VERSION.len()))
}

/// Checks whether a static asset query carries a non-empty `version` parameter
/// using zero heap allocation and matching `QueryParams::parse` decoding and
/// decoded-length bounds.
pub(super) fn query_has_version(value: &[u8]) -> bool {
    if value.len() > MAX_QUERY_BYTES {
        return false;
    }
    let mut non_empty = false;
    let mut seen = 0usize;
    for pair in value.split(|&b| b == b'&') {
        if pair.is_empty() {
            continue;
        }
        seen += 1;
        if seen > MAX_QUERY_PAIRS {
            return false;
        }
        let (raw_key, raw_val) = match pair.iter().position(|&b| b == b'=') {
            Some(eq) => (&pair[..eq], &pair[eq + 1..]),
            None => (pair, &[][..]),
        };
        let Some((_, is_version)) = decode_form_component(raw_key, MAX_QUERY_KEY) else {
            return false;
        };
        let Some((val_len, _)) = decode_form_component(raw_val, MAX_QUERY_VALUE) else {
            return false;
        };
        if is_version {
            non_empty = val_len > 0;
        }
    }
    non_empty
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
    // Declared before `upload_permit` so Rust drops open temp files before releasing the permit.
    pub files: Vec<UploadedFile>,
    pub upload_permit: Option<UploadPermit>,
}

impl ParsedBody {
    pub(super) fn effective_method(&self, original: Method) -> Method {
        if original != Method::POST || !self.is_form {
            return original;
        }
        let value = self.form.text("_method");
        if value.eq_ignore_ascii_case("PUT") {
            Method::PUT
        } else if value.eq_ignore_ascii_case("PATCH") {
            Method::PATCH
        } else if value.eq_ignore_ascii_case("DELETE") {
            Method::DELETE
        } else {
            original
        }
    }
}

fn too_large() -> Failure {
    Failure::Status(StatusCode::PAYLOAD_TOO_LARGE)
}

fn bad_request() -> Failure {
    Failure::Status(StatusCode::BAD_REQUEST)
}

fn request_timeout() -> Failure {
    Failure::Status(StatusCode::REQUEST_TIMEOUT)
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

pub(super) async fn parse_body(
    headers: &HeaderMap,
    body: Body,
    upload_limit: u64,
    limiter: &UploadLimiter,
    options: BodyOptions,
) -> Result<ParsedBody> {
    let BodyOptions { drawio, page_content } = options;
    let drawing_limit = drawio
        .then(|| (upload_limit.div_ceil(3).saturating_mul(4) as usize).saturating_add(DRAWIO_PREFIX.len()));
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    if mime.eq_ignore_ascii_case("multipart/form-data") {
        let permit = limiter.acquire()?;
        let mut parsed = timeout(
            limiter.body_timeout,
            multipart(
                content_type,
                headers,
                body,
                upload_limit,
                drawing_limit,
                page_content,
            ),
        )
        .await
        .map_err(|_| request_timeout())??;
        parsed.upload_permit = Some(permit);
        return Ok(parsed);
    }

    let permit = drawio.then(|| limiter.acquire()).transpose()?;
    // Percent encoding can triple wire size. JSON can use a six-byte Unicode escape.
    let expansion = if mime == "application/json" { 6 } else { 3 };
    let body_limit = MAX_BODY.saturating_add(drawing_limit.unwrap_or(0).saturating_mul(expansion));
    let bytes = timeout(limiter.body_timeout, to_bytes(body, body_limit))
        .await
        .map_err(|_| request_timeout())?
        .map_err(|_| too_large())?;
    match mime {
        "application/x-www-form-urlencoded" => Ok(ParsedBody {
            form: Fields::bounded(
                url::form_urlencoded::parse(&bytes).into_owned(),
                drawing_limit,
                page_content,
            )?,
            upload_permit: permit,
            is_form: true,
            ..Default::default()
        }),
        "application/json" if !bytes.is_empty() => {
            let json_body = parse_bounded_json(&bytes, drawing_limit, page_content)?;
            let form = match &json_body {
                Value::Object(object) => scalar_fields(object, drawing_limit, page_content)?,
                Value::Array(_) => Fields::default(),
                _ => return Err(bad_request()),
            };
            Ok(ParsedBody {
                form,
                json_body: if drawio { None } else { Some(json_body) },
                upload_permit: permit,
                ..Default::default()
            })
        }
        _ => Ok(ParsedBody::default()),
    }
}

fn parse_bounded_json(bytes: &[u8], drawing_limit: Option<usize>, page_content: bool) -> Result<Value> {
    let mut budget = JsonBudget::new();
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = BoundedValueSeed {
        budget: &mut budget,
        root_drawing_limit: drawing_limit,
        root_page_content: page_content,
        value_string_limit: None,
        charge_ordinary: true,
    }
    .deserialize(&mut deserializer)
    .map_err(|err| {
        if err.to_string().contains(JSON_BUDGET_SENTINEL) {
            too_large()
        } else {
            bad_request()
        }
    })?;
    deserializer.end().map_err(|_| bad_request())?;
    Ok(value)
}

struct JsonBudget {
    remaining_nodes: usize,
    ordinary_bytes: usize,
    drawing_seen: bool,
}

impl JsonBudget {
    fn new() -> Self {
        Self {
            remaining_nodes: MAX_JSON_NODES,
            ordinary_bytes: MAX_BODY,
            drawing_seen: false,
        }
    }

    fn charge_node<E: de::Error>(&mut self) -> std::result::Result<(), E> {
        if self.remaining_nodes == 0 {
            return Err(E::custom(JSON_BUDGET_SENTINEL));
        }
        self.remaining_nodes -= 1;
        Ok(())
    }

    fn charge_ordinary_bytes<E: de::Error>(&mut self, len: usize) -> std::result::Result<(), E> {
        self.ordinary_bytes = self
            .ordinary_bytes
            .checked_sub(len)
            .ok_or_else(|| E::custom(JSON_BUDGET_SENTINEL))?;
        Ok(())
    }

    fn charge_key<E: de::Error>(&mut self, len: usize) -> std::result::Result<(), E> {
        self.charge_node()?;
        if len > MAX_KEY {
            return Err(E::custom(JSON_BUDGET_SENTINEL));
        }
        self.charge_ordinary_bytes(len)
    }

    fn charge_string<E: de::Error>(
        &mut self,
        len: usize,
        value_string_limit: Option<usize>,
        charge_ordinary: bool,
    ) -> std::result::Result<(), E> {
        self.charge_node()?;
        let limit = value_string_limit.unwrap_or(MAX_VALUE);
        if len > limit {
            return Err(E::custom(JSON_BUDGET_SENTINEL));
        }
        if charge_ordinary {
            self.charge_ordinary_bytes(len)?;
        }
        Ok(())
    }
}

struct BoundedKeySeed<'a> {
    budget: &'a mut JsonBudget,
}

impl<'de> DeserializeSeed<'de> for BoundedKeySeed<'_> {
    type Value = String;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> std::result::Result<String, D::Error> {
        deserializer.deserialize_string(BoundedKeyVisitor { budget: self.budget })
    }
}

struct BoundedKeyVisitor<'a> {
    budget: &'a mut JsonBudget,
}

impl Visitor<'_> for BoundedKeyVisitor<'_> {
    type Value = String;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object key")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<String, E> {
        self.budget.charge_key(v.len())?;
        Ok(v.to_owned())
    }

    fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<String, E> {
        self.budget.charge_key(v.len())?;
        Ok(v)
    }
}

struct BoundedValueSeed<'a> {
    budget: &'a mut JsonBudget,
    root_drawing_limit: Option<usize>,
    root_page_content: bool,
    value_string_limit: Option<usize>,
    charge_ordinary: bool,
}

impl<'de> DeserializeSeed<'de> for BoundedValueSeed<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> std::result::Result<Value, D::Error> {
        deserializer.deserialize_any(BoundedValueVisitor {
            budget: self.budget,
            root_drawing_limit: self.root_drawing_limit,
            root_page_content: self.root_page_content,
            value_string_limit: self.value_string_limit,
            charge_ordinary: self.charge_ordinary,
        })
    }
}

struct BoundedValueVisitor<'a> {
    budget: &'a mut JsonBudget,
    root_drawing_limit: Option<usize>,
    root_page_content: bool,
    value_string_limit: Option<usize>,
    charge_ordinary: bool,
}

impl<'de> Visitor<'de> for BoundedValueVisitor<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Value, E> {
        self.budget.charge_node()?;
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Value, E> {
        self.budget.charge_node()?;
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Value, E> {
        self.budget.charge_node()?;
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Value, E> {
        self.budget.charge_node()?;
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("invalid JSON number"))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Value, E> {
        self.budget
            .charge_string(v.len(), self.value_string_limit, self.charge_ordinary)?;
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Value, E> {
        self.budget
            .charge_string(v.len(), self.value_string_limit, self.charge_ordinary)?;
        Ok(Value::String(v))
    }

    fn visit_none<E: de::Error>(self) -> std::result::Result<Value, E> {
        self.budget.charge_node()?;
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<Value, E> {
        self.budget.charge_node()?;
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Value, A::Error> {
        self.budget.charge_node()?;
        let mut out = Vec::new();
        while let Some(value) = seq.next_element_seed(BoundedValueSeed {
            budget: self.budget,
            root_drawing_limit: None,
            root_page_content: false,
            value_string_limit: None,
            charge_ordinary: true,
        })? {
            out.push(value);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Value, A::Error> {
        self.budget.charge_node()?;
        let mut out = Map::new();
        while let Some(key) = map.next_key_seed(BoundedKeySeed { budget: self.budget })? {
            let (value_string_limit, charge_ordinary) =
                if let Some(limit) = self.root_drawing_limit.filter(|_| key == "image") {
                    if std::mem::replace(&mut self.budget.drawing_seen, true) {
                        return Err(de::Error::custom("duplicate image field"));
                    }
                    (Some(limit), false)
                } else if self.root_page_content && matches!(key.as_str(), "html" | "markdown") {
                    (Some(MAX_PAGE_VALUE), true)
                } else {
                    (None, true)
                };
            let value = map.next_value_seed(BoundedValueSeed {
                budget: self.budget,
                root_drawing_limit: None,
                root_page_content: false,
                value_string_limit,
                charge_ordinary,
            })?;
            out.insert(key, value);
        }
        Ok(Value::Object(out))
    }
}

fn scalar_fields(
    object: &Map<String, Value>,
    drawing_limit: Option<usize>,
    page_content: bool,
) -> Result<Fields> {
    if object.len() > MAX_FIELDS || object.keys().any(|key| key.len() > MAX_KEY) {
        return Err(too_large());
    }
    Fields::bounded(
        object.iter().filter_map(|(key, value)| {
            let scalar = match value {
                Value::String(value) => value.clone(),
                Value::Bool(_) | Value::Number(_) => value.to_string(),
                _ => return None,
            };
            Some((key.clone(), scalar))
        }),
        drawing_limit,
        page_content,
    )
}

async fn multipart(
    content_type: &str,
    headers: &HeaderMap,
    body: Body,
    upload_limit: u64,
    drawing_limit: Option<usize>,
    page_content: bool,
) -> Result<ParsedBody> {
    // The upload allowance is for file data, with a separate budget for form data and framing.
    let stream_limit = drawing_limit
        .map_or(upload_limit, |limit| limit as u64)
        .saturating_add(MAX_BODY as u64);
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
    let mut drawing_seen = false;
    while let Some(mut part) = multipart.next_field().await.map_err(multipart_error)? {
        let Some(name) = part.name().filter(|n| !n.is_empty()).map(str::to_owned) else {
            return Err(bad_request());
        };
        if name.len() > MAX_KEY {
            return Err(too_large());
        }
        if let Some(file_name) = part.file_name().map(str::to_owned) {
            if drawing_limit.is_some() {
                return Err(bad_request());
            }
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
            let is_drawing = drawing_limit.is_some() && name == "image";
            if is_drawing && std::mem::replace(&mut drawing_seen, true) {
                return Err(bad_request());
            }
            let limit = drawing_limit
                .filter(|_| is_drawing)
                .unwrap_or_else(|| field_value_limit(&name, page_content));
            let mut bytes = Vec::new();
            while let Some(chunk) = part.chunk().await.map_err(multipart_error)? {
                if bytes.len() + chunk.len() > limit {
                    return Err(too_large());
                }
                if !is_drawing {
                    text_budget = text_budget.checked_sub(chunk.len()).ok_or_else(too_large)?;
                }
                bytes.extend_from_slice(&chunk);
            }
            // Multer previously decoded text with the part's declared charset (UTF-8 by default).
            let charset = part.content_type().and_then(|mime| mime.get_param("charset"));
            let encoding = charset
                .and_then(|label| encoding_rs::Encoding::for_label(label.as_str().as_bytes()))
                .unwrap_or(encoding_rs::UTF_8);
            let (value, _, _) = encoding.decode(&bytes);
            if !is_drawing {
                text_budget = text_budget
                    .checked_sub(name.len() + value.len().saturating_sub(bytes.len()))
                    .ok_or_else(too_large)?;
            }
            if value.len() > limit {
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
        upload_permit: None,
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

    fn test_limiter(spool_bytes: u64, upload_bytes: u64) -> UploadLimiter {
        UploadLimiter::new(spool_bytes, upload_bytes).unwrap_or_else(|| UploadLimiter {
            spool_mib: Arc::new(Semaphore::new(64)),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOADS)),
            permits_per_upload: 1,
            body_timeout: DEFAULT_BODY_TIMEOUT,
        })
    }

    #[test]
    fn only_form_posts_can_override_to_supported_methods() {
        for (value, expected) in [
            ("pUt", Method::PUT),
            ("PATCH", Method::PATCH),
            ("delete", Method::DELETE),
            ("GET", Method::POST),
        ] {
            let mut parsed = ParsedBody {
                form: Fields(vec![("_method".into(), value.into())]),
                is_form: true,
                ..Default::default()
            };
            assert_eq!(parsed.effective_method(Method::POST), expected);
            assert_eq!(parsed.effective_method(Method::GET), Method::GET);
            parsed.is_form = false;
            assert_eq!(parsed.effective_method(Method::POST), Method::POST);
        }
    }

    #[test]
    fn query_keeps_repeated_and_bracketed_values() -> std::result::Result<(), &'static str> {
        let params = QueryParams::parse(
            b"types[]=page&types%5B%5D=book&exact[]=hello+world&tags[]=one&tags[]=two&filters[created_by]=me&sort=a&sort=b",
        )
        .map_err(|_| "valid query rejected")?;
        assert_eq!(params.get_all("types[]").collect::<Vec<_>>(), ["page", "book"]);
        assert_eq!(params.get_all("tags[]").collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(params.get("exact[]"), Some("hello world"));
        assert_eq!(params.get("filters[created_by]"), Some("me"));
        assert_eq!(params.get("sort"), Some("b"));
        assert!(query_has_version(b"version=&version=pinned"));
        assert!(!query_has_version(b"version=pinned&version="));
        Ok(())
    }

    #[test]
    fn query_enforces_raw_pair_key_and_value_bounds() {
        let oversized_raw = "a=1&".repeat(MAX_QUERY_BYTES / 4 + 2);
        assert!(matches!(
            QueryParams::parse(oversized_raw.as_bytes()),
            Err(Failure::Status(StatusCode::URI_TOO_LONG))
        ));
        let too_many_pairs = "a=1&".repeat(MAX_QUERY_PAIRS + 1);
        assert!(matches!(
            QueryParams::parse(too_many_pairs.as_bytes()),
            Err(Failure::Status(StatusCode::URI_TOO_LONG))
        ));
        let long_key = format!("{}=1", "k".repeat(MAX_QUERY_KEY + 1));
        assert!(matches!(
            QueryParams::parse(long_key.as_bytes()),
            Err(Failure::Status(StatusCode::URI_TOO_LONG))
        ));
        let long_val = format!("k={}", "v".repeat(MAX_QUERY_VALUE + 1));
        assert!(matches!(
            QueryParams::parse(long_val.as_bytes()),
            Err(Failure::Status(StatusCode::URI_TOO_LONG))
        ));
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
        let limiter = test_limiter(64 * 1024 * 1024, 1024 * 1024);
        let parsed = parse_body(
            &headers,
            Body::from(source.to_string()),
            0,
            &limiter,
            BodyOptions::default(),
        )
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
    async fn typed_json_enforces_decoded_node_budget() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse()?);
        let limiter = test_limiter(64 * 1024 * 1024, 1024 * 1024);
        let wide = format!("[{}]", vec!["0"; MAX_JSON_NODES + 1].join(","));
        assert!(wide.len() < MAX_BODY);
        assert!(matches!(
            parse_body(
                &headers,
                Body::from(wide),
                1024 * 1024,
                &limiter,
                BodyOptions::default(),
            )
            .await,
            Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn urlencoded_and_json_limits_are_independent_of_the_upload_limit()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let limiter = test_limiter(256 * 1024 * 1024, 50 * 1024 * 1024);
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
                    parse_body(
                        &headers,
                        Body::from(source),
                        50 * 1024 * 1024,
                        &limiter,
                        BodyOptions::default(),
                    )
                    .await,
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
        let limiter = test_limiter(64 * 1024 * 1024, 1024 * 1024);
        let bytes = b"--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"image.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\xff\r\n--boundary\r\nContent-Disposition: form-data; name=\"_token\"\r\n\r\nabc\r\n--boundary\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nPATCH\r\n--boundary--\r\n";
        let chunked = || {
            Body::from_stream(stream::iter(
                bytes
                    .chunks(7)
                    .map(|part| Ok::<_, Infallible>(Bytes::from_static(part))),
            ))
        };
        assert!(matches!(
            parse_body(&headers, chunked(), 1, &limiter, BodyOptions::default()).await,
            Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
        ));
        let mut parsed = parse_body(&headers, chunked(), 2, &limiter, BodyOptions::default())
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

    #[tokio::test]
    async fn multipart_rejects_unnamed_parts_and_enforces_spool_permits_and_timeout()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=boundary".parse()?,
        );
        // Single-upload spool budget: second concurrent upload must fail with 503 until first drops.
        let limiter = UploadLimiter::new(2 * 1024 * 1024, 2 * 1024 * 1024).ok_or("limiter")?;
        let unnamed = b"--boundary\r\nContent-Disposition: form-data\r\n\r\nignored\r\n--boundary--\r\n";
        assert!(matches!(
            parse_body(
                &headers,
                Body::from(&unnamed[..]),
                2 * 1024 * 1024,
                &limiter,
                BodyOptions::default(),
            )
            .await,
            Err(Failure::Status(StatusCode::BAD_REQUEST))
        ));

        let valid = b"--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\n\r\nhi\r\n--boundary--\r\n";
        let first = parse_body(
            &headers,
            Body::from(&valid[..]),
            2 * 1024 * 1024,
            &limiter,
            BodyOptions::default(),
        )
        .await
        .map_err(|_| "first upload rejected")?;
        assert!(matches!(
            parse_body(
                &headers,
                Body::from(&valid[..]),
                2 * 1024 * 1024,
                &limiter,
                BodyOptions::default(),
            )
            .await,
            Err(Failure::Status(StatusCode::SERVICE_UNAVAILABLE))
        ));
        drop(first);
        let second = parse_body(
            &headers,
            Body::from(&valid[..]),
            2 * 1024 * 1024,
            &limiter,
            BodyOptions::default(),
        )
        .await
        .map_err(|_| "second upload after drop rejected")?;
        drop(second);

        let mut fast_timeout = limiter;
        fast_timeout.body_timeout = Duration::from_millis(20);
        let stalled = Body::from_stream(stream::pending::<std::result::Result<Bytes, Infallible>>());
        assert!(matches!(
            parse_body(
                &headers,
                stalled,
                2 * 1024 * 1024,
                &fast_timeout,
                BodyOptions::default(),
            )
            .await,
            Err(Failure::Status(StatusCode::REQUEST_TIMEOUT))
        ));
        assert!(UploadLimiter::new(1024 * 1024, 2 * 1024 * 1024).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn drawio_body_holds_an_upload_permit_and_obeys_the_read_timeout()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let limit = 2 * 1024 * 1024;
        let mut limiter = UploadLimiter::new(limit, limit).ok_or("limiter")?;
        limiter.body_timeout = Duration::from_millis(100);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse()?);
        let drawio_opts = BodyOptions {
            drawio: true,
            page_content: false,
        };
        let body = || Body::from(r#"{"image":"data:image/png;base64,abc="}"#);
        let first = parse_body(&headers, body(), limit, &limiter, drawio_opts)
            .await
            .map_err(|_| "first drawing rejected")?;
        assert!(matches!(
            parse_body(&headers, body(), limit, &limiter, drawio_opts).await,
            Err(Failure::Status(StatusCode::SERVICE_UNAVAILABLE))
        ));
        drop(first);
        let stalled = Body::from_stream(stream::pending::<std::result::Result<Bytes, Infallible>>());
        assert!(matches!(
            parse_body(&headers, stalled, limit, &limiter, drawio_opts).await,
            Err(Failure::Status(StatusCode::REQUEST_TIMEOUT))
        ));
        assert!(
            parse_body(&headers, body(), limit, &limiter, drawio_opts)
                .await
                .is_ok()
        );

        // Enlarged draw.io JSON body limit only applies to the single top-level `image` string.
        let large_value = "a".repeat(MAX_VALUE + 1);
        let valid_drawing = format!(r#"{{"image":"{DRAWIO_PREFIX}{large_value}"}}"#);
        let parsed = parse_body(&headers, Body::from(valid_drawing), limit, &limiter, drawio_opts)
            .await
            .map_err(|_| "top-level drawing exceeding 1 MiB should pass when under upload limit")?;
        assert_eq!(
            parsed.form.text("image").len(),
            DRAWIO_PREFIX.len() + MAX_VALUE + 1
        );
        drop(parsed);

        for oversized in [
            format!(r#"{{"nested":["{large_value}"]}}"#),
            format!(r#"{{"nested":{{"image":"{large_value}"}}}}"#),
            format!(r#"{{"image":["{large_value}"]}}"#),
            format!(r#"{{"other":"{large_value}"}}"#),
            format!(r#"{{"{}":"ok"}}"#, "k".repeat(MAX_KEY + 1)),
            format!(
                r#"{{"a":"{s}","b":"{s}","c":"{s}","d":"{s}","e":"x"}}"#,
                s = "a".repeat(MAX_VALUE)
            ),
        ] {
            assert!(
                matches!(
                    parse_body(&headers, Body::from(oversized), limit, &limiter, drawio_opts).await,
                    Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
                ),
                "oversized non-image JSON string must be rejected with 413"
            );
        }
        let duplicate_image = format!(r#"{{"image":"a","image":"{large_value}"}}"#);
        assert!(matches!(
            parse_body(
                &headers,
                Body::from(duplicate_image),
                limit,
                &limiter,
                drawio_opts,
            )
            .await,
            Err(Failure::Status(StatusCode::BAD_REQUEST))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn page_content_routes_allow_two_mib_html_and_markdown_while_bounding_other_fields()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let limiter = test_limiter(64 * 1024 * 1024, 1024 * 1024);
        let page_opts = BodyOptions {
            drawio: false,
            page_content: true,
        };
        let big = "a".repeat(MAX_PAGE_VALUE);
        let over = "a".repeat(MAX_PAGE_VALUE + 1);
        let over_ordinary = "a".repeat(MAX_VALUE + 1);

        let mut json_headers = HeaderMap::new();
        json_headers.insert(header::CONTENT_TYPE, "application/json".parse()?);
        for key in ["html", "markdown"] {
            let ok_body = json!({ key: &big }).to_string();
            let parsed = parse_body(&json_headers, Body::from(ok_body.clone()), 0, &limiter, page_opts)
                .await
                .map_err(|_| "2 MiB page field should be accepted on page route")?;
            assert_eq!(parsed.form.text(key).len(), MAX_PAGE_VALUE);
            assert!(matches!(
                parse_body(
                    &json_headers,
                    Body::from(ok_body),
                    0,
                    &limiter,
                    BodyOptions::default()
                )
                .await,
                Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
            ));
            let too_big = json!({ key: &over }).to_string();
            assert!(matches!(
                parse_body(&json_headers, Body::from(too_big), 0, &limiter, page_opts).await,
                Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
            ));
        }
        assert!(matches!(
            parse_body(
                &json_headers,
                Body::from(json!({ "name": &over_ordinary }).to_string()),
                0,
                &limiter,
                page_opts,
            )
            .await,
            Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
        ));

        let mut form_headers = HeaderMap::new();
        form_headers.insert(header::CONTENT_TYPE, "application/x-www-form-urlencoded".parse()?);
        let form_ok = format!("html={big}");
        let parsed = parse_body(&form_headers, Body::from(form_ok), 0, &limiter, page_opts)
            .await
            .map_err(|_| "2 MiB urlencoded html should be accepted on page route")?;
        assert_eq!(parsed.form.text("html").len(), MAX_PAGE_VALUE);
        assert!(matches!(
            parse_body(
                &form_headers,
                Body::from(format!("name={over_ordinary}")),
                0,
                &limiter,
                page_opts,
            )
            .await,
            Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))
        ));
        Ok(())
    }

    #[test]
    fn query_has_version_matches_form_urlencoded_semantics_and_decoded_bounds() {
        let encoded_200_key = "%41".repeat(200);
        let encoded_2000_val = "%41".repeat(2000);
        let invalid_utf8_1500 = "%ff".repeat(1500);
        let boundary_multibyte = format!("{}%c3%a9x", "a".repeat(255));
        let trailing_incomplete_256 = format!("{}%c3", "a".repeat(255));
        let max_valid_key = "k".repeat(MAX_QUERY_KEY);
        let over_key = "k".repeat(MAX_QUERY_KEY + 1);
        let too_many_pairs = "a=1&".repeat(MAX_QUERY_PAIRS + 1);
        let cases: Vec<(Vec<u8>, bool)> = vec![
            (b"".to_vec(), false),
            (b"version=1".to_vec(), true),
            (b"version=".to_vec(), false),
            (b"version=1&%76ersion=".to_vec(), false),
            (b"version=1&%76ersion".to_vec(), false),
            (b"%76ersion=1".to_vec(), true),
            (b"%56ersion=1".to_vec(), false),
            (b"version=+".to_vec(), true),
            (b"version+1=x".to_vec(), false),
            (b"%%76ersion=1".to_vec(), false),
            (b"%76ersion=%2".to_vec(), true),
            (format!("version=1&{encoded_200_key}=ok").into_bytes(), true),
            (format!("version=1&pad={encoded_2000_val}").into_bytes(), true),
            (format!("version=1&pad={invalid_utf8_1500}").into_bytes(), false),
            (format!("version=1&b={boundary_multibyte}").into_bytes(), true),
            (
                format!("version=1&b={trailing_incomplete_256}").into_bytes(),
                true,
            ),
            (format!("version=1&{max_valid_key}=1").into_bytes(), true),
            (format!("version=1&{over_key}=1").into_bytes(), false),
            (format!("version=1&{too_many_pairs}").into_bytes(), false),
        ];
        for (raw, expected) in cases {
            let reference = QueryParams::parse(&raw).is_ok_and(|q| !q.text("version").is_empty());
            assert_eq!(
                reference,
                expected,
                "reference mismatch for {:?}",
                String::from_utf8_lossy(&raw)
            );
            assert_eq!(
                query_has_version(&raw),
                reference,
                "scanner diverged from QueryParams::parse for {:?}",
                String::from_utf8_lossy(&raw)
            );
        }
    }
}
