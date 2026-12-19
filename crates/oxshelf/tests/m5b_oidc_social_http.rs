//! End-to-end HTTP integration tests for OxShelf M5b (OIDC + all 10 Socialite drivers,
//! discovery, JWKS, PKCE, nonce, conditional UserInfo, group sync, MFA handoff,
//! `OIDC_DUMP_USER_DETAILS`, avatar SSRF hardening, 5-row social linking matrix,
//! verified-only auto-confirm & `registration-restrict` guards, and UI views)
//! against live MariaDB/MySQL.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::common::{Fixture, Result, live};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, KeyInit, Mac};
use laravel_rust_google2fa_core::Google2Fa;
use laravel_rust_image::Image;
use laravel_rust_oidc_core::{
    HttpFuture as OidcHttpFuture, HttpMethod as OidcHttpMethod, HttpRequest as OidcHttpRequest,
    HttpResponse as OidcHttpResponse, HttpTransport as OidcHttpTransport, OidcError,
};
use laravel_rust_socialite_providers_core::{
    BoxFuture as SocialBoxFuture, Error as SocialiteError, HttpMethod as SocialHttpMethod,
    HttpRequest as SocialHttpRequest, HttpResponse as SocialHttpResponse,
    HttpTransport as SocialHttpTransport,
};
use oxshelf::{Services, WebApp, startup_dump_warnings, web_router};
use oxshelf_cache::FileSessions;
use oxshelf_core::{
    access::{mfa::MfaValueRepo, social::SocialAccountRepo},
    activity::ActivityType,
    config::OxShelfConfig,
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use tokio::net::TcpListener;
use tower::ServiceExt;
use url::{Url, form_urlencoded};

const GITHUB_TEST_TOKEN: &str = "gho_TESTSENTINEL_github_org_login";
const ADMIN_EMAIL: &str = "admin@example.invalid";
const ADMIN_PASS: &str = "testing-password";
const FIXTURE_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const OIDC_ISSUER: &str = "https://idp.example.test";
const OIDC_CLIENT_ID: &str = "oxshelf-client";
const OIDC_CLIENT_SECRET: &str = "s3cr3t+with/chars";

// Throwaway RSA-2048 keypair K1 (PKCS#8 DER base64 + SPKI PEM + JWK components) for tests only.
const RSA_K1_PKCS8_B64: &str = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCnYBLXqI7WaSDfuGXDGQNur88TDbmwwbbzjcdLCfviylRwCeEcGI1wS+FBiRHMpNH4T/hruRMMfjKz7BwTM13BIY3QTuHCZljEynPFLgFbbBNCgl6QsGZpX3iM+EDRt6iCnV4cAtRt/OH/JqwvGxc1cmLkaeoDx66kR5eyGuwszEURT3RPdKaGd7/LEwKt6ZK5laiCYQDJWwiRxflsO+aPxfI48Z64GJvo7NGiYpBbLkWa7MKLXHMbdAr+aTEhf49Uq2z17ojXxgqhDsTFcTFGc6IZzSI7zjYXL8N0MvlLnDAXAWfgTsmL5QlwZv16j/s2h4BlhbSP1SlP8LQvO0YbAgMBAAECggEARjVIIhtL80d86Ss90HU1GeB4Uas/uZPAbPCLaQAinxK1EZwrR7BK4BCMSAO5qih3BRxyfalQAr0LAqrnaexxhtpO1NLJ41QwJzgvEMaH/jPa7lqmVTYRd2D7PdLCydWqw0NEnyZWul5J5E/yCP5poVs+fUaqSXSg3rtDOAwQBofpRfntB5B9yIsKDjhrFdCoi8sd18cAMSCBF4XTxCHGABWKnMspK+frvkhyu2fiAnTow7DyGYLK3Qslfqkl/MJc6EH8Gt1DsV139cVelMjaqsbmSpGjk3zwe2jWOHPW0P49gzKG47POhv+YyCoVSSB5jIDKprQrar07wd/0b1G3OQKBgQDPdYaoe6HcBhxEqFR7eJlQyS7PXGeLP9jxBOzX+094ST50gE2u+0/DoGMM0Lb3CBOhGkQfhLcrd7/1N4hqv0o3wOMzfh+82jkZdbBPDTEPtsY/w4jKxirBrNxfyLrJL/j2MiVrzS/waRO4o/zQ+EEqWCuV+sff43C1w4l03vM6GQKBgQDOiZdF9o2vkLKLpg/fe2tAJsxPKNgWuQIoT+UsZIwQ1k5mcSgUFS94QfF5psR2rM4+CwAb+YCXLDn48D3xdWSjRD8obFh2/bsLVbMdYIipE88addFVUjgPkuHtTZKrbFBy8Rc1y345Az9tKB1CYuZSIzmcxC24vyQthzgSrCjwUwKBgGxukxlQtULY9sFz8eQvHoM5A/xh4cTIdE1VM62XruvB7KDbxr6koAYxuFOka10mnYvgvKZ0qYBQsMYsZmLU5KfLa3UogNImhR2ng6Vt0azS7T+6pa7GcOaVwQFXWzl4l3mmsCRuNJZFdYdWPvfCKd1GBFH5p6p/qBN4xkmNljdRAoGBALnVFNYvc+ZuxCdggFGtg5+SCSyEbIFtb2KEGIir41bW7G3CDLSdJzwF4VZ61bSN4Xfzf+KryKa8dWDmEGXsIWPBaS5e5e4SeDRHpMSe8fdnSmXdcj9ZnfVtTHiu3nP9Hhl9kUumz+hOYsg9Wq47vE5VQWYrIZRj7xJD4xDx9FffAoGAcLxT8fDJ+TDS8M8uNjbOcAPx2gXmURrWMsumNhtAsFxdDCZVJ3GokjHvsddmMTErXh6i5V2/gtpUwej9TlPcW+ElKc9hyjONwjFOD5vOY8oCKdyYmJjd2c3/kDmBLh/L1NnzeaE6HPjnM3FnsAB7T9Joy/+uGW+8eZ1ZYyHwdto=";
const RSA_K1_PUB_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAp2AS16iO1mkg37hlwxkD\nbq/PEw25sMG2843HSwn74spUcAnhHBiNcEvhQYkRzKTR+E/4a7kTDH4ys+wcEzNd\nwSGN0E7hwmZYxMpzxS4BW2wTQoJekLBmaV94jPhA0beogp1eHALUbfzh/yasLxsX\nNXJi5GnqA8eupEeXshrsLMxFEU90T3Smhne/yxMCremSuZWogmEAyVsIkcX5bDvm\nj8XyOPGeuBib6OzRomKQWy5FmuzCi1xzG3QK/mkxIX+PVKts9e6I18YKoQ7ExXEx\nRnOiGc0iO842Fy/DdDL5S5wwFwFn4E7Ji+UJcGb9eo/7NoeAZYW0j9UpT/C0LztG\nGwIDAQAB\n-----END PUBLIC KEY-----\n";
const RSA_K1_N: &str = "p2AS16iO1mkg37hlwxkDbq_PEw25sMG2843HSwn74spUcAnhHBiNcEvhQYkRzKTR-E_4a7kTDH4ys-wcEzNdwSGN0E7hwmZYxMpzxS4BW2wTQoJekLBmaV94jPhA0beogp1eHALUbfzh_yasLxsXNXJi5GnqA8eupEeXshrsLMxFEU90T3Smhne_yxMCremSuZWogmEAyVsIkcX5bDvmj8XyOPGeuBib6OzRomKQWy5FmuzCi1xzG3QK_mkxIX-PVKts9e6I18YKoQ7ExXExRnOiGc0iO842Fy_DdDL5S5wwFwFn4E7Ji-UJcGb9eo_7NoeAZYW0j9UpT_C0LztGGw";
const RSA_K1_E: &str = "AQAB";

// Second RSA-2048 keypair K2 used for `use: "enc"` / `alg: "RS512"` negative JWK tests.
const RSA_K2_N: &str = "x-EFbBrVCho8d-7spI656_VbDgA92gaMmHRfZUrRNnroY0bCp6ZIX5AL7HoFmeARfj4K9LKA_gl6KcpkipFvEY80M209mItim4soWSTtXMXCFHGAedVTqMZ4vW5mP5BQ2VVUbcJFbaCKMKwipK1rqMnwTrcpkfTYA9dAMiMXyjz05QfMxg-aAKbnAZ6crC3FJmh-nRM1oB1vwv4ESNNNaZts9PHiFJE99XxqV-yvGWfspN4uoqRmlnHf-lPIM857ozQavHDsZP69Pb0NTtjodid0jooGESsHfQG8Im7-4LPuWxb6Fw_iAogv9KuXjRnUxPeiQBVwpvcrl2nu1vv7iw";
const RSA_K2_E: &str = "AQAB";

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn sign_rs256_jwt(header: &Value, payload: &Value) -> Result<String> {
    let der = STANDARD.decode(RSA_K1_PKCS8_B64)?;
    let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| "invalid test RSA PKCS#8")?;
    let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header)?);
    let p_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload)?);
    let input = format!("{h_b64}.{p_b64}");
    let mut sig = vec![0u8; key.public().modulus_len()];
    let rng = SystemRandom::new();
    key.sign(&RSA_PKCS1_SHA256, &rng, input.as_bytes(), &mut sig)
        .map_err(|_| "RSA signing failed")?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(&sig)))
}

fn sign_hs256_jwt(header: &Value, payload: &Value, secret: &[u8]) -> Result<String> {
    let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header)?);
    let p_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload)?);
    let input = format!("{h_b64}.{p_b64}");
    let mut mac = <Hmac<Sha256>>::new_from_slice(secret).map_err(|_| "invalid HMAC key")?;
    mac.update(input.as_bytes());
    let sig = mac.finalize().into_bytes();
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

fn sign_none_jwt(header: &Value, payload: &Value) -> Result<String> {
    let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header)?);
    let p_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload)?);
    Ok(format!("{h_b64}.{p_b64}.sig"))
}

struct Es256TestKey {
    key_pair: EcdsaKeyPair,
    x_b64: String,
    y_b64: String,
}

impl Es256TestKey {
    fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| "ES256 keygen failed")?;
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .map_err(|_| "ES256 parse failed")?;
        let pub_bytes = key_pair.public_key().as_ref();
        if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
            return Err("unexpected P-256 public key layout".into());
        }
        let x_b64 = URL_SAFE_NO_PAD.encode(&pub_bytes[1..33]);
        let y_b64 = URL_SAFE_NO_PAD.encode(&pub_bytes[33..65]);
        Ok(Self {
            key_pair,
            x_b64,
            y_b64,
        })
    }

    fn sign(&self, header: &Value, payload: &Value) -> Result<String> {
        let rng = SystemRandom::new();
        let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header)?);
        let p_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload)?);
        let input = format!("{h_b64}.{p_b64}");
        let sig = self
            .key_pair
            .sign(&rng, input.as_bytes())
            .map_err(|_| "ES256 sign failed")?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref())))
    }
}

fn s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

// ---------------------------------------------------------------------------
// In-process mock OIDC IdP (`axum::Router` bridged through `OidcHttpTransport`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum DiscoveryBehavior {
    Normal {
        issuer: String,
        jwks_uri: String,
        userinfo_endpoint: Option<String>,
        end_session_endpoint: Option<String>,
    },
    Redirect,
    Oversized,
    HtmlContentType,
}

#[derive(Clone)]
enum JwksBehavior {
    Normal,
    Oversized,
    Redirect,
    OnlyEncKey,
    Rs512MismatchKey,
}

#[derive(Clone)]
enum UserInfoBehavior {
    Json(Map<String, Value>),
    SignedJwt(Map<String, Value>),
}

struct MockIdpState {
    discovery: Mutex<DiscoveryBehavior>,
    jwks: Mutex<JwksBehavior>,
    next_id_token: Mutex<Option<String>>,
    next_claims: Mutex<Map<String, Value>>,
    next_id_token_header: Mutex<Value>,
    use_es256: Mutex<bool>,
    expected_pkce_challenge: Mutex<Option<String>>,
    expected_redirect_uri: Mutex<String>,
    userinfo: Mutex<UserInfoBehavior>,
    discovery_hits: AtomicUsize,
    jwks_hits: AtomicUsize,
    token_hits: AtomicUsize,
    userinfo_hits: AtomicUsize,
    last_token_basic_ok: Mutex<bool>,
    last_token_pkce_ok: Mutex<bool>,
    es256: Es256TestKey,
}

impl MockIdpState {
    fn new() -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            discovery: Mutex::new(DiscoveryBehavior::Normal {
                issuer: OIDC_ISSUER.to_owned(),
                jwks_uri: format!("{OIDC_ISSUER}/jwks"),
                userinfo_endpoint: Some(format!("{OIDC_ISSUER}/userinfo")),
                end_session_endpoint: Some(format!("{OIDC_ISSUER}/logout")),
            }),
            jwks: Mutex::new(JwksBehavior::Normal),
            next_id_token: Mutex::new(None),
            next_claims: Mutex::new(Map::new()),
            next_id_token_header: Mutex::new(json!({"alg": "RS256", "kid": "k1", "typ": "JWT"})),
            use_es256: Mutex::new(false),
            expected_pkce_challenge: Mutex::new(None),
            expected_redirect_uri: Mutex::new("https://wiki.example.test/oidc/callback".to_owned()),
            userinfo: Mutex::new(UserInfoBehavior::Json(Map::new())),
            discovery_hits: AtomicUsize::new(0),
            jwks_hits: AtomicUsize::new(0),
            token_hits: AtomicUsize::new(0),
            userinfo_hits: AtomicUsize::new(0),
            last_token_basic_ok: Mutex::new(false),
            last_token_pkce_ok: Mutex::new(false),
            es256: Es256TestKey::generate()?,
        }))
    }

    fn set_claims(&self, claims: Value) {
        if let Value::Object(map) = claims
            && let Ok(mut guard) = self.next_claims.lock()
        {
            *guard = map;
        }
        if let Ok(mut guard) = self.next_id_token.lock() {
            *guard = None;
        }
    }

    fn set_raw_id_token(&self, token: String) {
        if let Ok(mut guard) = self.next_id_token.lock() {
            *guard = Some(token);
        }
    }

    fn set_pkce_challenge(&self, challenge: Option<String>) {
        if let Ok(mut guard) = self.expected_pkce_challenge.lock() {
            *guard = challenge;
        }
    }

    fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/.well-known/openid-configuration", get(idp_discovery))
            .route("/jwks", get(idp_jwks))
            .route("/token", post(idp_token))
            .route("/userinfo", get(idp_userinfo))
            .with_state(self.clone())
    }
}

async fn idp_discovery(State(state): State<Arc<MockIdpState>>) -> Response {
    state.discovery_hits.fetch_add(1, Ordering::SeqCst);
    let behavior = state
        .discovery
        .lock()
        .map(|g| g.clone())
        .unwrap_or(DiscoveryBehavior::Redirect);
    match behavior {
        DiscoveryBehavior::Normal {
            issuer,
            jwks_uri,
            userinfo_endpoint,
            end_session_endpoint,
        } => {
            let mut body = json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{OIDC_ISSUER}/authorize"),
                "token_endpoint": format!("{OIDC_ISSUER}/token"),
                "jwks_uri": jwks_uri,
            });
            if let Some(ui) = userinfo_endpoint {
                body["userinfo_endpoint"] = json!(ui);
            }
            if let Some(end) = end_session_endpoint {
                body["end_session_endpoint"] = json!(end);
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        DiscoveryBehavior::Redirect => (
            StatusCode::FOUND,
            [(header::LOCATION, "https://evil.example.test/discovery")],
        )
            .into_response(),
        DiscoveryBehavior::Oversized => {
            let padding = "x".repeat(70 * 1024);
            (
                StatusCode::OK,
                Json(json!({
                    "issuer": OIDC_ISSUER,
                    "authorization_endpoint": format!("{OIDC_ISSUER}/authorize"),
                    "token_endpoint": format!("{OIDC_ISSUER}/token"),
                    "jwks_uri": format!("{OIDC_ISSUER}/jwks"),
                    "padding": padding,
                })),
            )
                .into_response()
        }
        DiscoveryBehavior::HtmlContentType => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<html>not json</html>",
        )
            .into_response(),
    }
}

async fn idp_jwks(State(state): State<Arc<MockIdpState>>) -> Response {
    state.jwks_hits.fetch_add(1, Ordering::SeqCst);
    let behavior = state
        .jwks
        .lock()
        .map(|g| g.clone())
        .unwrap_or(JwksBehavior::Normal);
    match behavior {
        JwksBehavior::Normal => Json(json!({
            "keys": [
                {
                    "kty": "RSA",
                    "use": "sig",
                    "alg": "RS256",
                    "kid": "k1",
                    "n": RSA_K1_N,
                    "e": RSA_K1_E
                },
                {
                    "kty": "RSA",
                    "use": "enc",
                    "alg": "RSA-OAEP",
                    "kid": "enc-only",
                    "n": RSA_K2_N,
                    "e": RSA_K2_E
                },
                {
                    "kty": "EC",
                    "crv": "P-256",
                    "use": "sig",
                    "alg": "ES256",
                    "kid": "ec1",
                    "x": state.es256.x_b64,
                    "y": state.es256.y_b64
                }
            ]
        }))
        .into_response(),
        JwksBehavior::Oversized => {
            let pad = "a".repeat(270 * 1024);
            Json(json!({
                "keys": [{
                    "kty": "RSA",
                    "use": "sig",
                    "alg": "RS256",
                    "kid": "k1",
                    "n": RSA_K1_N,
                    "e": RSA_K1_E,
                    "padding": pad
                }]
            }))
            .into_response()
        }
        JwksBehavior::Redirect => (
            StatusCode::FOUND,
            [(header::LOCATION, "https://evil.example.test/jwks")],
        )
            .into_response(),
        JwksBehavior::OnlyEncKey => Json(json!({
            "keys": [{
                "kty": "RSA",
                "use": "enc",
                "kid": "k1",
                "n": RSA_K1_N,
                "e": RSA_K1_E
            }]
        }))
        .into_response(),
        JwksBehavior::Rs512MismatchKey => Json(json!({
            "keys": [{
                "kty": "RSA",
                "use": "sig",
                "alg": "RS512",
                "kid": "k1",
                "n": RSA_K1_N,
                "e": RSA_K1_E
            }]
        }))
        .into_response(),
    }
}

async fn idp_token(State(state): State<Arc<MockIdpState>>, headers: HeaderMap, body: String) -> Response {
    state.token_hits.fetch_add(1, Ordering::SeqCst);

    let enc_id: String = form_urlencoded::byte_serialize(OIDC_CLIENT_ID.as_bytes()).collect();
    let enc_secret: String = form_urlencoded::byte_serialize(OIDC_CLIENT_SECRET.as_bytes()).collect();
    let expected_basic = format!("Basic {}", STANDARD.encode(format!("{enc_id}:{enc_secret}")));
    let actual_basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let basic_ok = actual_basic == expected_basic;
    if let Ok(mut guard) = state.last_token_basic_ok.lock() {
        *guard = basic_ok;
    }
    if !basic_ok {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_client"}))).into_response();
    }

    let form: HashMap<String, String> = form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let expected_redirect = state
        .expected_redirect_uri
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if form.get("grant_type").map(String::as_str) != Some("authorization_code")
        || form.get("redirect_uri").map(String::as_str) != Some(expected_redirect.as_str())
    {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_request"}))).into_response();
    }

    let expected_challenge = state.expected_pkce_challenge.lock().ok().and_then(|g| g.clone());
    let pkce_ok = match (expected_challenge.as_deref(), form.get("code_verifier")) {
        (Some(expected), Some(verifier)) => s256_challenge(verifier) == expected,
        (None, Some(verifier)) => !verifier.is_empty(),
        _ => false,
    };
    if let Ok(mut guard) = state.last_token_pkce_ok.lock() {
        *guard = pkce_ok;
    }
    if !pkce_ok {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant", "error_description": "PKCE mismatch"})),
        )
            .into_response();
    }

    let raw_override = state.next_id_token.lock().ok().and_then(|g| g.clone());
    let id_token = match raw_override {
        Some(raw) => raw,
        None => {
            let claims = state
                .next_claims
                .lock()
                .map(|g| Value::Object(g.clone()))
                .unwrap_or_else(|_| json!({}));
            let header = state
                .next_id_token_header
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}));
            let use_es256 = state.use_es256.lock().map(|g| *g).unwrap_or(false);
            let signed = if use_es256 {
                state.es256.sign(&header, &claims)
            } else {
                sign_rs256_jwt(&header, &claims)
            };
            match signed {
                Ok(tok) => tok,
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
    };

    Json(json!({
        "access_token": "oidc-access-token-secret-value",
        "refresh_token": "oidc-refresh-token-secret-value",
        "token_type": "Bearer",
        "expires_in": 3600,
        "id_token": id_token,
    }))
    .into_response()
}

async fn idp_userinfo(State(state): State<Arc<MockIdpState>>, headers: HeaderMap) -> Response {
    state.userinfo_hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if auth != "Bearer oidc-access-token-secret-value" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let behavior = state
        .userinfo
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| UserInfoBehavior::Json(Map::new()));
    match behavior {
        UserInfoBehavior::Json(map) => Json(Value::Object(map)).into_response(),
        UserInfoBehavior::SignedJwt(map) => {
            let header = json!({"alg": "RS256", "kid": "k1", "typ": "JWT"});
            match sign_rs256_jwt(&header, &Value::Object(map)) {
                Ok(jwt) => (StatusCode::OK, [(header::CONTENT_TYPE, "application/jwt")], jwt).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
    }
}

struct AxumOidcTransport {
    router: Router,
}

impl OidcHttpTransport for AxumOidcTransport {
    fn send<'a>(&'a self, request: OidcHttpRequest) -> OidcHttpFuture<'a> {
        let router = self.router.clone();
        Box::pin(async move {
            let method = match request.method {
                OidcHttpMethod::Get => Method::GET,
                OidcHttpMethod::Post => Method::POST,
            };
            let path_and_query = match request.url.query() {
                Some(q) => format!("{}?{q}", request.url.path()),
                None => request.url.path().to_owned(),
            };
            let mut builder = Request::builder().method(method).uri(path_and_query);
            if let Some(host) = request.url.host_str() {
                builder = builder.header(header::HOST, host);
            }
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let body = Body::from(request.body.clone().unwrap_or_default());
            let http_req = builder
                .body(body)
                .map_err(|err| OidcError::Http(err.to_string()))?;
            let Ok(resp) = router.oneshot(http_req).await;
            let status = resp.status().as_u16();
            let headers = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .map_err(|err| OidcError::Http(err.to_string()))?;
            Ok(OidcHttpResponse {
                status,
                headers,
                body: bytes.to_vec(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// In-process mock Socialite transport covering all 10 BookStack drivers
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockSocialProfile {
    id: String,
    name: Option<String>,
    email: Option<String>,
    email_verified: Option<bool>,
}

struct MockSocialState {
    profiles: Mutex<HashMap<String, MockSocialProfile>>,
    observed: Mutex<Vec<String>>,
    twitter_request_tokens: Mutex<HashMap<String, String>>,
    github_gate: Mutex<HashMap<String, (StatusCode, String, Duration)>>,
    twitter_token_seq: AtomicUsize,
}

impl MockSocialState {
    fn new() -> Arc<Self> {
        let mut profiles = HashMap::new();
        for driver in [
            "google", "github", "slack", "facebook", "azure", "okta", "gitlab", "twitch", "discord",
            "twitter",
        ] {
            profiles.insert(
                driver.to_owned(),
                MockSocialProfile {
                    id: format!("{driver}-uid-1"),
                    name: Some(format!("{driver} User")),
                    email: Some(format!("{driver}@social.example.test")),
                    email_verified: Some(true),
                },
            );
        }
        Arc::new(Self {
            profiles: Mutex::new(profiles),
            observed: Mutex::new(Vec::new()),
            twitter_request_tokens: Mutex::new(HashMap::new()),
            github_gate: Mutex::new(HashMap::new()),
            twitter_token_seq: AtomicUsize::new(1),
        })
    }

    fn set_profile(&self, driver: &str, profile: MockSocialProfile) {
        if let Ok(mut guard) = self.profiles.lock() {
            guard.insert(driver.to_owned(), profile);
        }
    }

    fn profile(&self, driver: &str) -> MockSocialProfile {
        self.profiles
            .lock()
            .ok()
            .and_then(|g| g.get(driver).cloned())
            .unwrap_or_else(|| MockSocialProfile {
                id: format!("{driver}-uid-default"),
                name: Some(format!("{driver} Default")),
                email: Some(format!("{driver}@social.example.test")),
                email_verified: None,
            })
    }

    fn record(&self, event: impl Into<String>) {
        if let Ok(mut guard) = self.observed.lock() {
            guard.push(event.into());
        }
    }

    fn saw(&self, needle: &str) -> bool {
        self.observed
            .lock()
            .map(|g| g.iter().any(|item| item == needle))
            .unwrap_or(false)
    }

    fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .fallback(social_mock_handler)
            .with_state(self.clone())
    }
}

async fn social_mock_handler(State(state): State<Arc<MockSocialState>>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let host = parts
        .headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let path = parts.uri.path().to_owned();
    let query: HashMap<String, String> = parts
        .uri
        .query()
        .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let body_bytes = to_bytes(body, 256 * 1024).await.unwrap_or_default();
    let form: HashMap<String, String> = form_urlencoded::parse(&body_bytes).into_owned().collect();

    match (host.as_str(), path.as_str()) {
        // 1. Google
        ("www.googleapis.com", "/oauth2/v4/token") => {
            if form.get("code_verifier").is_some_and(|v| !v.is_empty()) {
                state.record("google:pkce");
            }
            Json(json!({"access_token": "tok-google", "token_type": "Bearer"})).into_response()
        }
        ("www.googleapis.com", "/oauth2/v3/userinfo") => {
            let p = state.profile("google");
            let mut obj = json!({"sub": p.id});
            if let Some(n) = p.name {
                obj["name"] = json!(n);
            }
            if let Some(e) = p.email {
                obj["email"] = json!(e);
            }
            if let Some(v) = p.email_verified {
                obj["email_verified"] = json!(v);
            }
            Json(obj).into_response()
        }
        // 2. GitHub
        ("github.com", "/login/oauth/access_token") => {
            if form.get("code_verifier").is_some_and(|v| !v.is_empty()) {
                state.record("github:pkce");
            }
            Json(json!({"access_token": GITHUB_TEST_TOKEN, "token_type": "bearer"})).into_response()
        }
        ("api.github.com", "/user") => {
            let p = state.profile("github");
            let mut obj = json!({"id": p.id, "login": "gh-login"});
            if let Ok(id) = p.id.parse::<u64>() {
                obj["id"] = json!(id);
            }
            if let Some(n) = p.name {
                obj["name"] = json!(n);
            }
            Json(obj).into_response()
        }
        ("api.github.com", path)
            if path.starts_with("/user/memberships/orgs/")
                || (path == "/user/emails" && parts.uri.query() == Some("per_page=100")) =>
        {
            assert_eq!(parts.method, Method::GET);
            assert_eq!(
                parts.headers[header::AUTHORIZATION],
                format!("Bearer {GITHUB_TEST_TOKEN}")
            );
            assert_eq!(parts.headers[header::ACCEPT], "application/vnd.github+json");
            assert_eq!(parts.headers["x-github-api-version"], "2022-11-28");
            assert_eq!(
                parts.headers[header::USER_AGENT],
                concat!("oxshelf/", env!("CARGO_PKG_VERSION"))
            );
            let key = parts.uri.path_and_query().map_or(path, |value| value.as_str());
            state.record(key);
            let answer = state
                .github_gate
                .lock()
                .ok()
                .and_then(|answers| answers.get(key).cloned());
            if let Some((status, body, delay)) = answer {
                tokio::time::sleep(delay).await;
                (status, body).into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        ("api.github.com", "/user/emails") => {
            state.record("github:emails");
            let p = state.profile("github");
            let list = match p.email {
                Some(email) => json!([
                    {"email": "secondary@example.test", "primary": false, "verified": true},
                    {"email": email, "primary": true, "verified": true}
                ]),
                None => json!([]),
            };
            Json(list).into_response()
        }
        // 3. Slack
        ("slack.com", "/api/oauth.v2.access") => {
            state.record("slack:v2-token");
            Json(json!({
                "ok": true,
                "authed_user": {
                    "id": "U-SLACK",
                    "access_token": "xoxp-slack-token",
                    "token_type": "user"
                }
            }))
            .into_response()
        }
        ("slack.com", "/api/users.identity") => {
            let p = state.profile("slack");
            Json(json!({
                "ok": true,
                "user": {
                    "id": p.id,
                    "name": p.name,
                    "email": p.email,
                }
            }))
            .into_response()
        }
        // 4. Facebook
        ("graph.facebook.com", p) if p.ends_with("/oauth/access_token") => {
            Json(json!({"access_token": "tok-facebook", "token_type": "bearer"})).into_response()
        }
        ("graph.facebook.com", p) if p.ends_with("/me") => {
            if query.get("appsecret_proof").is_some_and(|v| v.len() == 64) {
                state.record("facebook:appsecret_proof");
            }
            let prof = state.profile("facebook");
            Json(json!({
                "id": prof.id,
                "name": prof.name,
                "email": prof.email,
            }))
            .into_response()
        }
        // 5. Azure
        ("login.microsoftonline.com", "/contoso-tenant/oauth2/v2.0/token") => {
            state.record("azure:tenant");
            if form.get("code_verifier").is_some_and(|v| !v.is_empty()) {
                state.record("azure:pkce");
            }
            Json(json!({"access_token": "tok-azure", "token_type": "Bearer"})).into_response()
        }
        ("graph.microsoft.com", "/v1.0/me") => {
            let p = state.profile("azure");
            Json(json!({
                "id": p.id,
                "displayName": p.name,
                "userPrincipalName": p.email,
            }))
            .into_response()
        }
        // 6. Okta
        ("okta.example.test", "/oauth2/v1/token") => {
            state.record("okta:base_url");
            if form.get("code_verifier").is_some_and(|v| !v.is_empty()) {
                state.record("okta:pkce");
            }
            Json(json!({"access_token": "tok-okta", "token_type": "Bearer"})).into_response()
        }
        ("okta.example.test", "/oauth2/v1/userinfo") => {
            let p = state.profile("okta");
            let mut obj = json!({"sub": p.id, "name": p.name, "email": p.email});
            if let Some(v) = p.email_verified {
                obj["email_verified"] = json!(v);
            }
            Json(obj).into_response()
        }
        // 7. GitLab
        ("git.example.test", "/oauth/token") => {
            state.record("gitlab:base_uri");
            if form.get("code_verifier").is_some_and(|v| !v.is_empty()) {
                state.record("gitlab:pkce");
            }
            Json(json!({"access_token": "tok-gitlab", "token_type": "Bearer"})).into_response()
        }
        ("git.example.test", "/api/v4/user") => {
            let p = state.profile("gitlab");
            Json(json!({
                "id": p.id,
                "username": "gl-user",
                "name": p.name,
                "email": p.email,
            }))
            .into_response()
        }
        // 8. Twitch
        ("id.twitch.tv", "/oauth2/token") => {
            Json(json!({"access_token": "tok-twitch", "token_type": "bearer"})).into_response()
        }
        ("api.twitch.tv", "/helix/users") => {
            if parts.headers.get("client-id").and_then(|v| v.to_str().ok()) == Some("twitch-id") {
                state.record("twitch:client-id");
            }
            let p = state.profile("twitch");
            Json(json!({
                "data": [{
                    "id": p.id,
                    "display_name": p.name,
                    "email": p.email,
                }]
            }))
            .into_response()
        }
        // 9. Discord
        ("discord.com", "/api/oauth2/token") => {
            if form.get("code_verifier").is_some_and(|v| !v.is_empty()) {
                state.record("discord:pkce");
            }
            Json(json!({"access_token": "tok-discord", "token_type": "Bearer"})).into_response()
        }
        ("discord.com", "/api/users/@me") => {
            let p = state.profile("discord");
            let mut obj = json!({
                "id": p.id,
                "username": p.name.clone().unwrap_or_else(|| "discord-user".to_owned()),
                "global_name": p.name,
                "email": p.email,
            });
            if let Some(v) = p.email_verified {
                obj["verified"] = json!(v);
            }
            Json(obj).into_response()
        }
        // 10. Twitter (OAuth 1.0a)
        ("api.twitter.com", "/oauth/request_token") => {
            let auth = parts
                .headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if auth.starts_with("OAuth ") && auth.contains("HMAC-SHA1") {
                state.record("twitter:oauth1-request-token");
            }
            let seq = state.twitter_token_seq.fetch_add(1, Ordering::SeqCst);
            let tok = format!("tw-req-tok-{seq}");
            let sec = format!("tw-req-sec-{seq}");
            if let Ok(mut guard) = state.twitter_request_tokens.lock() {
                guard.insert(tok.clone(), sec.clone());
            }
            let resp_body =
                format!("oauth_token={tok}&oauth_token_secret={sec}&oauth_callback_confirmed=true");
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/x-www-form-urlencoded")],
                resp_body,
            )
                .into_response()
        }
        ("api.twitter.com", "/oauth/access_token") => {
            let auth = parts
                .headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if auth.contains("oauth_verifier=") {
                state.record("twitter:oauth1-access-token");
            }
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/x-www-form-urlencoded")],
                "oauth_token=tw-acc-tok&oauth_token_secret=tw-acc-sec&user_id=9001&screen_name=twuser",
            )
                .into_response()
        }
        ("api.twitter.com", "/1.1/account/verify_credentials.json") => {
            state.record("twitter:verify-credentials");
            let p = state.profile("twitter");
            Json(json!({
                "id_str": p.id,
                "screen_name": "twuser",
                "name": p.name,
                "email": p.email,
            }))
            .into_response()
        }
        _ => (
            StatusCode::NOT_FOUND,
            format!("unhandled mock social endpoint {host}{path}"),
        )
            .into_response(),
    }
}

struct AxumSocialTransport {
    router: Router,
}

impl SocialHttpTransport for AxumSocialTransport {
    fn send<'a>(
        &'a self,
        request: SocialHttpRequest,
    ) -> SocialBoxFuture<'a, std::result::Result<SocialHttpResponse, SocialiteError>> {
        let router = self.router.clone();
        Box::pin(async move {
            let parsed =
                Url::parse(&request.url).map_err(|err| SocialiteError::Transport(err.to_string()))?;
            let method = match request.method {
                SocialHttpMethod::Get => Method::GET,
                SocialHttpMethod::Post => Method::POST,
            };
            let path_and_query = match parsed.query() {
                Some(q) => format!("{}?{q}", parsed.path()),
                None => parsed.path().to_owned(),
            };
            let mut builder = Request::builder().method(method).uri(path_and_query);
            if let Some(host) = parsed.host_str() {
                builder = builder.header(header::HOST, host);
            }
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let body = if let Some(pairs) = request.form_body.as_deref() {
                let encoded = {
                    let mut serializer = form_urlencoded::Serializer::new(String::new());
                    for (k, v) in pairs {
                        serializer.append_pair(k, v);
                    }
                    serializer.finish()
                };
                Body::from(encoded)
            } else {
                Body::empty()
            };
            let http_req = builder
                .body(body)
                .map_err(|err| SocialiteError::Transport(err.to_string()))?;
            let Ok(resp) = router.oneshot(http_req).await;
            let status = resp.status().as_u16();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .map_err(|err| SocialiteError::Transport(err.to_string()))?;
            Ok(SocialHttpResponse {
                status,
                body: bytes.to_vec(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Local TCP mock avatar server for real DNS-pinned SsrUrlValidator tests
// ---------------------------------------------------------------------------

async fn spawn_avatar_server() -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let png = Arc::new(Image::create(48, 48)?.to_png()?.into_bytes());
    let app = Router::new()
        .route(
            "/avatar.png",
            get({
                let png = png.clone();
                move || {
                    let png = png.clone();
                    async move {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "image/png")],
                            (*png).clone(),
                        )
                    }
                }
            }),
        )
        .route(
            "/disguised-svg.png",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/png")],
                    "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>",
                )
            }),
        )
        .route(
            "/redirect-internal",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "http://169.254.169.254/latest/meta-data/")],
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

// ---------------------------------------------------------------------------
// Shared HTTP test server and cookie-preserving client harness
// ---------------------------------------------------------------------------

struct CapturedMail(Arc<oxshelf_mail::ArrayTransport>);

impl oxshelf_mail::MailTransport for CapturedMail {
    fn send(&self, message: oxshelf_mail::EmailMessage) -> oxshelf_mail::SendFuture<'_> {
        self.0.send(message)
    }
}

struct Server {
    mail: Arc<oxshelf_mail::ArrayTransport>,
    router: Router,
    sessions_dir: tempfile::TempDir,
    _media_dir: tempfile::TempDir,
}

impl Server {
    async fn start(
        fixture: &Fixture,
        extra_env: Vec<(&str, String)>,
        oidc_idp: Option<Arc<MockIdpState>>,
        social_mock: Option<Arc<MockSocialState>>,
    ) -> Result<Self> {
        Self::start_with(fixture, extra_env, oidc_idp, social_mock, |app| app).await
    }

    async fn start_with(
        fixture: &Fixture,
        extra_env: Vec<(&str, String)>,
        oidc_idp: Option<Arc<MockIdpState>>,
        social_mock: Option<Arc<MockSocialState>>,
        setup: impl FnOnce(WebApp) -> WebApp,
    ) -> Result<Self> {
        let media_dir = tempfile::tempdir()?;
        let mut pairs = vec![
            ("APP_URL", "https://wiki.example.test".to_owned()),
            ("MAIL_DRIVER", "array".to_owned()),
            ("CACHE_DRIVER", "array".to_owned()),
            ("BCRYPT_ROUNDS", "4".to_owned()),
            ("STORAGE_TYPE", "local_secure".to_owned()),
            (
                "OXSHELF_STORAGE_PATH",
                media_dir.path().to_string_lossy().into_owned(),
            ),
        ];
        pairs.extend(extra_env);
        let config = OxShelfConfig::from_pairs(pairs)?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let mail = Arc::new(oxshelf_mail::ArrayTransport::default());
        services.mail = Box::new(CapturedMail(mail.clone()));
        let sessions_dir = tempfile::tempdir()?;
        services.sessions = Box::new(FileSessions::new(sessions_dir.path(), Duration::from_secs(3600)));

        let users = fixture.table("users");
        static ADMIN_HASH: std::sync::LazyLock<bcrypt::BcryptResult<String>> =
            std::sync::LazyLock::new(|| bcrypt::hash(ADMIN_PASS, 4));
        let hash = ADMIN_HASH.as_ref().map_err(ToString::to_string)?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email=?,password=?,email_confirmed=1 WHERE id=1"
        )))
        .bind(ADMIN_EMAIL)
        .bind(hash)
        .execute(&fixture.pool)
        .await?;

        fixture.install_oxshelf().await?;
        let theme_root = if config.get("APP_THEME") == Some("github-session-probe") {
            let views = media_dir.path().join("themes/github-session-probe/help");
            std::fs::create_dir_all(&views)?;
            std::fs::write(
                views.join("licenses.blade.html"),
                "{{ if current_user(context('user')).is_guest { 'metadata guest' } else { 'metadata member' } }}",
            )?;
            media_dir.path()
        } else {
            root
        };
        let mut app = WebApp::new(config, fixture.repo.clone(), services, theme_root)?;
        if let Some(idp) = oidc_idp {
            app = app.with_oidc_transport(Arc::new(AxumOidcTransport { router: idp.router() }));
        }
        if let Some(social) = social_mock {
            app = app.with_social_transport(Arc::new(AxumSocialTransport {
                router: social.router(),
            }));
        }

        Ok(Self {
            router: web_router(setup(app)),
            sessions_dir,
            mail,
            _media_dir: media_dir,
        })
    }

    fn client(&self) -> Client<'_> {
        Client {
            server: self,
            cookie: None,
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)), 41000),
        }
    }
}

struct Client<'a> {
    server: &'a Server,
    cookie: Option<String>,
    peer: SocketAddr,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

impl Reply {
    fn status(&self, expected: u16) {
        assert_eq!(
            self.status.as_u16(),
            expected,
            "unexpected status {}; location={:?}; body snippet: {}",
            self.status,
            self.headers.get(header::LOCATION),
            self.text.chars().take(600).collect::<String>()
        );
    }

    fn location(&self) -> Result<&str> {
        Ok(self
            .headers
            .get(header::LOCATION)
            .ok_or("missing Location header")?
            .to_str()?)
    }

    fn token(&self) -> Result<&str> {
        let token = crate::inertia_test::extract_csrf(&self.text).ok_or("missing CSRF token in HTML")?;
        assert_eq!(token.len(), 40);
        Ok(token)
    }
}

impl Client<'_> {
    fn session_id(&self) -> Result<&str> {
        self.cookie
            .as_deref()
            .and_then(|cookie| cookie.split_once('='))
            .map(|(_, id)| id)
            .ok_or("no session cookie".into())
    }

    async fn request(
        &mut self,
        method: Method,
        path: &str,
        body: Option<(&str, String)>,
        csrf_header: Option<&str>,
    ) -> Result<Reply> {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(cookie) = &self.cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = csrf_header {
            builder = builder.header("x-csrf-token", csrf);
        }
        let body = if let Some((content_type, data)) = body {
            builder = builder.header(header::CONTENT_TYPE, content_type);
            Body::from(data)
        } else {
            Body::empty()
        };
        let mut req = builder.body(body)?;
        req.extensions_mut().insert(ConnectInfo(self.peer));
        let resp = self.server.router.clone().oneshot(req).await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        if let Some(set_cookie) = headers.get(header::SET_COOKIE)
            && let Some(pair) = set_cookie.to_str()?.split(';').next()
        {
            self.cookie = Some(pair.to_owned());
        }
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok(Reply {
            status,
            headers,
            text,
        })
    }

    async fn get(&mut self, path: &str) -> Result<Reply> {
        self.request(Method::GET, path, None, None).await
    }

    async fn post_form(&mut self, path: &str, pairs: &[(&str, &str)]) -> Result<Reply> {
        let body = {
            let mut encoded = form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                encoded.append_pair(k, v);
            }
            encoded.finish()
        };
        self.request(
            Method::POST,
            path,
            Some(("application/x-www-form-urlencoded", body)),
            None,
        )
        .await
    }

    async fn login_standard(&mut self, email: &str, password: &str) -> Result<Reply> {
        let page = self.get("/login").await?;
        page.status(200);
        let csrf = page.token()?.to_owned();
        self.post_form(
            "/login",
            &[("_token", &csrf), ("email", email), ("password", password)],
        )
        .await
    }
}

fn parse_query_params(raw_url: &str) -> Result<HashMap<String, String>> {
    let parsed = Url::parse(raw_url)?;
    Ok(parsed.query_pairs().into_owned().collect())
}

fn base_oidc_env(extra: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let mut env = vec![
        ("AUTH_METHOD", "oidc".to_owned()),
        ("OIDC_NAME", "Corp SSO".to_owned()),
        ("OIDC_ISSUER", OIDC_ISSUER.to_owned()),
        ("OIDC_ISSUER_DISCOVER", "true".to_owned()),
        ("OIDC_CLIENT_ID", OIDC_CLIENT_ID.to_owned()),
        ("OIDC_CLIENT_SECRET", OIDC_CLIENT_SECRET.to_owned()),
    ];
    for (k, v) in extra {
        // Convert known static keys or overwrite existing keys.
        if let Some(pos) = env.iter().position(|(existing, _)| existing == k) {
            env[pos].1 = (*v).to_owned();
        } else {
            let static_key: &'static str = match *k {
                "AUTH_AUTO_INITIATE" => "AUTH_AUTO_INITIATE",
                "APP_KEY" => "APP_KEY",
                "OIDC_ADDITIONAL_SCOPES" => "OIDC_ADDITIONAL_SCOPES",
                "OIDC_DISPLAY_NAME_CLAIMS" => "OIDC_DISPLAY_NAME_CLAIMS",
                "OIDC_EXTERNAL_ID_CLAIM" => "OIDC_EXTERNAL_ID_CLAIM",
                "OIDC_GROUPS_CLAIM" => "OIDC_GROUPS_CLAIM",
                "OIDC_USER_TO_GROUPS" => "OIDC_USER_TO_GROUPS",
                "OIDC_REMOVE_FROM_GROUPS" => "OIDC_REMOVE_FROM_GROUPS",
                "OIDC_END_SESSION_ENDPOINT" => "OIDC_END_SESSION_ENDPOINT",
                "OIDC_DUMP_USER_DETAILS" => "OIDC_DUMP_USER_DETAILS",
                "OIDC_FETCH_AVATAR" => "OIDC_FETCH_AVATAR",
                "OIDC_PUBLIC_KEY" => "OIDC_PUBLIC_KEY",
                "OIDC_ALLOWED_ALGS" => "OIDC_ALLOWED_ALGS",
                "OIDC_AUTH_ENDPOINT" => "OIDC_AUTH_ENDPOINT",
                "OIDC_TOKEN_ENDPOINT" => "OIDC_TOKEN_ENDPOINT",
                "OIDC_USERINFO_ENDPOINT" => "OIDC_USERINFO_ENDPOINT",
                "ALLOWED_SSR_HOSTS" => "ALLOWED_SSR_HOSTS",
                "GOOGLE_APP_ID" => "GOOGLE_APP_ID",
                "GOOGLE_APP_SECRET" => "GOOGLE_APP_SECRET",
                _ => continue,
            };
            env.push((static_key, (*v).to_owned()));
        }
    }
    env
}

async fn start_oidc_login(
    client: &mut Client<'_>,
    idp: &MockIdpState,
) -> Result<(String, String, HashMap<String, String>)> {
    let page = client.get("/login?prevent_auto_init=true").await?;
    page.status(200);
    let csrf = page.token()?.to_owned();
    let redirect = client.post_form("/oidc/login", &[("_token", &csrf)]).await?;
    redirect.status(302);
    let loc = redirect.location()?.to_owned();
    let params = parse_query_params(&loc)?;
    let state = params.get("state").cloned().ok_or("missing state param")?;
    let nonce = params.get("nonce").cloned().ok_or("missing nonce param")?;
    idp.set_pkce_challenge(params.get("code_challenge").cloned());
    Ok((state, nonce, params))
}

fn id_token_claims(sub: &str, nonce: &str, extra: Value) -> Value {
    let now = now_unix();
    let mut map = match extra {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    map.entry("iss".to_owned()).or_insert_with(|| json!(OIDC_ISSUER));
    map.entry("aud".to_owned())
        .or_insert_with(|| json!(OIDC_CLIENT_ID));
    map.entry("sub".to_owned()).or_insert_with(|| json!(sub));
    map.entry("nonce".to_owned()).or_insert_with(|| json!(nonce));
    map.entry("iat".to_owned()).or_insert_with(|| json!(now));
    map.entry("exp".to_owned()).or_insert_with(|| json!(now + 300));
    Value::Object(map)
}

async fn run_oidc_callback(client: &mut Client<'_>, state: &str, code: &str) -> Result<Reply> {
    let query = {
        let mut ser = form_urlencoded::Serializer::new(String::new());
        ser.append_pair("state", state).append_pair("code", code);
        ser.finish()
    };
    client.get(&format!("/oidc/callback?{query}")).await
}

// ===========================================================================
// 1. OIDC guard, views, auto-initiate, and HTTP method checks
// ===========================================================================

#[tokio::test]
async fn oidc_guard_login_views_auto_initiate_and_methods() -> Result<()> {
    live(|fixture| async move {
        // Standard mode: /oidc/* blocked by guard:oidc; wrong HTTP methods return 405.
        let standard_srv = Server::start(&fixture, vec![], None, None).await?;
        let mut c = standard_srv.client();
        let login_page = c.get("/login").await?;
        login_page.status(200);
        let csrf = login_page.token()?.to_owned();

        let wrong_login = c.get("/oidc/login").await?;
        wrong_login.status(405);
        assert_eq!(
            wrong_login
                .headers
                .get(header::ALLOW)
                .and_then(|v| v.to_str().ok()),
            Some("POST")
        );

        let wrong_cb = c.post_form("/oidc/callback", &[("_token", &csrf)]).await?;
        wrong_cb.status(405);
        assert_eq!(
            wrong_cb.headers.get(header::ALLOW).and_then(|v| v.to_str().ok()),
            Some("GET, HEAD")
        );

        let wrong_logout = c.get("/oidc/logout").await?;
        wrong_logout.status(405);

        for reply in [
            c.post_form("/oidc/login", &[("_token", &csrf)]).await?,
            c.get("/oidc/callback?state=x&code=y").await?,
            c.post_form("/oidc/logout", &[("_token", &csrf)]).await?,
        ] {
            reply.status(302);
            assert_eq!(reply.location()?, "/");
        }

        // OIDC mode: GET /login renders OIDC button; POST /login blocked by guard:standard,ldap.
        let idp = MockIdpState::new()?;
        let oidc_srv = Server::start(&fixture, base_oidc_env(&[]), Some(idp.clone()), None).await?;
        let mut oc = oidc_srv.client();
        let page = oc.get("/login").await?;
        page.status(200);
        let page_props =
            crate::inertia_test::parse_props(&page.text).ok_or("expected Inertia login props")?;
        assert_eq!(page_props["auth_method"], "oidc");
        assert_eq!(page_props["mode"], "standard");
        assert_eq!(page_props["app"]["oidcName"], "Corp SSO");
        let csrf = page.token()?.to_owned();
        let blocked_pw = oc
            .post_form(
                "/login",
                &[
                    ("_token", &csrf),
                    ("email", ADMIN_EMAIL),
                    ("password", ADMIN_PASS),
                ],
            )
            .await?;
        blocked_pw.status(302);
        assert_eq!(blocked_pw.location()?, "/");

        // AUTH_AUTO_INITIATE=true renders auth.login-initiate with CSP nonce unless prevent_auto_init=true
        // or a Socialite driver is active.
        let auto_srv = Server::start(
            &fixture,
            base_oidc_env(&[("AUTH_AUTO_INITIATE", "true")]),
            Some(idp.clone()),
            None,
        )
        .await?;
        let mut ac = auto_srv.client();
        let auto_page = ac.get("/login").await?;
        auto_page.status(200);
        let auto_props =
            crate::inertia_test::parse_props(&auto_page.text).ok_or("expected Inertia initiate props")?;
        assert_eq!(auto_props["mode"], "initiate");
        assert_eq!(auto_props["auth_method"], "oidc");
        assert!(auto_page.text.contains("nonce=\""));
        let prevented = ac.get("/login?prevent_auto_init=true").await?;
        prevented.status(200);
        let prevented_props =
            crate::inertia_test::parse_props(&prevented.text).ok_or("expected Inertia props")?;
        assert_eq!(prevented_props["mode"], "standard");
        assert_eq!(prevented_props["app"]["oidcName"], "Corp SSO");

        // A failed callback flashes an error; the next /login must show it instead of
        // auto-submitting to the IdP again (no /login -> IdP -> /login loop).
        let failed = ac.get("/oidc/callback?state=bogus&code=bogus").await?;
        failed.status(302);
        assert_eq!(failed.location()?, "/login");
        let after_error = ac.get("/login").await?;
        after_error.status(200);
        let after_props =
            crate::inertia_test::parse_props(&after_error.text).ok_or("expected Inertia props")?;
        assert_eq!(after_props["mode"], "standard");
        assert_eq!(after_props["app"]["oidcName"], "Corp SSO");
        // The error is consumed once; a later visit auto-initiates again.
        let again = ac.get("/login").await?;
        again.status(200);
        let again_props = crate::inertia_test::parse_props(&again.text).ok_or("expected Inertia props")?;
        assert_eq!(again_props["mode"], "initiate");

        // Active Socialite driver disables auto-initiate.
        let auto_with_social = Server::start(
            &fixture,
            base_oidc_env(&[
                ("AUTH_AUTO_INITIATE", "true"),
                ("GOOGLE_APP_ID", "g-id"),
                ("GOOGLE_APP_SECRET", "g-sec"),
            ]),
            Some(idp),
            None,
        )
        .await?;
        let mut sc = auto_with_social.client();
        let both_page = sc.get("/login").await?;
        both_page.status(200);
        let both_props = crate::inertia_test::parse_props(&both_page.text).ok_or("expected Inertia props")?;
        assert_eq!(both_props["mode"], "standard");
        assert_eq!(both_props["auth_method"], "oidc");
        assert!(both_props["social_drivers"].get("google").is_some());

        Ok(())
    })
    .await
}

// ===========================================================================
// 2. OIDC full flow: discovery caching, PKCE, HTTP Basic, matching, logout
// ===========================================================================

#[tokio::test]
async fn oidc_full_login_discovery_caching_pkce_basic_auth_claims_and_logout() -> Result<()> {
    live(|fixture| async move {
        let idp = MockIdpState::new()?;
        if let Ok(mut d) = idp.discovery.lock() {
            *d = DiscoveryBehavior::Normal {
                issuer: OIDC_ISSUER.to_owned(),
                jwks_uri: format!("{OIDC_ISSUER}/jwks"),
                userinfo_endpoint: Some(format!("{OIDC_ISSUER}/userinfo")),
                // Existing query param tests `?` vs `&` preservation on RP-initiated logout.
                end_session_endpoint: Some(format!("{OIDC_ISSUER}/logout?tenant=acme")),
            };
        }

        let srv = Server::start(
            &fixture,
            base_oidc_env(&[
                ("OIDC_ADDITIONAL_SCOPES", "groups, profile , custom"),
                ("OIDC_DISPLAY_NAME_CLAIMS", "given_name|family_name"),
                ("OIDC_END_SESSION_ENDPOINT", "true"),
            ]),
            Some(idp.clone()),
            None,
        )
        .await?;

        let mut c = srv.client();
        let (state, nonce, params) = start_oidc_login(&mut c, &idp).await?;
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("openid profile email groups custom")
        );
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some("https://wiki.example.test/oidc/callback")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert!(params.get("code_challenge").is_some_and(|v| !v.is_empty()));

        let before_cookie = c.cookie.clone();
        idp.set_claims(id_token_claims(
            "sub-Alice-1",
            &nonce,
            json!({
                "email": "alice@example.test",
                "given_name": "Alice",
                "family_name": "Lovelace",
            }),
        ));

        let cb = run_oidc_callback(&mut c, &state, "auth-code-1").await?;
        cb.status(302);
        assert_eq!(cb.location()?, "/");
        assert_ne!(c.cookie, before_cookie, "session must rotate on OIDC login");
        assert!(idp.last_token_basic_ok.lock().map(|g| *g).unwrap_or(false));
        assert!(idp.last_token_pkce_ok.lock().map(|g| *g).unwrap_or(false));
        // ID token had external_id, email, and display name -> UserInfo MUST NOT be called.
        assert_eq!(idp.userinfo_hits.load(Ordering::SeqCst), 0);

        let users_table = fixture.table("users");
        let row: (u32, String, String, String) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, name, email, external_auth_id FROM {users_table} WHERE email=?"
        )))
        .bind("alice@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(row.1, "Alice Lovelace");
        assert_eq!(row.3, "sub-Alice-1");

        // Audit log records auth_register and auth_login with `oidc; ...`.
        let acts = fixture.table("activities");
        let login_detail: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {acts} WHERE type=? AND user_id=? ORDER BY id DESC LIMIT 1"
        )))
        .bind(ActivityType::AUTH_LOGIN)
        .bind(row.0)
        .fetch_one(&fixture.pool)
        .await?;
        assert!(
            login_detail.starts_with("oidc; "),
            "unexpected detail: {login_detail}"
        );

        // Already signed-in user hitting callback receives errors.oidc_already_logged_in.
        let home = c.get("/").await?;
        home.status(200);
        assert!(home.text.contains("/oidc/logout"));
        let csrf = home.token()?.to_owned();
        let already_login_start = c.post_form("/oidc/login", &[("_token", &csrf)]).await?;
        already_login_start.status(302);
        let already_params = parse_query_params(already_login_start.location()?)?;
        idp.set_pkce_challenge(already_params.get("code_challenge").cloned());
        idp.set_claims(id_token_claims(
            "sub-Alice-1",
            already_params
                .get("nonce")
                .map(String::as_str)
                .unwrap_or_default(),
            json!({"email": "alice@example.test", "given_name": "Alice"}),
        ));
        let already_cb = run_oidc_callback(
            &mut c,
            already_params
                .get("state")
                .map(String::as_str)
                .unwrap_or_default(),
            "auth-code-already",
        )
        .await?;
        already_cb.status(302);
        assert_eq!(already_cb.location()?, "/login");
        // Session file should contain the flashed already-logged-in error.
        let sess_raw = std::fs::read_to_string(srv.sessions_dir.path().join(c.session_id()?))?;
        assert!(
            sess_raw.to_ascii_lowercase().contains("already logged in"),
            "session flash: {sess_raw}"
        );

        // POST /oidc/logout clears session, rotates cookie, and redirects to discovered
        // end_session_endpoint preserving `?tenant=acme&id_token_hint=...&post_logout_redirect_uri=...`.
        let home2 = c.get("/").await?;
        let logout_csrf = home2.token()?.to_owned();
        let pre_logout_cookie = c.cookie.clone();
        let logout_resp = c.post_form("/oidc/logout", &[("_token", &logout_csrf)]).await?;
        logout_resp.status(302);
        assert_ne!(c.cookie, pre_logout_cookie);
        let logout_loc = logout_resp.location()?;
        assert!(logout_loc.starts_with("https://idp.example.test/logout?tenant=acme&"));
        let logout_params = parse_query_params(logout_loc)?;
        assert_eq!(logout_params.get("tenant").map(String::as_str), Some("acme"));
        assert!(
            logout_params
                .get("id_token_hint")
                .is_some_and(|v| v.split('.').count() == 3)
        );
        assert_eq!(
            logout_params.get("post_logout_redirect_uri").map(String::as_str),
            Some("https://wiki.example.test/")
        );

        // Discovery document was cached under `oidc-discovery::<issuer>` across login + callback + logout.
        assert_eq!(idp.discovery_hits.load(Ordering::SeqCst), 1);

        // Subsequent login for same external_auth_id matches existing user WITHOUT overwriting name/email.
        let mut c2 = srv.client();
        let (st2, n2, _) = start_oidc_login(&mut c2, &idp).await?;
        idp.set_claims(id_token_claims(
            "sub-Alice-1",
            &n2,
            json!({"email": "changed@example.test", "given_name": "Changed"}),
        ));
        run_oidc_callback(&mut c2, &st2, "auth-code-2").await?.status(302);
        let after_relogin: (String, String) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT name, email FROM {users_table} WHERE id=?"
        )))
        .bind(row.0)
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(after_relogin.0, "Alice Lovelace");
        assert_eq!(after_relogin.1, "alice@example.test");

        // Case sensitivity (utf8mb4_bin): `sub-alice-1` creates a distinct account.
        let mut c3 = srv.client();
        let (st3, n3, _) = start_oidc_login(&mut c3, &idp).await?;
        idp.set_claims(id_token_claims(
            "sub-alice-1",
            &n3,
            json!({"email": "alice-lower@example.test", "given_name": "Lower"}),
        ));
        run_oidc_callback(&mut c3, &st3, "auth-code-3").await?.status(302);
        let lower_id: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {users_table} WHERE email=?"
        )))
        .bind("alice-lower@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_ne!(lower_id, row.0);

        // NO email auto-linking: new external_auth_id with existing email fails with error_user_exists_different_creds.
        let mut c4 = srv.client();
        let (st4, n4, _) = start_oidc_login(&mut c4, &idp).await?;
        idp.set_claims(id_token_claims(
            "sub-different-person",
            &n4,
            json!({"email": "alice@example.test", "given_name": "Attacker"}),
        ));
        let collide = run_oidc_callback(&mut c4, &st4, "auth-code-4").await?;
        collide.status(302);
        assert_eq!(collide.location()?, "/login");
        let err_page = c4.get("/login").await?;
        assert!(err_page.text.contains("alice@example.test"));
        assert!(err_page.text.contains("different credentials") || err_page.text.contains("already exists"));

        // OIDC_END_SESSION_ENDPOINT=false stays local on logout.
        let local_logout_srv = Server::start(
            &fixture,
            base_oidc_env(&[("OIDC_END_SESSION_ENDPOINT", "false")]),
            Some(idp.clone()),
            None,
        )
        .await?;
        let mut lc = local_logout_srv.client();
        let (stl, nl, _) = start_oidc_login(&mut lc, &idp).await?;
        idp.set_claims(id_token_claims(
            "sub-Alice-1",
            &nl,
            json!({"email": "alice@example.test", "name": "Alice"}),
        ));
        let cb_local = run_oidc_callback(&mut lc, &stl, "code-local").await?;
        cb_local.status(302);
        assert_eq!(cb_local.location()?, "/");
        let lhome = lc.get("/").await?;
        lhome.status(200);
        let lcsrf = lhome.token()?.to_owned();
        let lout = lc.post_form("/oidc/logout", &[("_token", &lcsrf)]).await?;
        lout.status(302);
        assert_eq!(lout.location()?, "/");

        Ok(())
    })
    .await
}

// ===========================================================================
// 3. Conditional UserInfo (JSON + signed JWT), static PEM key, OIDC_ALLOWED_ALGS
// ===========================================================================

#[tokio::test]
async fn oidc_conditional_userinfo_json_and_signed_jwt_and_static_public_key() -> Result<()> {
    live(|fixture| async move {
        let idp = MockIdpState::new()?;
        let srv = Server::start(&fixture, base_oidc_env(&[]), Some(idp.clone()), None).await?;

        // 3a. ID token lacks email & name -> conditional UserInfo JSON fetches email; name falls back to external_id.
        if let Ok(mut ui) = idp.userinfo.lock() {
            *ui = UserInfoBehavior::Json(serde_json::from_value(
                json!({"sub": "u-userinfo-1", "email": "ui1@example.test"}),
            )?);
        }
        let mut c = srv.client();
        let (st, n, _) = start_oidc_login(&mut c, &idp).await?;
        idp.set_claims(id_token_claims("u-userinfo-1", &n, json!({})));
        let cb = run_oidc_callback(&mut c, &st, "code-ui-1").await?;
        cb.status(302);
        assert_eq!(cb.location()?, "/");
        assert_eq!(idp.userinfo_hits.load(Ordering::SeqCst), 1);

        let users_table = fixture.table("users");
        let name: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT name FROM {users_table} WHERE email=?"
        )))
        .bind("ui1@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(name, "u-userinfo-1");

        // 3b. Signed `application/jwt` UserInfo verified via JWKS and merged.
        if let Ok(mut ui) = idp.userinfo.lock() {
            *ui = UserInfoBehavior::SignedJwt(serde_json::from_value(json!({
                "iss": OIDC_ISSUER,
                "aud": OIDC_CLIENT_ID,
                "sub": "u-jwt-ui",
                "email": "jwtui@example.test",
                "name": "Signed UserInfo"
            }))?);
        }
        let mut c2 = srv.client();
        let (st2, n2, _) = start_oidc_login(&mut c2, &idp).await?;
        idp.set_claims(id_token_claims("u-jwt-ui", &n2, json!({})));
        run_oidc_callback(&mut c2, &st2, "code-ui-jwt").await?.status(302);
        let jwt_name: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT name FROM {users_table} WHERE email=?"
        )))
        .bind("jwtui@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(jwt_name, "Signed UserInfo");

        // 3c. UserInfo with mismatched `sub` is rejected.
        if let Ok(mut ui) = idp.userinfo.lock() {
            *ui = UserInfoBehavior::Json(serde_json::from_value(
                json!({"sub": "wrong-sub", "email": "spoof@example.test"}),
            )?);
        }
        let mut c3 = srv.client();
        let (st3, n3, _) = start_oidc_login(&mut c3, &idp).await?;
        idp.set_claims(id_token_claims("u-real-sub", &n3, json!({})));
        let bad_ui = run_oidc_callback(&mut c3, &st3, "code-ui-bad").await?;
        bad_ui.status(302);
        assert_eq!(bad_ui.location()?, "/login");
        let spoof_exists: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {users_table} WHERE email=?)"
        )))
        .bind("spoof@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert!(!spoof_exists);

        // 3d. Missing email in both ID token and UserInfo flashes errors.oidc_no_email_address.
        if let Ok(mut ui) = idp.userinfo.lock() {
            *ui = UserInfoBehavior::Json(serde_json::from_value(
                json!({"sub": "u-no-email", "name": "No Email"}),
            )?);
        }
        let mut c4 = srv.client();
        let (st4, n4, _) = start_oidc_login(&mut c4, &idp).await?;
        idp.set_claims(id_token_claims("u-no-email", &n4, json!({})));
        let no_email = run_oidc_callback(&mut c4, &st4, "code-no-email").await?;
        no_email.status(302);
        assert_eq!(no_email.location()?, "/login");
        let no_email_page = c4.get("/login").await?;
        assert!(no_email_page.text.contains("email address"));

        // 3e. Static OIDC_PUBLIC_KEY=file://... with discovery disabled verifies without hitting discovery/JWKS.
        let pem_dir = tempfile::tempdir()?;
        let pem_path = pem_dir.path().join("idp.pem");
        std::fs::write(&pem_path, RSA_K1_PUB_PEM)?;
        let pem_uri = format!("file://{}", pem_path.display());

        let idp_static = MockIdpState::new()?;
        let static_srv = Server::start(
            &fixture,
            base_oidc_env(&[
                ("OIDC_ISSUER_DISCOVER", "false"),
                ("OIDC_AUTH_ENDPOINT", "https://idp.example.test/authorize"),
                ("OIDC_TOKEN_ENDPOINT", "https://idp.example.test/token"),
                ("OIDC_PUBLIC_KEY", &pem_uri),
            ]),
            Some(idp_static.clone()),
            None,
        )
        .await?;
        let mut cs = static_srv.client();
        let (sts, ns, _) = start_oidc_login(&mut cs, &idp_static).await?;
        idp_static.set_claims(id_token_claims(
            "u-static-key",
            &ns,
            json!({"email": "static@example.test", "name": "Static Key User"}),
        ));
        let cb_static = run_oidc_callback(&mut cs, &sts, "code-static").await?;
        cb_static.status(302);
        assert_eq!(cb_static.location()?, "/");
        assert_eq!(idp_static.discovery_hits.load(Ordering::SeqCst), 0);
        assert_eq!(idp_static.jwks_hits.load(Ordering::SeqCst), 0);

        // 3f. OIDC_ALLOWED_ALGS: ES256 rejected under default RS256, accepted with RS256,ES256.
        if let Ok(mut h) = idp.next_id_token_header.lock() {
            *h = json!({"alg": "ES256", "kid": "ec1", "typ": "JWT"});
        }
        if let Ok(mut flag) = idp.use_es256.lock() {
            *flag = true;
        }
        let mut ces_rej = srv.client();
        let (ste1, ne1, _) = start_oidc_login(&mut ces_rej, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-es256",
            &ne1,
            json!({"email": "es256@example.test", "name": "ES256 User"}),
        ));
        let es_rej = run_oidc_callback(&mut ces_rej, &ste1, "code-es-rej").await?;
        es_rej.status(302);
        assert_eq!(es_rej.location()?, "/login");

        let es_srv = Server::start(
            &fixture,
            base_oidc_env(&[("OIDC_ALLOWED_ALGS", "RS256,ES256")]),
            Some(idp.clone()),
            None,
        )
        .await?;
        let mut ces_ok = es_srv.client();
        let (ste2, ne2, _) = start_oidc_login(&mut ces_ok, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-es256",
            &ne2,
            json!({"email": "es256@example.test", "name": "ES256 User"}),
        ));
        let es_ok = run_oidc_callback(&mut ces_ok, &ste2, "code-es-ok").await?;
        es_ok.status(302);
        assert_eq!(es_ok.location()?, "/");

        Ok(())
    })
    .await
}

// ===========================================================================
// 4. OIDC security rejections & discovery/JWKS transport hardening
// ===========================================================================

#[tokio::test]
async fn oidc_security_rejections_and_discovery_hardening() -> Result<()> {
    live(|fixture| async move {

    // 4a. Discovery hardening failures: issuer mismatch, non-HTTPS jwks_uri, redirect, >64KiB, text/html.
    for bad_discovery in [
        DiscoveryBehavior::Normal {
            issuer: "https://other-idp.example.test".to_owned(),
            jwks_uri: format!("{OIDC_ISSUER}/jwks"),
            userinfo_endpoint: None,
            end_session_endpoint: None,
        },
        DiscoveryBehavior::Normal {
            issuer: OIDC_ISSUER.to_owned(),
            jwks_uri: "http://idp.example.test/jwks".to_owned(),
            userinfo_endpoint: None,
            end_session_endpoint: None,
        },
        DiscoveryBehavior::Redirect,
        DiscoveryBehavior::Oversized,
        DiscoveryBehavior::HtmlContentType,
    ] {
        let idp = MockIdpState::new()?;
        if let Ok(mut d) = idp.discovery.lock() {
            *d = bad_discovery;
        }
        let srv = Server::start(&fixture, base_oidc_env(&[]), Some(idp), None).await?;
        let mut c = srv.client();
        let page = c.get("/login").await?;
        let csrf = page.token()?.to_owned();
        let resp = c.post_form("/oidc/login", &[("_token", &csrf)]).await?;
        resp.status(302);
        assert_eq!(resp.location()?, "/login");
    }

    // 4b. JWKS hardening failures: >256KiB, redirect, use=enc only, alg=RS512 mismatch.
    for bad_jwks in [
        JwksBehavior::Oversized,
        JwksBehavior::Redirect,
        JwksBehavior::OnlyEncKey,
        JwksBehavior::Rs512MismatchKey,
    ] {
        let idp = MockIdpState::new()?;
        if let Ok(mut j) = idp.jwks.lock() {
            *j = bad_jwks;
        }
        let srv = Server::start(&fixture, base_oidc_env(&[]), Some(idp.clone()), None).await?;
        let mut c = srv.client();
        let (st, n, _) = start_oidc_login(&mut c, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-jwks-bad",
            &n,
            json!({"email": "badjwks@example.test", "name": "Bad JWKS"}),
        ));
        let resp = run_oidc_callback(&mut c, &st, "code-bad-jwks").await?;
        resp.status(302);
        assert_eq!(resp.location()?, "/login");
    }

    // 4c. ID token cryptographic and claim rejection cases.
    let idp = MockIdpState::new()?;
    let srv = Server::start(&fixture, base_oidc_env(&[]), Some(idp.clone()), None).await?;
    let now = now_unix();

    type TokenBuilder = Box<dyn Fn(&str) -> Result<String> + Send + Sync>;
    let bad_token_builders: Vec<(&str, TokenBuilder)> = vec![
        (
            "alg-none",
            Box::new(|nonce| {
                sign_none_jwt(
                    &json!({"alg": "none", "typ": "JWT"}),
                    &id_token_claims("u1", nonce, json!({"email": "a@example.test"})),
                )
            }),
        ),
        (
            "hs256-rsa-pem-confusion",
            Box::new(|nonce| {
                sign_hs256_jwt(
                    &json!({"alg": "HS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims("u1", nonce, json!({"email": "a@example.test"})),
                    RSA_K1_PUB_PEM.as_bytes(),
                )
            }),
        ),
        (
            "unknown-kid",
            Box::new(|nonce| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "does-not-exist", "typ": "JWT"}),
                    &id_token_claims("u1", nonce, json!({"email": "a@example.test"})),
                )
            }),
        ),
        (
            "multi-audience",
            Box::new(|nonce| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims(
                        "u1",
                        nonce,
                        json!({"aud": [OIDC_CLIENT_ID, "other-client"], "azp": OIDC_CLIENT_ID, "email": "a@example.test"}),
                    ),
                )
            }),
        ),
        (
            "azp-mismatch",
            Box::new(|nonce| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims(
                        "u1",
                        nonce,
                        json!({"azp": "wrong-azp", "email": "a@example.test"}),
                    ),
                )
            }),
        ),
        (
            "exp-past-skew",
            Box::new(move |nonce| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims(
                        "u1",
                        nonce,
                        json!({"exp": now - 125, "email": "a@example.test"}),
                    ),
                )
            }),
        ),
        (
            "iat-future-past-skew",
            Box::new(move |nonce| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims(
                        "u1",
                        nonce,
                        json!({"iat": now + 130, "email": "a@example.test"}),
                    ),
                )
            }),
        ),
        (
            "empty-sub",
            Box::new(|nonce| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims("", nonce, json!({"email": "a@example.test"})),
                )
            }),
        ),
        (
            "wrong-nonce",
            Box::new(|_| {
                sign_rs256_jwt(
                    &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
                    &id_token_claims("u1", "totally-wrong-nonce", json!({"email": "a@example.test"})),
                )
            }),
        ),
    ];

    for (label, build_token) in bad_token_builders {
        let mut c = srv.client();
        let (st, n, _) = start_oidc_login(&mut c, &idp).await?;
        idp.set_raw_id_token(build_token(&n)?);
        let resp = run_oidc_callback(&mut c, &st, "code-neg").await?;
        resp.status(302);
        assert_eq!(resp.location()?, "/login", "case `{label}` must be rejected");
    }

    // 4d. exp within +120s skew (`now - 60`) is accepted; state replay is rejected on 2nd call.
    let mut c_ok = srv.client();
    let (st_ok, n_ok, _) = start_oidc_login(&mut c_ok, &idp).await?;
    idp.set_raw_id_token(sign_rs256_jwt(
        &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
        &id_token_claims(
            "u-skew-ok",
            &n_ok,
            json!({"exp": now - 60, "email": "skew@example.test", "name": "Skew Ok"}),
        ),
    )?);
    let ok_resp = run_oidc_callback(&mut c_ok, &st_ok, "code-skew").await?;
    ok_resp.status(302);
    assert_eq!(ok_resp.location()?, "/");

    // State mismatch + single-use replay + expired state (>180 s).
    let mut c_st = srv.client();
    let (st_good, _, _) = start_oidc_login(&mut c_st, &idp).await?;
    let wrong_st = run_oidc_callback(&mut c_st, "wrong-state", "code-1").await?;
    wrong_st.status(302);
    assert_eq!(wrong_st.location()?, "/login");
    // Even passing the original state now MUST fail because oidc_state was pulled once.
    let replayed = run_oidc_callback(&mut c_st, &st_good, "code-1").await?;
    replayed.status(302);
    assert_eq!(replayed.location()?, "/login");

    // Expired state (>180s): rewrite session file `oidc_state` timestamp to `now - 181`.
    let mut c_exp = srv.client();
    let (st_exp, n_exp, _) = start_oidc_login(&mut c_exp, &idp).await?;
    let sess_path = srv.sessions_dir.path().join(c_exp.session_id()?);
    let mut sess_json: Value = serde_json::from_slice(&std::fs::read(&sess_path)?)?;
    sess_json["oidc_state"] = json!(format!("{}:{st_exp}", now_unix() - 181));
    std::fs::write(&sess_path, serde_json::to_vec(&sess_json)?)?;
    idp.set_claims(id_token_claims(
        "u-exp-state",
        &n_exp,
        json!({"email": "expstate@example.test", "name": "Expired State"}),
    ));
    let exp_resp = run_oidc_callback(&mut c_exp, &st_exp, "code-exp").await?;
    exp_resp.status(302);
    assert_eq!(exp_resp.location()?, "/login");

    Ok(())
    })
    .await
}

// ===========================================================================
// 5. OIDC_DUMP_USER_DETAILS post-verification + Cache-Control: no-store + warnings
// ===========================================================================

#[tokio::test]
async fn oidc_dump_user_details_post_verification_and_startup_warnings() -> Result<()> {
    live(|fixture| async move {
        let idp = MockIdpState::new()?;
        let srv = Server::start(
            &fixture,
            base_oidc_env(&[("OIDC_DUMP_USER_DETAILS", "true")]),
            Some(idp.clone()),
            None,
        )
        .await?;

        // Invalid token (bad nonce) MUST fail BEFORE dumping anything.
        let mut c_bad = srv.client();
        let (st_bad, _, _) = start_oidc_login(&mut c_bad, &idp).await?;
        idp.set_raw_id_token(sign_rs256_jwt(
            &json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
            &id_token_claims("u-dump", "wrong-nonce", json!({"email": "dump@example.test"})),
        )?);
        let bad_resp = run_oidc_callback(&mut c_bad, &st_bad, "code-bad").await?;
        bad_resp.status(302);
        assert_eq!(bad_resp.location()?, "/login");

        // Valid token returns claims-only JSON with Cache-Control: no-store and zero secrets/tokens.
        let mut c_ok = srv.client();
        let (st_ok, n_ok, _) = start_oidc_login(&mut c_ok, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-dump-ok",
            &n_ok,
            json!({"email": "dump@example.test", "name": "Dump User", "groups": ["ops"]}),
        ));
        let dump_resp = run_oidc_callback(&mut c_ok, &st_ok, "code-ok").await?;
        dump_resp.status(200);
        let cc = dump_resp
            .headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(cc.contains("no-store"), "expected no-store, got: {cc}");
        let dumped: Value = serde_json::from_str(&dump_resp.text)?;
        assert_eq!(dumped["sub"], "u-dump-ok");
        assert_eq!(dumped["email"], "dump@example.test");
        assert!(!dump_resp.text.contains("oidc-access-token-secret-value"));
        assert!(!dump_resp.text.contains("oidc-refresh-token-secret-value"));
        assert!(!dump_resp.text.contains(OIDC_CLIENT_SECRET));
        assert!(dumped.get("id_token").is_none());

        // Startup warnings check (threat-model T24).
        let cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OIDC_DUMP_USER_DETAILS", "true"),
            ("LDAP_DUMP_USER_DETAILS", "true"),
            ("SAML2_DUMP_USER_DETAILS", "true"),
        ])?;
        let warnings = startup_dump_warnings(&cfg);
        assert_eq!(warnings.len(), 3);
        assert!(warnings.iter().any(|w| w.contains("OIDC_DUMP_USER_DETAILS")));

        Ok(())
    })
    .await
}

// ===========================================================================
// 6. OIDC group sync + MFA handoff (preserving id_token) + avatar SSRF hardening
// ===========================================================================

#[tokio::test]
async fn oidc_group_sync_mfa_handoff_and_avatar_ssrf_hardening() -> Result<()> {
    live(|fixture| async move {
        let (avatar_addr, avatar_handle) = spawn_avatar_server().await?;
        let admin = fixture.repo.user_context(1).await?;

        let engineers = fixture
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Engineers",
                    description: "OIDC synced engineers",
                    external_auth_id: "eng-team",
                    mfa_enforced: true,
                    permissions: &[],
                },
            )
            .await?;
        let reviewers = fixture
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Reviewers",
                    description: "OIDC synced reviewers",
                    external_auth_id: "rev-team",
                    mfa_enforced: false,
                    permissions: &[],
                },
            )
            .await?;

        let idp = MockIdpState::new()?;
        let srv = Server::start(
            &fixture,
            base_oidc_env(&[
                ("APP_KEY", FIXTURE_KEY),
                ("OIDC_USER_TO_GROUPS", "true"),
                ("OIDC_GROUPS_CLAIM", "org.roles"),
                ("OIDC_REMOVE_FROM_GROUPS", "false"),
                ("OIDC_FETCH_AVATAR", "true"),
                ("OIDC_END_SESSION_ENDPOINT", "true"),
            ]),
            Some(idp.clone()),
            None,
        )
        .await?;

        // 6a. Default SSR policy blocks loopback avatar URL, logs without payload, and continues login.
        // GroupSync runs BEFORE LoginService::login, attaching `Engineers` (mfa_enforced=true),
        // which stops OIDC callback at `/mfa/setup`.
        let mut c = srv.client();
        let (st, n, _) = start_oidc_login(&mut c, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-mfa-sync",
            &n,
            json!({
                "email": "mfa-sync@example.test",
                "name": "MFA Sync User",
                "picture": format!("http://{avatar_addr}/avatar.png"),
                "org": {"roles": ["eng-team", 123, {"bad": true}]},
            }),
        ));
        let cb = run_oidc_callback(&mut c, &st, "code-mfa-sync").await?;
        cb.status(302);
        assert_eq!(cb.location()?, "/mfa/setup");

        let users_table = fixture.table("users");
        let (user_id, image_id): (u32, i32) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, image_id FROM {users_table} WHERE email=?"
        )))
        .bind("mfa-sync@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(image_id, 0, "default SSR policy must block loopback avatar fetch");

        // Verify Engineers role was synced before MFA completion.
        let role_user = fixture.table("role_user");
        let attached_roles: Vec<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT role_id FROM {role_user} WHERE user_id=? ORDER BY role_id"
        )))
        .bind(user_id)
        .fetch_all(&fixture.pool)
        .await?;
        assert!(attached_roles.contains(&engineers.id));

        // Complete backup-codes setup during enforced MFA setup -> redirects to /login with notification.
        let bc_gen = c.get("/mfa/backup_codes/generate").await?;
        bc_gen.status(200);
        let bc_csrf = bc_gen.token()?.to_owned();
        let backup_code = bc_gen
            .text
            .split("data:application/octet-stream;base64,")
            .nth(1)
            .and_then(|tail| tail.split('"').next())
            .and_then(|b64| STANDARD.decode(b64).ok())
            .and_then(|raw| String::from_utf8(raw).ok())
            .and_then(|all| all.lines().find(|l| !l.trim().is_empty()).map(str::to_owned))
            .ok_or("missing generated backup code")?;
        let confirm = c
            .post_form("/mfa/backup_codes/confirm", &[("_token", &bc_csrf)])
            .await?;
        confirm.status(302);
        assert_eq!(confirm.location()?, "/login");

        // Next OIDC login stops at `/mfa/verify`; verifying the backup code completes login with
        // original method `oidc` AND preserves `oidc_id_token` across MFA rotation for POST /oidc/logout!
        let (st_v, n_v, _) = start_oidc_login(&mut c, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-mfa-sync",
            &n_v,
            json!({
                "email": "mfa-sync@example.test",
                "name": "MFA Sync User",
                "org": {"roles": ["eng-team"]},
            }),
        ));
        let cb_v = run_oidc_callback(&mut c, &st_v, "code-mfa-verify").await?;
        cb_v.status(302);
        assert_eq!(cb_v.location()?, "/mfa/verify");

        let verify_page = c.get("/mfa/verify").await?;
        verify_page.status(200);
        let verify_csrf = verify_page.token()?.to_owned();
        let verified = c
            .post_form(
                "/mfa/backup_codes/verify",
                &[("_token", &verify_csrf), ("code", &backup_code)],
            )
            .await?;
        verified.status(302);
        assert_eq!(verified.location()?, "/");

        let acts = fixture.table("activities");
        let login_detail: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {acts} WHERE type=? AND user_id=? ORDER BY id DESC LIMIT 1"
        )))
        .bind(ActivityType::AUTH_LOGIN)
        .bind(user_id)
        .fetch_one(&fixture.pool)
        .await?;
        assert!(login_detail.starts_with("oidc; "), "got {login_detail}");

        let home = c.get("/").await?;
        home.status(200);
        let logout_csrf = home.token()?.to_owned();
        let logout_resp = c.post_form("/oidc/logout", &[("_token", &logout_csrf)]).await?;
        logout_resp.status(302);
        let logout_params = parse_query_params(logout_resp.location()?)?;
        assert!(
            logout_params
                .get("id_token_hint")
                .is_some_and(|v| v.split('.').count() == 3),
            "oidc_id_token must survive MFA session rotation"
        );

        // 6b. Re-login with OIDC_REMOVE_FROM_GROUPS=true removes Engineers and attaches Reviewers,
        // AND with explicit ALLOWED_SSR_HOSTS fetches valid PNG avatar and stores `images` row.
        let allow_host = format!("http://{avatar_addr}");
        let srv_avatar = Server::start(
            &fixture,
            base_oidc_env(&[
                ("APP_KEY", FIXTURE_KEY),
                ("OIDC_USER_TO_GROUPS", "true"),
                ("OIDC_GROUPS_CLAIM", "org.roles"),
                ("OIDC_REMOVE_FROM_GROUPS", "true"),
                ("OIDC_FETCH_AVATAR", "true"),
                ("ALLOWED_SSR_HOSTS", &allow_host),
            ]),
            Some(idp.clone()),
            None,
        )
        .await?;

        let mut c2 = srv_avatar.client();
        let (st2, n2, _) = start_oidc_login(&mut c2, &idp).await?;
        idp.set_claims(id_token_claims(
            "u-mfa-sync",
            &n2,
            json!({
                "email": "mfa-sync@example.test",
                "name": "MFA Sync User",
                "picture": format!("http://{avatar_addr}/avatar.png"),
                "org": {"roles": ["rev-team"]},
            }),
        ));
        let cb2 = run_oidc_callback(&mut c2, &st2, "code-rev").await?;
        cb2.status(302);
        // User still has TOTP enrolled from earlier -> redirects to /mfa/verify!
        assert_eq!(cb2.location()?, "/mfa/verify");

        let roles_after: Vec<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT role_id FROM {role_user} WHERE user_id=? ORDER BY role_id"
        )))
        .bind(user_id)
        .fetch_all(&fixture.pool)
        .await?;
        assert!(!roles_after.contains(&engineers.id));
        assert!(roles_after.contains(&reviewers.id));

        let fetched_image_id: i32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT image_id FROM {users_table} WHERE id=?"
        )))
        .bind(user_id)
        .fetch_one(&fixture.pool)
        .await?;
        assert!(fetched_image_id > 0, "valid PNG avatar should be stored");

        let images_table = fixture.table("images");
        let img_type: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT type FROM {images_table} WHERE id=?"
        )))
        .bind(fetched_image_id)
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(img_type, "user");

        // 6c. Disguised SVG avatar & redirect-to-metadata SSRF both fail safely while login succeeds.
        for (sub, email, picture_path) in [
            ("u-svg-avatar", "svg@example.test", "/disguised-svg.png"),
            ("u-redir-avatar", "redir@example.test", "/redirect-internal"),
        ] {
            let mut cx = srv_avatar.client();
            let (stx, nx, _) = start_oidc_login(&mut cx, &idp).await?;
            idp.set_claims(id_token_claims(
                sub,
                &nx,
                json!({
                    "email": email,
                    "name": sub,
                    "picture": format!("http://{avatar_addr}{picture_path}"),
                    "org": {"roles": []},
                }),
            ));
            let cbx = run_oidc_callback(&mut cx, &stx, "code-bad-av").await?;
            cbx.status(302);
            assert_eq!(cbx.location()?, "/");
            let img_id: i32 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT image_id FROM {users_table} WHERE email=?"
            )))
            .bind(email)
            .fetch_one(&fixture.pool)
            .await?;
            assert_eq!(img_id, 0, "bad avatar `{picture_path}` must not be stored");
        }

        avatar_handle.abort();
        Ok(())
    })
    .await
}

// ===========================================================================
// 7. Socialite: all 10 BookStack drivers end-to-end (OAuth 2.0 + Twitter OAuth 1.0a)
// ===========================================================================

#[tokio::test]
async fn socialite_all_ten_drivers_end_to_end() -> Result<()> {
    live(|fixture| async move {
        let social_mock = MockSocialState::new();

        // Ensure public registration is OFF to prove `<P>_AUTO_REGISTER=true` still creates accounts.
        SettingsRepo::new(&fixture.repo)
            .set("registration-enabled", &json!(false))
            .await?;

        let env: Vec<(&str, String)> = vec![
            ("GOOGLE_APP_ID", "google-id".into()),
            ("GOOGLE_APP_SECRET", "google-sec".into()),
            ("GOOGLE_AUTO_REGISTER", "true".into()),
            ("GOOGLE_SELECT_ACCOUNT", "true".into()),
            ("GITHUB_APP_ID", "github-id".into()),
            ("GITHUB_APP_SECRET", "github-sec".into()),
            ("GITHUB_AUTO_REGISTER", "true".into()),
            ("SLACK_APP_ID", "slack-id".into()),
            ("SLACK_APP_SECRET", "slack-sec".into()),
            ("SLACK_AUTO_REGISTER", "true".into()),
            ("FACEBOOK_APP_ID", "facebook-id".into()),
            ("FACEBOOK_APP_SECRET", "facebook-sec".into()),
            ("FACEBOOK_AUTO_REGISTER", "true".into()),
            ("AZURE_APP_ID", "azure-id".into()),
            ("AZURE_APP_SECRET", "azure-sec".into()),
            ("AZURE_TENANT", "contoso-tenant".into()),
            ("AZURE_AUTO_REGISTER", "true".into()),
            ("OKTA_APP_ID", "okta-id".into()),
            ("OKTA_APP_SECRET", "okta-sec".into()),
            ("OKTA_BASE_URL", "https://okta.example.test".into()),
            ("OKTA_AUTO_REGISTER", "true".into()),
            ("GITLAB_APP_ID", "gitlab-id".into()),
            ("GITLAB_APP_SECRET", "gitlab-sec".into()),
            ("GITLAB_BASE_URI", "https://git.example.test".into()),
            ("GITLAB_AUTO_REGISTER", "true".into()),
            ("TWITCH_APP_ID", "twitch-id".into()),
            ("TWITCH_APP_SECRET", "twitch-sec".into()),
            ("TWITCH_AUTO_REGISTER", "true".into()),
            ("DISCORD_APP_ID", "discord-id".into()),
            ("DISCORD_APP_SECRET", "discord-sec".into()),
            ("DISCORD_AUTO_REGISTER", "true".into()),
            ("TWITTER_APP_ID", "twitter-id".into()),
            ("TWITTER_APP_SECRET", "twitter-sec".into()),
            ("TWITTER_AUTO_REGISTER", "true".into()),
        ];

        let srv = Server::start(&fixture, env, None, Some(social_mock.clone())).await?;

        // `/login` renders buttons for all 10 active drivers.
        let mut viewer = srv.client();
        let login_html = viewer.get("/login").await?;
        login_html.status(200);
        let drivers = [
            "google", "github", "slack", "facebook", "azure", "okta", "gitlab", "twitch", "discord",
            "twitter",
        ];
        let login_props =
            crate::inertia_test::parse_props(&login_html.text).ok_or("expected Inertia login props")?;
        for driver in drivers {
            assert!(
                login_props["social_drivers"].get(driver).is_some(),
                "missing login driver prop for {driver}"
            );
        }

        for driver in drivers {
            let mut c = srv.client();
            let start = c.get(&format!("/login/service/{driver}")).await?;
            start.status(302);
            let auth_url = start.location()?.to_owned();
            let params = parse_query_params(&auth_url)?;

            // Driver-specific authorization redirect checks.
            match driver {
                "google" => {
                    assert_eq!(params.get("prompt").map(String::as_str), Some("select_account"));
                    assert_eq!(
                        params.get("code_challenge_method").map(String::as_str),
                        Some("S256")
                    );
                }
                "github" => assert_eq!(params.get("scope").map(String::as_str), Some("user:email")),
                "azure" => assert!(auth_url.contains("/contoso-tenant/oauth2/v2.0/authorize")),
                "okta" => assert!(auth_url.starts_with("https://okta.example.test/")),
                "gitlab" => assert!(auth_url.starts_with("https://git.example.test/")),
                "slack" => assert!(params.get("user_scope").is_some_and(|s| !s.is_empty())),
                "discord" => assert_eq!(params.get("prompt").map(String::as_str), Some("none")),
                "twitter" => assert!(auth_url.starts_with("https://api.twitter.com/oauth/authenticate?")),
                _ => {}
            }

            let callback_url = if driver == "twitter" {
                let oauth_token = params.get("oauth_token").ok_or("missing twitter oauth_token")?;
                format!("/login/service/twitter/callback?oauth_token={oauth_token}&oauth_verifier=tw-verif")
            } else {
                let state = params.get("state").ok_or("missing OAuth2 state")?;
                let q = form_urlencoded::Serializer::new(String::new())
                    .append_pair("state", state)
                    .append_pair("code", "social-code-123")
                    .finish();
                format!("/login/service/{driver}/callback?{q}")
            };

            let cb = c.get(&callback_url).await?;
            cb.status(302);
            assert_eq!(cb.location()?, "/", "driver {driver} auto-register failed");

            let linked = SocialAccountRepo::new(&fixture.repo)
                .find_by_driver_id(driver, &format!("{driver}-uid-1"))
                .await?
                .ok_or_else(|| format!("missing social_accounts row for {driver}"))?;
            assert_eq!(linked.driver, driver);
            assert_eq!(linked.avatar, "");

            // Row 1 repeat login on an unauthenticated browser signs into the linked account.
            let mut c2 = srv.client();
            let start2 = c2.get(&format!("/login/service/{driver}")).await?;
            start2.status(302);
            let params2 = parse_query_params(start2.location()?)?;
            let cb2_url = if driver == "twitter" {
                let tok = params2.get("oauth_token").ok_or("missing twitter token")?;
                format!("/login/service/twitter/callback?oauth_token={tok}&oauth_verifier=tw-verif-2")
            } else {
                let st = params2.get("state").ok_or("missing state")?;
                format!("/login/service/{driver}/callback?state={st}&code=repeat-code")
            };
            let cb2 = c2.get(&cb2_url).await?;
            cb2.status(302);
            assert_eq!(cb2.location()?, "/");
        }

        // Verify provider-specific protocol behaviors were actually exercised.
        for marker in [
            "google:pkce",
            "github:pkce",
            "github:emails",
            "slack:v2-token",
            "facebook:appsecret_proof",
            "azure:tenant",
            "azure:pkce",
            "okta:base_url",
            "okta:pkce",
            "gitlab:base_uri",
            "gitlab:pkce",
            "twitch:client-id",
            "discord:pkce",
            "twitter:oauth1-request-token",
            "twitter:oauth1-access-token",
            "twitter:verify-credentials",
        ] {
            assert!(social_mock.saw(marker), "expected provider behavior `{marker}`");
        }

        Ok(())
    })
    .await
}

// ===========================================================================
// 8. Socialite 5-row matrix, errors, XSS escaping, registration, hardening & UI
// ===========================================================================

#[tokio::test]
async fn socialite_matrix_errors_csrf_escaping_register_hardening_and_ui() -> Result<()> {
    live(|fixture| async move {
        let social_mock = MockSocialState::new();
        let admin = fixture.repo.user_context(1).await?;

        let member = fixture
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Member One",
                    email: "member1@example.test",
                    password: Some("member-pass-123"),
                    role_ids: &[],
                },
            )
            .await?;
        let users_table = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users_table} SET email_confirmed=1 WHERE id=?"
        )))
        .bind(member.id)
        .execute(&fixture.pool)
        .await?;

        let srv = Server::start(
            &fixture,
            vec![
                ("APP_KEY", FIXTURE_KEY.into()),
                ("GOOGLE_APP_ID", "g-id".into()),
                ("GOOGLE_APP_SECRET", "g-sec".into()),
                ("DISCORD_APP_ID", "d-id".into()),
                ("DISCORD_APP_SECRET", "d-sec".into()),
                ("TWITTER_APP_ID", "t-id".into()),
                ("TWITTER_APP_SECRET", "t-sec".into()),
            ],
            None,
            Some(social_mock.clone()),
        )
        .await?;

        // 8a. Driver normalization (`%20Google%20`), unknown -> 404 (`bogus`, `slack-openid`), inactive -> 500 (`github`).
        let mut c = srv.client();
        let norm = c.get("/login/service/%20Google%20").await?;
        norm.status(302);
        assert!(norm.location()?.starts_with("https://accounts.google.com/"));

        for unknown in ["bogus", "slack-openid"] {
            let nf = c.get(&format!("/login/service/{unknown}")).await?;
            nf.status(404);
            assert!(nf.text.contains("not found") || nf.text.contains("Social driver"));
        }
        let inactive = c.get("/login/service/github").await?;
        inactive.status(500);
        assert!(inactive.text.contains("Github"));

        // 8b. Missing `social-callback` session key -> errors.social_no_action_defined.
        let mut fresh = srv.client();
        let no_action = fresh.get("/login/service/google/callback?state=x&code=y").await?;
        no_action.status(302);
        assert_eq!(no_action.location()?, "/login");
        let no_action_page = fresh.get("/login").await?;
        assert!(no_action_page.text.contains("No action") || no_action_page.text.contains("action"));

        // 8c. Provider error + HTML-escaped error_description (NO raw `<script>`).
        let mut err_client = srv.client();
        err_client.get("/login/service/google").await?.status(302);
        let q = form_urlencoded::Serializer::new(String::new())
            .append_pair("error", "access_denied")
            .append_pair("error_description", "<script>alert(1)</script>")
            .finish();
        let bad = err_client
            .get(&format!("/login/service/google/callback?{q}"))
            .await?;
        bad.status(302);
        assert_eq!(bad.location()?, "/login");
        let err_html = err_client.get("/login").await?;
        assert!(!err_html.text.contains("<script>alert(1)</script>"));
        let err_props =
            crate::inertia_test::parse_props(&err_html.text).ok_or("expected Inertia login props")?;
        assert!(
            err_props["flash"]["error"]
                .as_str()
                .is_some_and(|m| m.contains("<script>alert(1)</script>")),
            "expected flash error prop containing provider description"
        );

        // 8d. OAuth 2.0 state mismatch / replay, wrong driver callback, and Twitter OAuth 1.0a token replay.
        let mut csrf_c = srv.client();
        let start_g = csrf_c.get("/login/service/google").await?;
        let st_g = parse_query_params(start_g.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let wrong_drv = csrf_c
            .get(&format!("/login/service/discord/callback?state={st_g}&code=x"))
            .await?;
        wrong_drv.status(302);
        assert_eq!(wrong_drv.location()?, "/login");
        // Session action was consumed once; replaying even on google must fail.
        let replay_g = csrf_c
            .get(&format!("/login/service/google/callback?state={st_g}&code=x"))
            .await?;
        replay_g.status(302);
        assert_eq!(replay_g.location()?, "/login");

        let mut tw_c = srv.client();
        let start_tw = tw_c.get("/login/service/twitter").await?;
        let tw_tok = parse_query_params(start_tw.location()?)?
            .get("oauth_token")
            .cloned()
            .ok_or("missing twitter token")?;
        let tw_bad = tw_c
            .get("/login/service/twitter/callback?oauth_token=wrong-token&oauth_verifier=v")
            .await?;
        tw_bad.status(302);
        assert_eq!(tw_bad.location()?, "/login");
        // Temporary request token was consumed once on the failed callback; replay must fail.
        let tw_replay = tw_c
            .get(&format!(
                "/login/service/twitter/callback?oauth_token={tw_tok}&oauth_verifier=v"
            ))
            .await?;
        tw_replay.status(302);
        assert_eq!(tw_replay.location()?, "/login");

        // 8e. 5-row login callback matrix + UI views + detach CSRF.
        let mut admin_c = srv.client();
        admin_c.login_standard(ADMIN_EMAIL, ADMIN_PASS).await?.status(302);

        // Before linking: `/my-account/auth` exposes google in active_social_drivers and not in connected_social.
        let acct_before = admin_c.get("/my-account/auth").await?;
        acct_before.status(200);
        let before_props = crate::inertia_test::parse_props(&acct_before.text)
            .ok_or("expected Inertia Account/Auth props")?;
        assert!(before_props["active_social_drivers"].get("google").is_some());
        assert!(
            !before_props["social_accounts"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "google"))
        );

        // Row 2: Signed-in + unlinked -> attaches with avatar="" and redirects `/my-account/auth#social_accounts` (underscore).
        let start_attach = admin_c.get("/login/service/google").await?;
        let st_attach = parse_query_params(start_attach.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let attached = admin_c
            .get(&format!(
                "/login/service/google/callback?state={st_attach}&code=ok"
            ))
            .await?;
        attached.status(302);
        assert_eq!(attached.location()?, "/my-account/auth#social_accounts");

        // UI after linking: `/my-account/auth` and `/settings/users/1` list google as connected.
        let acct_after = admin_c.get("/my-account/auth").await?;
        acct_after.status(200);
        let after_props = crate::inertia_test::parse_props(&acct_after.text)
            .ok_or("expected Inertia Account/Auth props")?;
        assert!(
            after_props["social_accounts"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "google"))
        );
        let edit_user = admin_c.get("/settings/users/1").await?;
        edit_user.status(200);
        let edit_props =
            crate::inertia_test::parse_props(&edit_user.text).ok_or("expected Inertia UserForm props")?;
        assert!(
            edit_props["user"]["social_accounts"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "google"))
        );

        // Row 3: Signed-in + already linked to THIS user -> errors.social_account_existing -> `#social_accounts`.
        let start_r3 = admin_c.get("/login/service/google").await?;
        let st_r3 = parse_query_params(start_r3.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r3 = admin_c
            .get(&format!("/login/service/google/callback?state={st_r3}&code=ok"))
            .await?;
        r3.status(302);
        assert_eq!(r3.location()?, "/my-account/auth#social_accounts");
        let r3_page = admin_c.get("/my-account/auth").await?;
        assert!(
            r3_page.text.contains("already attached to your profile")
                || r3_page.text.contains("already attached")
        );

        // Row 4: Signed-in as Member One + linked to Admin -> errors.social_account_already_used_existing -> `#social_accounts`.
        let mut mem_c = srv.client();
        mem_c
            .login_standard("member1@example.test", "member-pass-123")
            .await?
            .status(302);
        let start_r4 = mem_c.get("/login/service/google").await?;
        let st_r4 = parse_query_params(start_r4.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r4 = mem_c
            .get(&format!("/login/service/google/callback?state={st_r4}&code=ok"))
            .await?;
        r4.status(302);
        assert_eq!(r4.location()?, "/my-account/auth#social_accounts");
        let r4_page = mem_c.get("/my-account/auth").await?;
        assert!(r4_page.text.contains("already attached to another") || r4_page.text.contains("already"));

        // Row 1 + MFA enforcement: enroll TOTP on Member One & link discord -> social login stops at `/mfa/verify`.
        let app_key = oxshelf_core::config::AppKey::parse(FIXTURE_KEY)?;
        let secret = Google2Fa::new().generate_secret_key(32)?;
        MfaValueRepo::new(&fixture.repo)
            .upsert_totp(Some(&app_key), member.id, &secret, None)
            .await?;
        SocialAccountRepo::new(&fixture.repo)
            .attach(&admin, member.id, "discord", "discord-uid-1")
            .await?;
        let mut mfa_guest = srv.client();
        let start_mfa = mfa_guest.get("/login/service/discord").await?;
        let st_mfa = parse_query_params(start_mfa.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let mfa_cb = mfa_guest
            .get(&format!("/login/service/discord/callback?state={st_mfa}&code=ok"))
            .await?;
        mfa_cb.status(302);
        assert_eq!(mfa_cb.location()?, "/mfa/verify");

        // Detach: CSRF required (419 without token), unauthenticated redirects to /login,
        // valid POST detaches row and redirects to `/my-account/auth#social-accounts` (hyphen!).
        let no_csrf = admin_c.post_form("/login/service/google/detach", &[]).await?;
        no_csrf.status(419);
        let detach_csrf = acct_after.token()?.to_owned();
        let detached = admin_c
            .post_form("/login/service/google/detach", &[("_token", &detach_csrf)])
            .await?;
        detached.status(302);
        assert_eq!(detached.location()?, "/my-account/auth#social-accounts");
        assert!(
            SocialAccountRepo::new(&fixture.repo)
                .find_by_driver_id("google", "google-uid-1")
                .await?
                .is_none()
        );

        // Unauthenticated POST /login/service/google/detach with a valid guest CSRF redirects to /login.
        let mut unauth_detach = srv.client();
        let guest_login = unauth_detach.get("/login").await?;
        let guest_csrf = guest_login.token()?.to_owned();
        let unauth_resp = unauth_detach
            .post_form("/login/service/google/detach", &[("_token", &guest_csrf)])
            .await?;
        unauth_resp.status(302);
        assert_eq!(unauth_resp.location()?, "/login");

        // Row 5a & 5b: Guest + unlinked + auto_register=false with registration-enabled ON vs OFF.
        SettingsRepo::new(&fixture.repo)
            .set("registration-enabled", &json!(true))
            .await?;
        let mut r5a_c = srv.client();
        let st5a = parse_query_params(r5a_c.get("/login/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        r5a_c
            .get(&format!("/login/service/google/callback?state={st5a}&code=ok"))
            .await?
            .status(302);
        let r5a_page = r5a_c.get("/login").await?;
        assert!(r5a_page.text.contains("not linked to any users"));
        assert!(r5a_page.text.contains("register an account"));

        SettingsRepo::new(&fixture.repo)
            .set("registration-enabled", &json!(false))
            .await?;
        let mut r5b_c = srv.client();
        let st5b = parse_query_params(r5b_c.get("/login/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        r5b_c
            .get(&format!("/login/service/google/callback?state={st5b}&code=ok"))
            .await?
            .status(302);
        let r5b_page = r5b_c.get("/login").await?;
        assert!(r5b_page.text.contains("not linked to any users"));
        assert!(!r5b_page.text.contains("register an account"));

        // 8f. `GET /register/service/{driver}`: blocked when registration disabled, works when enabled,
        // falls back empty name to email local part, rejects existing email (NO email auto-linking) & used driver_id.
        let reg_blocked = srv.client().get("/register/service/google").await?;
        reg_blocked.status(302);
        assert_eq!(reg_blocked.location()?, "/login");

        SettingsRepo::new(&fixture.repo)
            .set("registration-enabled", &json!(true))
            .await?;
        let reg_view = srv.client().get("/register").await?;
        reg_view.status(200);
        let reg_props =
            crate::inertia_test::parse_props(&reg_view.text).ok_or("expected Inertia Auth/Register props")?;
        assert!(reg_props["social_drivers"]["google"].is_string());

        // Empty name falls back to local part `noname`.
        social_mock.set_profile(
            "google",
            MockSocialProfile {
                id: "g-reg-1".into(),
                name: Some(String::new()),
                email: Some("noname@reg.example.test".into()),
                email_verified: Some(true),
            },
        );
        let mut reg_c = srv.client();
        let st_reg = parse_query_params(reg_c.get("/register/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let reg_done = reg_c
            .get(&format!("/login/service/google/callback?state={st_reg}&code=ok"))
            .await?;
        reg_done.status(302);
        assert_eq!(reg_done.location()?, "/");
        let reg_name: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT name FROM {users_table} WHERE email=?"
        )))
        .bind("noname@reg.example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(reg_name, "noname");

        // Existing email collision on register -> error_user_exists_different_creds (NO email auto-linking).
        social_mock.set_profile(
            "google",
            MockSocialProfile {
                id: "g-reg-collide".into(),
                name: Some("Impostor".into()),
                email: Some("member1@example.test".into()),
                email_verified: Some(true),
            },
        );
        let mut col_c = srv.client();
        let st_col = parse_query_params(col_c.get("/register/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let col_resp = col_c
            .get(&format!("/login/service/google/callback?state={st_col}&code=ok"))
            .await?;
        col_resp.status(302);
        assert_eq!(col_resp.location()?, "/login");
        assert!(
            SocialAccountRepo::new(&fixture.repo)
                .find_by_driver_id("google", "g-reg-collide")
                .await?
                .is_none()
        );

        // 8g. Hardening (ADR 0009 §6 / T23):
        // - `<P>_AUTO_CONFIRM_EMAIL=true` confirms ONLY when `email_verified == Some(true)`
        // - `registration-restrict` auto-registration ALSO requires `email_verified == Some(true)`.
        let hardened_srv = Server::start(
            &fixture,
            vec![
                ("GOOGLE_APP_ID", "g-id".into()),
                ("GOOGLE_APP_SECRET", "g-sec".into()),
                ("GOOGLE_AUTO_REGISTER", "true".into()),
                ("GOOGLE_AUTO_CONFIRM_EMAIL", "true".into()),
                ("GITHUB_APP_ID", "gh-id".into()),
                ("GITHUB_APP_SECRET", "gh-sec".into()),
                ("GITHUB_AUTO_REGISTER", "true".into()),
                ("GITHUB_AUTO_CONFIRM_EMAIL", "true".into()),
            ],
            None,
            Some(social_mock.clone()),
        )
        .await?;

        SettingsRepo::new(&fixture.repo)
            .set("registration-confirmation", &json!(true))
            .await?;
        SettingsRepo::new(&fixture.repo)
            .set("registration-restrict", &json!(""))
            .await?;

        // Google email_verified=true -> email_confirmed=1, signed in directly!
        social_mock.set_profile(
            "google",
            MockSocialProfile {
                id: "g-ver-true".into(),
                name: Some("Verified Google".into()),
                email: Some("gtrue@confirm.test".into()),
                email_verified: Some(true),
            },
        );
        let mut hv1 = hardened_srv.client();
        let st_hv1 = parse_query_params(hv1.get("/login/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r_hv1 = hv1
            .get(&format!("/login/service/google/callback?state={st_hv1}&code=ok"))
            .await?;
        r_hv1.status(302);
        assert_eq!(r_hv1.location()?, "/");
        let confirmed1: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT email_confirmed FROM {users_table} WHERE email=?"
        )))
        .bind("gtrue@confirm.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert!(confirmed1);

        // Google email_verified=false -> email_confirmed=0, redirected to /register/confirm!
        social_mock.set_profile(
            "google",
            MockSocialProfile {
                id: "g-ver-false".into(),
                name: Some("Unverified Google".into()),
                email: Some("gfalse@confirm.test".into()),
                email_verified: Some(false),
            },
        );
        let mut hv2 = hardened_srv.client();
        let st_hv2 = parse_query_params(hv2.get("/login/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r_hv2 = hv2
            .get(&format!("/login/service/google/callback?state={st_hv2}&code=ok"))
            .await?;
        r_hv2.status(302);
        assert_eq!(r_hv2.location()?, "/register/confirm");
        let confirmed2: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT email_confirmed FROM {users_table} WHERE email=?"
        )))
        .bind("gfalse@confirm.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert!(!confirmed2);

        // GitHub (`email_verified == None`) -> even with GITHUB_AUTO_CONFIRM_EMAIL=true, NOT auto-confirmed!
        social_mock.set_profile(
            "github",
            MockSocialProfile {
                id: "gh-none-ver".into(),
                name: Some("GitHub User".into()),
                email: Some("ghnone@confirm.test".into()),
                email_verified: None,
            },
        );
        let mut hv3 = hardened_srv.client();
        let st_hv3 = parse_query_params(hv3.get("/login/service/github").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r_hv3 = hv3
            .get(&format!("/login/service/github/callback?state={st_hv3}&code=ok"))
            .await?;
        r_hv3.status(302);
        assert_eq!(r_hv3.location()?, "/register/confirm");
        let confirmed3: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT email_confirmed FROM {users_table} WHERE email=?"
        )))
        .bind("ghnone@confirm.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert!(!confirmed3);

        // `registration-restrict = "allowed.test"` blocks auto-register unless provider reports verified email.
        SettingsRepo::new(&fixture.repo)
            .set("registration-restrict", &json!("allowed.test"))
            .await?;

        // Unverified Google on allowlisted domain -> REJECTED without creating user.
        social_mock.set_profile(
            "google",
            MockSocialProfile {
                id: "g-restrict-unver".into(),
                name: Some("Unver Restrict".into()),
                email: Some("unver@allowed.test".into()),
                email_verified: Some(false),
            },
        );
        let mut hr1 = hardened_srv.client();
        let st_hr1 = parse_query_params(hr1.get("/login/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r_hr1 = hr1
            .get(&format!("/login/service/google/callback?state={st_hr1}&code=ok"))
            .await?;
        r_hr1.status(302);
        assert_eq!(r_hr1.location()?, "/login");
        let exists_hr1: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {users_table} WHERE email=?)"
        )))
        .bind("unver@allowed.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert!(!exists_hr1);

        // GitHub (`email_verified == None`) on allowlisted domain -> REJECTED without creating user.
        social_mock.set_profile(
            "github",
            MockSocialProfile {
                id: "gh-restrict-none".into(),
                name: Some("GitHub Restrict".into()),
                email: Some("ghunver@allowed.test".into()),
                email_verified: None,
            },
        );
        let mut hr2 = hardened_srv.client();
        let st_hr2 = parse_query_params(hr2.get("/login/service/github").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r_hr2 = hr2
            .get(&format!("/login/service/github/callback?state={st_hr2}&code=ok"))
            .await?;
        r_hr2.status(302);
        assert_eq!(r_hr2.location()?, "/login");
        let exists_hr2: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {users_table} WHERE email=?)"
        )))
        .bind("ghunver@allowed.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert!(!exists_hr2);

        // Verified Google on allowlisted domain -> ALLOWED!
        social_mock.set_profile(
            "google",
            MockSocialProfile {
                id: "g-restrict-ver".into(),
                name: Some("Verified Restrict".into()),
                email: Some("ver@allowed.test".into()),
                email_verified: Some(true),
            },
        );
        let mut hr3 = hardened_srv.client();
        let st_hr3 = parse_query_params(hr3.get("/login/service/google").await?.location()?)?
            .get("state")
            .cloned()
            .ok_or("missing state")?;
        let r_hr3 = hr3
            .get(&format!("/login/service/google/callback?state={st_hr3}&code=ok"))
            .await?;
        r_hr3.status(302);
        assert_eq!(r_hr3.location()?, "/");

        Ok(())
    })
    .await
}

#[path = "github_org_http.rs"]
mod github_org_http;
