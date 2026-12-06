use std::{io, time::Duration};

use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    Client, Method, Response, StatusCode,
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
        let host = match url.port() {
            Some(port) => format!("{}:{port}", url.host().ok_or(DomainError::Storage)?),
            None => url.host().ok_or(DomainError::Storage)?.to_string(),
        };
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let digest = digest.unwrap_or(EMPTY_HASH);
        let now = OffsetDateTime::now_utc();
        let day = format!("{:04}{:02}{:02}", now.year(), u8::from(now.month()), now.day());
        let date = format!("{day}T{:02}{:02}{:02}Z", now.hour(), now.minute(), now.second());
        let canonical = format!(
            "{method}\n{}\n\nhost:{host}\nx-amz-content-sha256:{digest}\nx-amz-date:{date}\n\n{signed_headers}\n{digest}",
            url.path()
        );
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
        Ok(self
            .client
            .request(method, url)
            .header(header::HOST, host)
            .header("x-amz-content-sha256", digest)
            .header("x-amz-date", date)
            .header(header::AUTHORIZATION, auth))
    }
}

fn sign(secret: &[u8], data: &[u8]) -> DomainResult<[u8; 32]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).map_err(|_| DomainError::Storage)?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

pub(super) async fn send(req: reqwest::RequestBuilder, expected: StatusCode) -> DomainResult<Response> {
    let response = req.send().await.map_err(|_| DomainError::Storage)?;
    match response.status() {
        actual if actual == expected => Ok(response),
        StatusCode::NOT_FOUND => Err(DomainError::NotFound),
        _ => Err(DomainError::Storage),
    }
}

pub(super) fn io_error(_: reqwest::Error) -> io::Error {
    io::Error::other("S3 response stream failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_hosted_style_and_key_encoding() -> Result<(), Box<dyn std::error::Error>> {
        let config = OxShelfConfig::from_pairs([
            ("STORAGE_S3_KEY", "fixture-key"),
            ("STORAGE_S3_SECRET", "fixture-signing-value"),
            ("STORAGE_S3_BUCKET", "bucket"),
            ("STORAGE_S3_REGION", "us-east-1"),
            ("STORAGE_S3_ENDPOINT", "https://objects.example.test:8443/s3"),
            ("STORAGE_S3_USE_PATH_STYLE_ENDPOINT", "false"),
        ])?;
        let req = S3::new(&config)?
            .request(Method::GET, "uploads/files/é +.dat", None)?
            .build()?;
        assert_eq!(
            req.url().as_str(),
            "https://bucket.objects.example.test:8443/s3/uploads/files/%C3%A9%20%2B.dat"
        );
        assert_eq!(req.headers()[header::HOST], "bucket.objects.example.test:8443");
        assert!(req.headers()[header::AUTHORIZATION].is_sensitive());
        Ok(())
    }
}
