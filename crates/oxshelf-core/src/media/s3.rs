use std::{io, time::Duration};

use serde::Deserialize;

use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    Client, Method, Request, Response, StatusCode,
    header::{self, HeaderValue},
};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use url::{Host, Url};

use crate::{
    DomainError, DomainResult,
    config::{ConfigError, OxShelfConfig},
};

const ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const EMPTY_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

pub(super) fn path_encode(key: &str) -> String {
    key.split('/')
        .map(|s| utf8_percent_encode(s, ENCODE).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

pub(super) fn http_url(value: &str, setting: &'static str) -> Result<Url, ConfigError> {
    let url = Url::parse(value).map_err(|_| ConfigError::Invalid(setting))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::Invalid(setting));
    }
    Ok(url)
}

pub(super) struct S3 {
    client: Client,
    base: Url,
    key: String,
    secret: String,
    region: String,
}

impl S3 {
    pub(super) fn new(config: &OxShelfConfig) -> Result<Self, ConfigError> {
        let field = |key| {
            config
                .get(key)
                .filter(|v| !v.is_empty())
                .ok_or(ConfigError::Invalid(key))
        };
        let key = field("STORAGE_S3_KEY")?;
        if !key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err(ConfigError::Invalid("STORAGE_S3_KEY"));
        }
        let secret = field("STORAGE_S3_SECRET")?;
        let bucket = field("STORAGE_S3_BUCKET")?;
        let region = field("STORAGE_S3_REGION")?;
        if bucket.starts_with('.')
            || bucket.ends_with('.')
            || bucket.contains("..")
            || !bucket
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'.')
            || !region
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err(ConfigError::Invalid("STORAGE_S3_BUCKET or STORAGE_S3_REGION"));
        }
        let custom = config.get("STORAGE_S3_ENDPOINT").filter(|v| !v.is_empty());
        let default = format!("https://s3.{region}.amazonaws.com");
        let mut base = http_url(custom.unwrap_or(&default), "STORAGE_S3_ENDPOINT")?;
        let style = config
            .get("STORAGE_S3_USE_PATH_STYLE_ENDPOINT")
            .or_else(|| config.get("STORAGE_S3_PATH_STYLE"));
        let path_style = match style.map(str::to_ascii_lowercase).as_deref() {
            None => custom.is_some() || bucket.contains('.'),
            Some("true" | "(true)" | "1") => true,
            Some("false" | "(false)" | "0") => false,
            _ => return Err(ConfigError::Invalid("STORAGE_S3_USE_PATH_STYLE_ENDPOINT")),
        };
        if path_style {
            base.path_segments_mut()
                .map_err(|()| ConfigError::Invalid("STORAGE_S3_ENDPOINT"))?
                .pop_if_empty()
                .push(bucket);
        } else {
            let Some(Host::Domain(host)) = base.host() else {
                return Err(ConfigError::Invalid("STORAGE_S3_ENDPOINT"));
            };
            base.set_host(Some(&format!("{bucket}.{host}")))
                .map_err(|_| ConfigError::Invalid("STORAGE_S3_ENDPOINT"))?;
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| ConfigError::Invalid("S3 HTTP client"))?;
        Ok(Self {
            client,
            base,
            key: key.into(),
            secret: secret.into(),
            region: region.into(),
        })
    }

    pub(super) fn base(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    pub(super) fn request(
        &self,
        method: Method,
        key: &str,
        digest: Option<&str>,
    ) -> DomainResult<reqwest::RequestBuilder> {
        let url =
            Url::parse(&format!("{}/{}", self.base(), path_encode(key))).map_err(|_| DomainError::Storage)?;
        Ok(self
            .client
            .request(method, url)
            .header("x-amz-content-sha256", digest.unwrap_or(EMPTY_HASH)))
    }

    pub(super) async fn execute(&self, builder: reqwest::RequestBuilder) -> DomainResult<Response> {
        let mut request = builder.build().map_err(|_| DomainError::Storage)?;
        self.authorize(&mut request, OffsetDateTime::now_utc())?;
        self.client
            .execute(request)
            .await
            .map_err(|_| DomainError::Storage)
    }

    fn authorize(&self, request: &mut Request, now: OffsetDateTime) -> DomainResult<()> {
        let url = request.url();
        let host = match url.port() {
            Some(port) => format!("{}:{port}", url.host().ok_or(DomainError::Storage)?),
            None => url.host().ok_or(DomainError::Storage)?.to_string(),
        };
        let day = format!("{:04}{:02}{:02}", now.year(), u8::from(now.month()), now.day());
        let date = format!("{day}T{:02}{:02}{:02}Z", now.hour(), now.minute(), now.second());
        let headers = request.headers_mut();
        headers.remove(header::AUTHORIZATION);
        headers.insert(
            header::HOST,
            HeaderValue::from_str(&host).map_err(|_| DomainError::Storage)?,
        );
        headers.insert(
            "x-amz-date",
            HeaderValue::from_str(&date).map_err(|_| DomainError::Storage)?,
        );
        let (canonical, signed_headers) = canonical_request(request)?;
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        );
        let date_key = sign(format!("AWS4{}", self.secret).as_bytes(), day.as_bytes())?;
        let region_key = sign(&date_key, self.region.as_bytes())?;
        let service_key = sign(&region_key, b"s3")?;
        let signing_key = sign(&service_key, b"aws4_request")?;
        let signature = hex::encode(sign(&signing_key, to_sign.as_bytes())?);
        let mut auth = HeaderValue::from_str(&format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.key,
        ))
        .map_err(|_| DomainError::Storage)?;
        auth.set_sensitive(true);
        request.headers_mut().insert(header::AUTHORIZATION, auth);
        Ok(())
    }

    pub(super) async fn send(
        &self,
        req: reqwest::RequestBuilder,
        expected: StatusCode,
    ) -> DomainResult<Response> {
        let response = self.execute(req).await?;
        match response.status() {
            actual if actual == expected => Ok(response),
            StatusCode::NOT_FOUND => Err(DomainError::NotFound),
            _ => Err(DomainError::Storage),
        }
    }

    pub(super) async fn list_keys(
        &self,
        prefix: &str,
        mut matches: impl FnMut(&str) -> bool,
    ) -> DomainResult<Vec<String>> {
        let mut token: Option<String> = None;
        let mut keys = Vec::new();
        loop {
            let prefix = utf8_percent_encode(prefix, ENCODE);
            let mut query = format!("encoding-type=url&list-type=2&prefix={prefix}");
            if let Some(token) = &token {
                query = format!(
                    "continuation-token={}&{query}",
                    utf8_percent_encode(token, ENCODE)
                );
            }
            let url = Url::parse(&format!("{}/?{query}", self.base())).map_err(|_| DomainError::Storage)?;
            let request = self.client.get(url).header("x-amz-content-sha256", EMPTY_HASH);
            let mut response = self.send(request, StatusCode::OK).await?;
            let mut xml = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| DomainError::Storage)? {
                if xml.len() + chunk.len() > 8 * 1024 * 1024 {
                    return Err(DomainError::Storage);
                }
                xml.extend_from_slice(&chunk);
            }
            let page: ListPage =
                quick_xml::de::from_reader(xml.as_slice()).map_err(|_| DomainError::Storage)?;
            for object in page.contents {
                let key = percent_encoding::percent_decode_str(&object.key)
                    .decode_utf8()
                    .map_err(|_| DomainError::Storage)?;
                if matches(&key) {
                    keys.push(key.into_owned());
                }
            }
            if !page.is_truncated {
                return Ok(keys);
            }
            let next = page
                .next_continuation_token
                .filter(|s| !s.is_empty())
                .ok_or(DomainError::Storage)?;
            if token.as_ref() == Some(&next) {
                return Err(DomainError::Storage);
            }
            token = Some(next);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListPage {
    is_truncated: bool,
    next_continuation_token: Option<String>,
    #[serde(default)]
    contents: Vec<ListObject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListObject {
    key: String,
}

fn canonical_request(request: &Request) -> DomainResult<(String, String)> {
    let headers = request.headers();
    let mut names: Vec<_> = headers
        .keys()
        .filter(|name| **name != header::AUTHORIZATION)
        .collect();
    names.sort_unstable_by_key(|name| name.as_str());
    let mut canonical_headers = String::new();
    for name in &names {
        let values = headers
            .get_all(*name)
            .iter()
            .map(|value| {
                let value = value.to_str().map_err(|_| DomainError::Storage)?;
                Ok(value.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
            })
            .collect::<DomainResult<Vec<_>>>()?;
        canonical_headers.push_str(name.as_str());
        canonical_headers.push(':');
        canonical_headers.push_str(&values.join(","));
        canonical_headers.push('\n');
    }
    let signed = names
        .iter()
        .map(|name| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let digest = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .ok_or(DomainError::Storage)?;
    // Callers construct RFC 3986-encoded query pairs. Sort the encoded key/value pairs.
    let mut query: Vec<_> = request.url().query().unwrap_or("").split('&').collect();
    query.sort_unstable();
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed}\n{digest}",
        request.method(),
        request.url().path(),
        query.join("&")
    );
    Ok((canonical, signed))
}

fn sign(secret: &[u8], data: &[u8]) -> DomainResult<[u8; 32]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).map_err(|_| DomainError::Storage)?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

pub(super) fn io_error(_: reqwest::Error) -> io::Error {
    io::Error::other("S3 response stream failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aws_get_object_sigv4_vector() -> Result<(), Box<dyn std::error::Error>> {
        // AWS S3 API Reference, "Using an Authorization Header", Example: GET Object.
        // https://awsdocs.s3.amazonaws.com/S3/latest/s3-api.pdf#page=29
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("STORAGE_S3_KEY", "AKIAIOSFODNN7EXAMPLE"),
            ("STORAGE_S3_SECRET", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            ("STORAGE_S3_BUCKET", "examplebucket"),
            ("STORAGE_S3_REGION", "us-east-1"),
            ("STORAGE_S3_ENDPOINT", "https://s3.amazonaws.com"),
            ("STORAGE_S3_USE_PATH_STYLE_ENDPOINT", "false"),
        ])?;
        let s3 = S3::new(&config)?;
        let mut req = s3
            .request(Method::GET, "test.txt", None)?
            .header(header::RANGE, "bytes=0-9")
            .build()?;
        s3.authorize(&mut req, OffsetDateTime::from_unix_timestamp(1369353600)?)?;
        let (canonical, _) = canonical_request(&req)?;
        assert_eq!(
            canonical,
            format!(
                "GET\n/test.txt\n\nhost:examplebucket.s3.amazonaws.com\nrange:bytes=0-9\nx-amz-content-sha256:{EMPTY_HASH}\nx-amz-date:20130524T000000Z\n\nhost;range;x-amz-content-sha256;x-amz-date\n{EMPTY_HASH}"
            )
        );
        assert_eq!(
            req.headers()[header::AUTHORIZATION],
            concat!(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, ",
                "SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, ",
                "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            )
        );
        Ok(())
    }

    #[test]
    fn virtual_hosted_style_and_key_encoding() -> Result<(), Box<dyn std::error::Error>> {
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("STORAGE_S3_KEY", "fixture-key"),
            ("STORAGE_S3_SECRET", "fixture-signing-value"),
            ("STORAGE_S3_BUCKET", "bucket"),
            ("STORAGE_S3_REGION", "us-east-1"),
            ("STORAGE_S3_ENDPOINT", "https://objects.example.test:8443/s3"),
            ("STORAGE_S3_USE_PATH_STYLE_ENDPOINT", "false"),
        ])?;
        let s3 = S3::new(&config)?;
        let mut req = s3.request(Method::GET, "uploads/files/é +.dat", None)?.build()?;
        s3.authorize(&mut req, OffsetDateTime::now_utc())?;
        assert_eq!(
            req.url().as_str(),
            "https://bucket.objects.example.test:8443/s3/uploads/files/%C3%A9%20%2B.dat"
        );
        assert_eq!(req.headers()[header::HOST], "bucket.objects.example.test:8443");
        assert!(req.headers()[header::AUTHORIZATION].is_sensitive());
        Ok(())
    }
}
