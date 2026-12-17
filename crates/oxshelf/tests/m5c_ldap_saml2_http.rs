//! End-to-end HTTP integration tests for OxShelf M5c (LDAP + SAML2, recursive groups,
//! thumbnails, encrypted ACS handoff, atomic replay cache, XSW/XXE/claim rejections,
//! SP & IdP-initiated SLO over raw query string, `SAML2_AUTOLOAD_METADATA` SSRF guard,
//! debug dumps, `GroupSyncService`, MFA handoff, `AUTH_AUTO_INITIATE`, and UI views)
//! against live MariaDB/MySQL.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laravel_rust_google2fa_core::Google2Fa;
use laravel_rust_image::Image;
use laravel_rust_ldap_core::{LdapEntry, LdapTransport, MockTransport};
use laravel_rust_saml2_core::{
    ALG_RSA_SHA256, BINDING_HTTP_REDIRECT, CM_BEARER, DigestAlgorithm, NAMEID_EMAIL_ADDRESS, NS_MD, NS_SAML,
    NS_SAMLP, STATUS_SUCCESS, SignatureAlgorithm, SigningKey, X509Certificate, build_redirect_url,
    decode_redirect_payload, encode_redirect_payload, format_saml_timestamp, parse_and_verify_redirect_query,
    rfc3986_encode, sign_enveloped_xml,
};
use oxshelf::{Services, WebApp, startup_dump_warnings, web_router};
use oxshelf_cache::{CacheStore, FileCache, FileSessions};
use oxshelf_core::{
    access::{
        mfa::MfaValueRepo,
        saml2::{Saml2MetadataFetcher, Saml2MetadataFuture, saml2_acs_cache_key},
    },
    activity::ActivityType,
    config::OxShelfConfig,
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tokio::net::TcpListener;
use tower::ServiceExt;
use url::{Url, form_urlencoded};

const ADMIN_EMAIL: &str = "admin@example.invalid";
const ADMIN_PASS: &str = "testing-password";
const FIXTURE_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const APP_URL: &str = "https://wiki.example.test";
const SP_ENTITY_ID: &str = "https://wiki.example.test/saml2/metadata";
const SP_ACS_URL: &str = "https://wiki.example.test/saml2/acs";
const SP_SLS_URL: &str = "https://wiki.example.test/saml2/sls";
const IDP_ENTITY_ID: &str = "https://idp.example.test/metadata";
const IDP_SSO_URL: &str = "https://idp.example.test/sso";
const IDP_SLO_URL: &str = "https://idp.example.test/slo";

// Throwaway RSA-2048 X.509 test keypairs (tests only; never used in production).
const IDP_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQDLqkZfcWLmzViC\nOh60yFAX1BvXvufiMh9k6TTVCmp0RAiqIvvszuC4mavdkGPkjcCwOIAsAEOimeHe\nIibE9QGkodgKBXXzVyxXq2vmMJww36E6+lPKHycNM/95X2ui5RYJhxBKTERPBtn8\nEyRwq17oH1eeU4JR1sIr+tToWbZLi+Mm1xdT19YKLCTU/JBDDJ1AAvyTl8G2BTxV\nMkrkeBw2QyHS/oW0pxxq7n9rswspQZcC8AUXgiVYKOzsYipwK02Ya3FFYAuNisZJ\n95KrTLdlJD9Z5UaVmo0OIYU+AIX0nEvuGf+zbGEwaaUMtDd2eyMoMo59vIYrhzHu\nVGhFN68LAgMBAAECggEAUXSvQ7ICR+Q+L4uWR2DMY9NiNWY1sQqx8raw+jn5vLmP\nK5jlYF+Xkk1n5yw+P6WQOQrH/JE4e9qG80R+dAy31QQj91IazDID2qaFd6Hefk+a\n2Q9QnsjZ4hZ3abBHyPVN3I6n7cdWFLNdUMvJKcTopvcOIJUuzJOTwmpGaA2lcs3v\nmWP/9XxdWVd4+ZLCvBF6EpPZCBOsVvreOkpoA+7CURtB1ZuaNU6PJA+JmU0eLNNN\nr8riYeC1KoJIPtv31e2ZaaH9lqqiS61Xbcm1dalU+5w7bQWN4FuA9rr68JQ3blRP\ngL7A57NSltt+4Lil3ZDGhshsBju6psAxk5nn7J7yvQKBgQDyTwEyXUtlhdVpQrMc\nxaGZ3peGnGhONjsx8nNXdoVjxYZiCGHmDmcjWL9jJnd5kFzCd2nlil8zd1p0MIHW\n5JKkdA/8GSYYhkuJ/7tJZQMRZ53AUFKfAfmxBn+EAGJ4WgE1vsSsRaOet7NFSpGA\nhKBOwNbY9iGYoKNT/OJT0fkMlwKBgQDXLErJ5lFrwjAuMCsVXC4LDUBGuEkob4fP\nfa5g8fPF2LQCMRRvAJlc+7bHNrodvYErsUCDpJDiIdGxMF8XZecBgkecDq9Ock7s\nuCiOGM+hrIwqW4pGmBpJKmNhCq64TRNJgiXHtPE0pH7m2WtPSKKvVWmUZ4dixwK0\n/4yF4qPbrQKBgQC6kYRNYDI2eEbq5lV9GNql3BL1raZOWklX2uNee76XJLak8ulW\nNs7JE4NBd5PUgQg7H7Dk8Zb9zK9T+Slv6czTXR4VsNN5XKX7GnH9QA6NrydytSX4\nko/L80HpxFYNbtexpzJNps0l3zHkb1b7CqNYH/kNUu5pU36Oo48slOba/wKBgQCG\nzYblSlfELNpGdYLoVOG7pseYBqg+nvD0uwZeUfapAoRzww/MIxHxwPjXgZ/ENg8Q\nsnF6h8UFBq76VRWd8QdyWI5IZKLLgK2VfCJcM4sQ/KqrdsIATBZbtCSijTC84fyt\nVs4YeXGLy2p9ccTa3OSe9+G3Scz1wzwc7OS6lCyX2QKBgQClzcAkNUBwHphcleTV\nJzvQCdJEik5GVVXnbaPkW8gBFMJswy5LpIPvNAnhpybCEqYW6I0unNNxBKV/J16S\njDsYEAAaJ85HMHrpQ6IEAahkiZp9Cum9P6TsROMl3v6oiOhuSQ4QM+dDNHngBZJr\n6oqHYMW3xy1Tap50RWlO8zHhZw==\n-----END PRIVATE KEY-----";

const IDP_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIDFzCCAf+gAwIBAgIUAUkCA73ShH/qhaFWHBrPlQfE3T4wDQYJKoZIhvcNAQEL\nBQAwGzEZMBcGA1UEAwwQSURQLmV4YW1wbGUudGVzdDAeFw0yNjEyMDcyMTIzNDda\nFw0zNjEyMDQyMTIzNDdaMBsxGTAXBgNVBAMMEElEUC5leGFtcGxlLnRlc3QwggEi\nMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQDLqkZfcWLmzViCOh60yFAX1BvX\nvufiMh9k6TTVCmp0RAiqIvvszuC4mavdkGPkjcCwOIAsAEOimeHeIibE9QGkodgK\nBXXzVyxXq2vmMJww36E6+lPKHycNM/95X2ui5RYJhxBKTERPBtn8EyRwq17oH1ee\nU4JR1sIr+tToWbZLi+Mm1xdT19YKLCTU/JBDDJ1AAvyTl8G2BTxVMkrkeBw2QyHS\n/oW0pxxq7n9rswspQZcC8AUXgiVYKOzsYipwK02Ya3FFYAuNisZJ95KrTLdlJD9Z\n5UaVmo0OIYU+AIX0nEvuGf+zbGEwaaUMtDd2eyMoMo59vIYrhzHuVGhFN68LAgMB\nAAGjUzBRMB0GA1UdDgQWBBSRT9UcbvKiQqGyuY0er/6z2dlz2DAfBgNVHSMEGDAW\ngBSRT9UcbvKiQqGyuY0er/6z2dlz2DAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3\nDQEBCwUAA4IBAQAmkMNJPtVacUAttScb0yQsG1ZTyBcB7/xSrjVYOLL/UC4IVhRS\nDRCOae/Sj0V8+ZpL04yndFo6FG/mK8VQbf0XaJW5sW/53beTqOwABjl2J+JHhjy5\nvKYEiZzjH2s+GlruNviWxW/YfxAteAEdPeWqTObfjxEOsMclj6opolKsvfNEHAE7\nq5QMAH7SFqap1uzbQbRiTkIvQoF8UF0hWhRxRXZ+jnwpTv2cL7MWQ9Gek1sHQzlU\n1MBUWf5YFEunlSg7jRTfFfpchNRzkIQ/27WtFBp2Xe1VM9xb0Ws7RLVZqx/HiffS\nohx29C+0yHm0pi5tsiFWHAyLseSZuqNRsjdJ\n-----END CERTIFICATE-----";

const SP_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQCdRyChO7GH82iJ\nN5N5MxqoyuuLhm6jjKg4psW6/VPAG2Mv+nS3OtXgNXrfRZ7FNSGN+CA2z3BsKUTd\newInYa6oKNePUr+bmmg/6Mt9aZIzqhn2KYjp7AzJ6zmxhxP9cWeCkkWPsQpG0U5c\nHpAPKFyXH+pfDnFn7MbktEdUrOYcaNucmU6eVWTCKpHnzUKAe1KkfDqFyU3+vM1K\nqUWsM80HX1kpr1TQTxQeHxQHrwSsR8gLo9pxlvusjRi4GxzkYzqoVfnuvORIy6GQ\nQtoBW7uyvZCW6KfxOa7gFmTexiI1OZ0kELJ/bfIY8rB93cjavUWiaVZ/jisjWiXO\namZDB2EZAgMBAAECggEAFDxChnwXq1Y17PGpl75rf6wcAieZtJE0U5Whex182Qqt\nCE9BFRIM0nwPAwsCEn1zg8CY5HRsEn58zcI11LtMrXYTxezvmiWTpCVfiRM8LEmG\nbZWKeA5W1uPc2Gp4t/MPTk1jhclReSsU2eVUw559yzPgA7rn/GcKcAKB6vMT6DOh\nsLG/ex7xUuXhc14SHXD3SqHYRxu4jXWzyriI/7wbgv7DRwjIoIPLREBonHylddix\nOFMyV6ND25x5kTnkLvviLUlk5GRGeif75L8v5Xbb0EtIIJtcJOEqPmo7A3niURqz\ngB7clOolv6wrwK982LdszwSVZTeW2P0RCx2NIpDBwQKBgQDcgnX19N53tqLvVG7l\nhiZGk1KyQLAx42kK5d74huymEYyTpm25zHIBE8viiKgl5ZIx9Qpe3qQipKT8oR5X\n1Ct9pVK1nX6Z2aJ//zzDqwmPAF6xpD1N9+1jozSh75mcZTUeNj+CUZ8Jrmptzs5m\nr54GsMVdJCSF2zxucw0iIsLm+wKBgQC2l1ypZQTg2E4urpYPZCLeiddZXUPeIqqs\nhXLABYxGj/xbcG5Od5XLY1oW34j/PzxqVpY+hiX9f2VH4PZKYVbK0hWo8EwMTbB6\nE1vtZDQEpYZyvxJu2sa78ujDAP+n9/Ds3q/FMfnRSXEVHfW2cW3FyrydP9C/fuOa\n7xSi2Oxr+wKBgH0ZFkrfDIbl+jHEuNVF8dkAI141DMCAv0sLdh+QjBj6w8HQHVfX\nAKZT0MtHs/0r7HCjD6sarAtrVJ5t2YUCPVoevHmETBqEOYhcCOEI23dhQleNUao2\nCVsJcAaeo4ryb9wf8o/ANnWLmZ2KQdZHs2MgThe1NXMrGXGfm8fN6LyZAoGAOVcd\nVWERAB9NpiFTpK+4t5QoGbtNReQzHwyldaIIZFxxTrHnIiMx2nZv40D9v9K3AVoB\nws7T/WDViJYgIkmhPP5uqOgVqcN4CU4tD0bpgxAMQdq5SjDQOlPVPvAAWVpmwaxJ\nHK9OGahrp8sJz+qdI4FAbE2PG6QYjB5Kp71huaMCgYA57FtYxYHPZEBZAonBf/sS\nUIr40A8DYJopxtn9Zi51dZgJV8WmF4cR53/rJj7au2hZ5tooVRvUzPXY4kWd+m6v\nrSWw4sLtaRsumbr5IGewyFJmheeLzUO5MctEjY35R+bY+kEi4VbR74K/H/3KHmJ4\nVtpY7gSUNnFBWQwpj1wg8w==\n-----END PRIVATE KEY-----";

const SP_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIDFTCCAf2gAwIBAgIUKyf1oGABYZMdq/Qo+OTU+vj9/YwwDQYJKoZIhvcNAQEL\nBQAwGjEYMBYGA1UEAwwPU1AuZXhhbXBsZS50ZXN0MB4XDTI2MTIwNzIxMjM0N1oX\nDTM2MTIwNDIxMjM0N1owGjEYMBYGA1UEAwwPU1AuZXhhbXBsZS50ZXN0MIIBIjAN\nBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAnUcgoTuxh/NoiTeTeTMaqMrri4Zu\no4yoOKbFuv1TwBtjL/p0tzrV4DV630WexTUhjfggNs9wbClE3XsCJ2GuqCjXj1K/\nm5poP+jLfWmSM6oZ9imI6ewMyes5sYcT/XFngpJFj7EKRtFOXB6QDyhclx/qXw5x\nZ+zG5LRHVKzmHGjbnJlOnlVkwiqR581CgHtSpHw6hclN/rzNSqlFrDPNB19ZKa9U\n0E8UHh8UB68ErEfIC6PacZb7rI0YuBsc5GM6qFX57rzkSMuhkELaAVu7sr2Qluin\n8Tmu4BZk3sYiNTmdJBCyf23yGPKwfd3I2r1FomlWf44rI1olzmpmQwdhGQIDAQAB\no1MwUTAdBgNVHQ4EFgQUYyxZAFNbGjUrIaHcSNOvX5bdr14wHwYDVR0jBBgwFoAU\nYyxZAFNbGjUrIaHcSNOvX5bdr14wDwYDVR0TAQH/BAUwAwEB/zANBgkqhkiG9w0B\nAQsFAAOCAQEABjO1ag5jEcabGUw1+T3mzbOkKdUI8DR9cLt76m7u9uglQwWhRu/y\nRNGcgbBsApsuZujn5tC1dhWQq/sCJ0ZcE/PlV/iVdEW1bi69V5EjZGpJh7RrUfnq\nNnh+gfwe2ElLQnv+dxUsLkb+KHolm3S5QNp989RQsECxT2FUopDGHUCvb0sh0aQr\nFprFT7bHbyqsloDqNthXp14fT6t7e0c0YnZQd0wmXTWDiVWt1noQmKPCWOmP5jXA\nTA6S3NUu/Y0WtxZAexnNqkKfDk2L9TtVTbnAqYs2kvrIPSMy/xdi8snF81hfEXV5\nXThjkOEvy5N6+B/XE+ulxjULgR54m9CVvA==\n-----END CERTIFICATE-----";

const ATTACKER_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCIgLd8Df7TTY3N\nHBgfueTMNcCRJp0TEmkVutWNXCIs/+SRhgm4wvNLEcqgFjm8ZQWXEPrXHfq4SMbf\nF8c0YvlpfIjAgrCwh7QvKf4BI9U4nLIns1EvvpGUzL7MWFCncdcGbf/PPbzlP0nf\n7W4C+bje0Sm6SICscWe4FqyjKRJ31kFhVyqo6xJhNIw4psUrkdbSomwMAFOzryOZ\noWLEc/OOyYh6GkIy3/E6kARH9Mqu+QUv9pSJBNx039TxcIaoFC8Suf9QPUcV4kus\nzk8hpS1Z75MpQ6vODcALOfjF7yYO/FOBt3W2Ip0IKsirFuNNM6Lg7H0LCvYMaCCY\ng9a/m2PNAgMBAAECggEAGV4ue1AQiQ1zKmirtQ2zjx34NSGDdH1p6R9pO5WhRlKi\nFEdgPCWC2HMsgHbQ8QmnMc12iI7qPuBLkT9Who5UQr3hnkFLe+skWdWIfoa9xAEe\n/NDO6DwWyxwH42sQRiYaa3f63/Vdyw7peEOkO8pUCJi/k/6QZzvGJkiUedgSthFm\nZpRaOUCpD/mBhnRtV89zSiiuoDAm+pMw/QgQSXLv+GrRvxw/66uJPDvmCY8/MZbB\nTEelxecJjj1zjEgJBS+tbslY91aAflYbdL7LVrIlcDiwJWfPBjYryRgcYsc5Ydsk\nLmY10NDYytRcUH8m2EeO4mJ++xzd91wXNhsfZQMAgQKBgQC77yuBzNDTvLNUKPcG\nWIgaFz66HIsSdiERcLzpEWikB3Hy/xcoSRlEWra3lHIxkMT5Sz4VZUPz4DZzElBg\n8D7SKg4DLIRlqFClMc2UWshUCHF6IXVg+VJhiza1f92hZK8edmgaFCS2BaLSV2VA\nFearFeP5hU05wDmmqMR9W+Q9jQKBgQC58PDdAWneR0t+n2TWlM4q4R52l1dB4HKz\n9W/jIUtTU13i2kfNCcSN6xoFjZNVmR+AufV1/tEYDn9pdwxyPkxBBHwGYeLmpON9\n6sQGcfUB4ItylGRQ/TXTUVJF+hqNkKhzF1h5w0r5/HwlhHVhL78ThKzHjEKdkttC\nygsBvN6PQQKBgQCId2rrTTPSnPLHSRvfcsgZ0glNkc528GqgxHGY+Hg4q+NVpWBG\nc5YyaYDGm7e0QECYGcgSNz95xrUjKAhP7ARiDgGw0lGtk+RDoH98m9NeGed03Pjk\nGwd0J2fpsdjZCkiTYT3Euh3SQxNxk97FA2JFl5a8qMxkBC6Y03Ii6Wg6PQKBgF8H\narIoxMibO1QtdkXMq0ly4DTPyAKdCUI7z8EPBQZC9xq3YDbEJTY6z4PDBWeb6GPL\npk11u7tFvYxTEYNZn3MjLZe9c09ZOgLiduisWQFqlxoqCNLzdgzX5OpqliN/qPeZ\nGNiyHKGCjphGCA9xbYA2MG+TmYAazABobhOnST+BAoGAUVnOKPFIsnZ2UQ8bQbeb\nTV+UyU7LbgjnyoXH2m61hlyNUUvfplqZj9vVHA1nNpdJzGrBA+LwrZ4El8ySdy+K\no445xG5ABgKU5PCb9l9t/lrDg9KV7EEAik7RX0WdgJG0VuzpeBNTs9GhS69ZDW37\nD5lDyfWeraNbaxOmfqHPnY4=\n-----END PRIVATE KEY-----";

const ATTACKER_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIDITCCAgmgAwIBAgIUI3h/nNGv4XLChDNtGQnpv67xOXUwDQYJKoZIhvcNAQEL\nBQAwIDEeMBwGA1UEAwwVQVRUQUNLRVIuZXhhbXBsZS50ZXN0MB4XDTI2MTIwNzIx\nMjM0N1oXDTM2MTIwNDIxMjM0N1owIDEeMBwGA1UEAwwVQVRUQUNLRVIuZXhhbXBs\nZS50ZXN0MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAiIC3fA3+002N\nzRwYH7nkzDXAkSadExJpFbrVjVwiLP/kkYYJuMLzSxHKoBY5vGUFlxD61x36uEjG\n3xfHNGL5aXyIwIKwsIe0Lyn+ASPVOJyyJ7NRL76RlMy+zFhQp3HXBm3/zz285T9J\n3+1uAvm43tEpukiArHFnuBasoykSd9ZBYVcqqOsSYTSMOKbFK5HW0qJsDABTs68j\nmaFixHPzjsmIehpCMt/xOpAER/TKrvkFL/aUiQTcdN/U8XCGqBQvErn/UD1HFeJL\nrM5PIaUtWe+TKUOrzg3ACzn4xe8mDvxTgbd1tiKdCCrIqxbjTTOi4Ox9Cwr2DGgg\nmIPWv5tjzQIDAQABo1MwUTAdBgNVHQ4EFgQUC1YK6wc/l9+YP4izl9kw29SxZYAw\nHwYDVR0jBBgwFoAUC1YK6wc/l9+YP4izl9kw29SxZYAwDwYDVR0TAQH/BAUwAwEB\n/zANBgkqhkiG9w0BAQsFAAOCAQEABwH9YFgIwPNWOZegaJATiLd88suCTLnNHqRV\nVYmbz/HMWPV684U9Wz2DKWW5mXQot+AfMifK+BRgCY5UliA9QSzafFnx0HoJpTRp\nPmNh8ukpLbfyrVnD3UalMib17r6eqkkQyhOMm/VIkXm5zkhEGn1drK+5IgqxJ0Ad\nFG5XfExggVlwguNcnoPioTJnbjyzbuBrJ2Js8UC8zvT7vUubP03cXBVgYB+g3NYr\nNL8KD7qF3bKKRoAzVp2klnxsB6RjkszJx65Z3EL8hWNqThJq6jaeyC0j/sYBVNXD\nq6zPnlaUoRQsR4khjQPedmDoprctO9FR174PTLxRcIXZQvhwBg==\n-----END CERTIFICATE-----";

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn idp_key() -> Result<SigningKey> {
    Ok(SigningKey::from_pem(IDP_KEY_PEM)?)
}

fn idp_cert() -> Result<X509Certificate> {
    Ok(X509Certificate::from_pem_or_base64(IDP_CERT_PEM)?)
}

fn sp_cert() -> Result<X509Certificate> {
    Ok(X509Certificate::from_pem_or_base64(SP_CERT_PEM)?)
}

fn attacker_key() -> Result<SigningKey> {
    Ok(SigningKey::from_pem(ATTACKER_KEY_PEM)?)
}

fn attacker_cert() -> Result<X509Certificate> {
    Ok(X509Certificate::from_pem_or_base64(ATTACKER_CERT_PEM)?)
}

fn valid_jpeg_bytes() -> Result<Vec<u8>> {
    let img = Image::create(16, 16)?;
    Ok(img.to_jpeg(Some(85))?.into_bytes())
}

struct MockMetadataFetcher {
    xml: String,
    hits: AtomicUsize,
}

impl MockMetadataFetcher {
    fn new(xml: String) -> Arc<Self> {
        Arc::new(Self {
            xml,
            hits: AtomicUsize::new(0),
        })
    }
}

impl Saml2MetadataFetcher for MockMetadataFetcher {
    fn fetch<'a>(&'a self, _url: &'a str) -> Saml2MetadataFuture<'a> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let bytes = self.xml.as_bytes().to_vec();
        Box::pin(async move { Ok(bytes) })
    }
}

fn build_idp_metadata_xml(
    entity_id: &str,
    sso_url: &str,
    slo_url: Option<&str>,
    cert_pem: &str,
) -> Result<String> {
    let cert_b64 = X509Certificate::from_pem_or_base64(cert_pem)?.to_base64();
    let slo_xml = slo_url
        .map(|u| format!(r#"<md:SingleLogoutService Binding="{BINDING_HTTP_REDIRECT}" Location="{u}"/>"#))
        .unwrap_or_default();
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<md:EntityDescriptor xmlns:md="{NS_MD}" entityID="{entity_id}">
  <md:IDPSSODescriptor protocolSupportEnumeration="{NS_SAMLP}">
    <md:KeyDescriptor use="signing">
      <ds:KeyInfo xmlns:ds="http://www.w3.org/2000/09/xmldsig#">
        <ds:X509Data>
          <ds:X509Certificate>{cert_b64}</ds:X509Certificate>
        </ds:X509Data>
      </ds:KeyInfo>
    </md:KeyDescriptor>
    {slo_xml}
    <md:SingleSignOnService Binding="{BINDING_HTTP_REDIRECT}" Location="{sso_url}"/>
  </md:IDPSSODescriptor>
</md:EntityDescriptor>"#
    ))
}

#[derive(Clone)]
struct SamlResponseSpec {
    response_id: String,
    assertion_id: String,
    in_response_to: Option<String>,
    destination: String,
    recipient: String,
    audience: String,
    issuer: String,
    name_id: String,
    session_index: Option<String>,
    not_before_offset: i64,
    not_on_or_after_offset: i64,
    session_not_on_or_after_offset: Option<i64>,
    attributes: Vec<(String, Vec<String>)>,
    sign_assertion: bool,
    sign_response: bool,
}

impl Default for SamlResponseSpec {
    fn default() -> Self {
        Self {
            response_id: "_resp_default".to_owned(),
            assertion_id: "_assert_default".to_owned(),
            in_response_to: None,
            destination: SP_ACS_URL.to_owned(),
            recipient: SP_ACS_URL.to_owned(),
            audience: SP_ENTITY_ID.to_owned(),
            issuer: IDP_ENTITY_ID.to_owned(),
            name_id: "saml.user@example.test".to_owned(),
            session_index: Some("_sess_idx_1".to_owned()),
            not_before_offset: -60,
            not_on_or_after_offset: 300,
            session_not_on_or_after_offset: None,
            attributes: vec![
                ("email".to_owned(), vec!["saml.user@example.test".to_owned()]),
                ("username".to_owned(), vec!["Saml User".to_owned()]),
            ],
            sign_assertion: true,
            sign_response: false,
        }
    }
}

fn build_signed_saml_response_xml(
    spec: &SamlResponseSpec,
    signing_key: &SigningKey,
    signing_cert: Option<&X509Certificate>,
) -> Result<String> {
    let now = now_unix();
    let issue_instant = format_saml_timestamp(now)?;
    let not_before = format_saml_timestamp(now + spec.not_before_offset)?;
    let not_on_or_after = format_saml_timestamp(now + spec.not_on_or_after_offset)?;

    let resp_irt = spec
        .in_response_to
        .as_deref()
        .map(|irt| format!(r#" InResponseTo="{irt}""#))
        .unwrap_or_default();
    let sc_irt = spec
        .in_response_to
        .as_deref()
        .map(|irt| format!(r#" InResponseTo="{irt}""#))
        .unwrap_or_default();
    let si_attr = spec
        .session_index
        .as_deref()
        .map(|si| format!(r#" SessionIndex="{si}""#))
        .unwrap_or_default();
    let snoa_attr = match spec.session_not_on_or_after_offset {
        Some(offset) => format!(
            r#" SessionNotOnOrAfter="{}""#,
            format_saml_timestamp(now + offset)?
        ),
        None => String::new(),
    };

    let mut attr_xml = String::new();
    if !spec.attributes.is_empty() {
        attr_xml.push_str("<saml:AttributeStatement>");
        for (name, values) in &spec.attributes {
            attr_xml.push_str(&format!(r#"<saml:Attribute Name="{name}">"#));
            for val in values {
                attr_xml.push_str(&format!("<saml:AttributeValue>{val}</saml:AttributeValue>"));
            }
            attr_xml.push_str("</saml:Attribute>");
        }
        attr_xml.push_str("</saml:AttributeStatement>");
    }

    let unsigned_assertion = format!(
        r#"<saml:Assertion xmlns:saml="{NS_SAML}" ID="{aid}" Version="2.0" IssueInstant="{issue_instant}"><saml:Issuer>{issuer}</saml:Issuer><saml:Subject><saml:NameID Format="{NAMEID_EMAIL_ADDRESS}">{name_id}</saml:NameID><saml:SubjectConfirmation Method="{CM_BEARER}"><saml:SubjectConfirmationData NotOnOrAfter="{not_on_or_after}" Recipient="{recipient}"{sc_irt}/></saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore="{not_before}" NotOnOrAfter="{not_on_or_after}"><saml:AudienceRestriction><saml:Audience>{audience}</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AuthnStatement AuthnInstant="{issue_instant}"{si_attr}{snoa_attr}><saml:AuthnContext><saml:AuthnContextClassRef>urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport</saml:AuthnContextClassRef></saml:AuthnContext></saml:AuthnStatement>{attr_xml}</saml:Assertion>"#,
        aid = spec.assertion_id,
        issuer = spec.issuer,
        name_id = spec.name_id,
        recipient = spec.recipient,
        audience = spec.audience,
    );

    let assertion_xml = if spec.sign_assertion {
        sign_enveloped_xml(
            &unsigned_assertion,
            signing_key,
            signing_cert,
            SignatureAlgorithm::RsaSha256,
            DigestAlgorithm::Sha256,
        )?
    } else {
        unsigned_assertion
    };

    let response_xml = format!(
        r#"<samlp:Response xmlns:samlp="{NS_SAMLP}" xmlns:saml="{NS_SAML}" ID="{rid}" Version="2.0" IssueInstant="{issue_instant}" Destination="{dest}"{resp_irt}><saml:Issuer>{issuer}</saml:Issuer><samlp:Status><samlp:StatusCode Value="{STATUS_SUCCESS}"/></samlp:Status>{assertion_xml}</samlp:Response>"#,
        rid = spec.response_id,
        dest = spec.destination,
        issuer = spec.issuer,
    );

    if spec.sign_response {
        Ok(sign_enveloped_xml(
            &response_xml,
            signing_key,
            signing_cert,
            SignatureAlgorithm::RsaSha256,
            DigestAlgorithm::Sha256,
        )?)
    } else {
        Ok(response_xml)
    }
}

/// Converts `%XX` hex escapes to lowercase `%xx` (ADFS HTTP-Redirect query encoding).
fn lowercase_percent_encode(input: &str) -> String {
    let encoded = rfc3986_encode(input);
    let bytes = encoded.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push('%');
            out.push(char::from(bytes[i + 1]).to_ascii_lowercase());
            out.push(char::from(bytes[i + 2]).to_ascii_lowercase());
            i += 3;
        } else {
            out.push(char::from(bytes[i]));
            i += 1;
        }
    }
    out
}

/// Builds a signed SAML HTTP-Redirect query using ADFS-style lowercase percent-encoding.
fn build_adfs_lowercase_signed_redirect_query(
    param_name: &str,
    xml: &str,
    relay_state: Option<&str>,
    key: &SigningKey,
) -> Result<String> {
    let payload = lowercase_percent_encode(&encode_redirect_payload(xml)?);
    let mut query = format!("{param_name}={payload}");
    if let Some(rs) = relay_state {
        query.push_str("&RelayState=");
        query.push_str(&lowercase_percent_encode(rs));
    }
    query.push_str("&SigAlg=");
    query.push_str(&lowercase_percent_encode(ALG_RSA_SHA256));
    let sig = key.sign(SignatureAlgorithm::RsaSha256, query.as_bytes())?;
    query.push_str("&Signature=");
    query.push_str(&lowercase_percent_encode(&STANDARD.encode(sig)));
    Ok(query)
}

struct Server {
    router: Router,
    cache_dir: tempfile::TempDir,
    _sessions_dir: tempfile::TempDir,
    _media_dir: tempfile::TempDir,
}

impl Server {
    async fn start(
        fixture: &Fixture,
        extra_env: Vec<(&str, String)>,
        ldap_transport: Option<Arc<dyn LdapTransport>>,
        saml2_fetcher: Option<Arc<dyn Saml2MetadataFetcher>>,
    ) -> Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let sessions_dir = tempfile::tempdir()?;
        let cache_dir = tempfile::tempdir()?;
        let media_dir = tempfile::tempdir()?;

        let mut env: Vec<(&str, String)> = vec![
            ("APP_URL", APP_URL.to_owned()),
            ("APP_KEY", FIXTURE_KEY.to_owned()),
            ("MAIL_DRIVER", "log".to_owned()),
            ("STORAGE_TYPE", "local_secure".to_owned()),
            ("OXSHELF_BCRYPT_COST", "4".to_owned()),
            (
                "OXSHELF_PUBLIC_UPLOADS_PATH",
                media_dir.path().join("public").to_string_lossy().into_owned(),
            ),
            (
                "OXSHELF_STORAGE_UPLOADS_PATH",
                media_dir.path().join("storage").to_string_lossy().into_owned(),
            ),
        ];
        for (k, v) in extra_env {
            if let Some(pos) = env.iter().position(|(existing, _)| *existing == k) {
                env[pos].1 = v;
            } else {
                env.push((k, v));
            }
        }
        let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let config = OxShelfConfig::from_pairs(pairs)?;
        let mut services = Services::load(&config, &root).map_err(|error| error.to_string())?;
        services.sessions = Box::new(FileSessions::new(sessions_dir.path(), Duration::from_secs(3600)));
        services.cache = Box::new(FileCache::new(cache_dir.path()));

        let users = fixture.table("users");
        let hash = bcrypt::hash(ADMIN_PASS, 4)?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email=?,password=?,email_confirmed=1 WHERE id=1"
        )))
        .bind(ADMIN_EMAIL)
        .bind(hash)
        .execute(&fixture.pool)
        .await?;

        let mut app = WebApp::new(config, fixture.repo.clone(), services, &root)?;
        if let Some(transport) = ldap_transport {
            app = app.with_ldap_transport(transport);
        }
        if let Some(fetcher) = saml2_fetcher {
            app = app.with_saml2_metadata_fetcher(fetcher);
        }

        Ok(Self {
            router: web_router(app),
            cache_dir,
            _sessions_dir: sessions_dir,
            _media_dir: media_dir,
        })
    }

    fn client(&self) -> Client<'_> {
        Client {
            server: self,
            cookie: None,
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 88)), 42000),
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

    fn cache_control(&self) -> &str {
        self.headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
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
        let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await?;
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

    /// Posts directly WITHOUT attaching any session cookie (simulating cross-site IdP POST
    /// under `SameSite=Lax`).
    async fn post_form_stateless(&self, path: &str, pairs: &[(&str, &str)]) -> Result<Reply> {
        let body = {
            let mut encoded = form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                encoded.append_pair(k, v);
            }
            encoded.finish()
        };
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))?;
        req.extensions_mut().insert(ConnectInfo(self.peer));
        let resp = self.server.router.clone().oneshot(req).await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok(Reply {
            status,
            headers,
            text,
        })
    }
}

fn base_ldap_env(extra: Vec<(&str, String)>) -> Vec<(&str, String)> {
    let mut env = vec![
        ("AUTH_METHOD", "ldap".to_owned()),
        ("LDAP_SERVER", "ldap.example.test:389".to_owned()),
        ("LDAP_BASE_DN", "ou=Users,dc=example,dc=test".to_owned()),
        ("LDAP_DN", "cn=svc,dc=example,dc=test".to_owned()),
        ("LDAP_PASS", "svc-super-secret".to_owned()),
        ("LDAP_USER_FILTER", "(&(uid={user}))".to_owned()),
    ];
    for (k, v) in extra {
        if let Some(pos) = env.iter().position(|(existing, _)| *existing == k) {
            env[pos].1 = v;
        } else {
            env.push((k, v));
        }
    }
    env
}

fn base_saml2_env(extra: Vec<(&str, String)>) -> Vec<(&str, String)> {
    let mut env = vec![
        ("AUTH_METHOD", "saml2".to_owned()),
        ("SAML2_NAME", "Corp SAML".to_owned()),
        ("SAML2_IDP_ENTITYID", IDP_ENTITY_ID.to_owned()),
        ("SAML2_IDP_SSO", IDP_SSO_URL.to_owned()),
        ("SAML2_IDP_SLO", IDP_SLO_URL.to_owned()),
        ("SAML2_IDP_x509", IDP_CERT_PEM.to_owned()),
    ];
    for (k, v) in extra {
        if let Some(pos) = env.iter().position(|(existing, _)| *existing == k) {
            env[pos].1 = v;
        } else {
            env.push((k, v));
        }
    }
    env
}

async fn start_saml2_login(client: &mut Client<'_>) -> Result<(String, String)> {
    let page = client.get("/login?prevent_auto_init=true").await?;
    page.status(200);
    let csrf = page.token()?.to_owned();
    let resp = client.post_form("/saml2/login", &[("_token", &csrf)]).await?;
    resp.status(302);
    let loc = resp.location()?.to_owned();
    let parsed = Url::parse(&loc)?;
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    let saml_req_b64 = params.get("SAMLRequest").ok_or("missing SAMLRequest")?;
    let xml = decode_redirect_payload(saml_req_b64, 256 * 1024, 512 * 1024)?;
    let id = xml
        .split_once(r#"ID=""#)
        .and_then(|(_, tail)| tail.split_once('"'))
        .map(|(id, _)| id.to_owned())
        .ok_or("missing AuthnRequest ID")?;
    Ok((id, loc))
}

async fn post_acs_and_follow(client: &mut Client<'_>, xml: &str) -> Result<(Reply, String, Reply)> {
    let b64 = STANDARD.encode(xml.as_bytes());
    let post_resp = client
        .post_form_stateless("/saml2/acs", &[("SAMLResponse", &b64)])
        .await?;
    post_resp.status(302);
    assert!(
        post_resp.headers.get(header::SET_COOKIE).is_none(),
        "POST /saml2/acs must run without session middleware (no Set-Cookie)"
    );
    let loc = post_resp.location()?.to_owned();
    let acs_id = loc
        .strip_prefix("/saml2/acs?id=")
        .ok_or("unexpected ACS redirect location")?
        .to_owned();
    assert_eq!(acs_id.len(), 16);
    assert!(acs_id.bytes().all(|b| b.is_ascii_alphanumeric()));
    let get_resp = client.get(&loc).await?;
    Ok((post_resp, acs_id, get_resp))
}

// ===========================================================================
// 1. LDAP: full login, hex escaping, BIN; ID, email-needed flow, no email link
// ===========================================================================

#[tokio::test]
async fn ldap_full_login_hex_filter_bin_id_email_needed_and_no_email_linking() -> Result<()> {
    live(|fixture| async move {
        let mock = Arc::new(
            MockTransport::new()
                .with_credential("cn=svc,dc=example,dc=test", "svc-super-secret")
                .with_credential("uid=ada,ou=Users,dc=example,dc=test", "ada-secret")
                .with_credential("uid=noemail,ou=Users,dc=example,dc=test", "noemail-secret")
                .with_credential("uid=collider,ou=Users,dc=example,dc=test", "collider-secret")
                .with_search_result(
                    r"(&(uid=\61\64\61))",
                    vec![
                        LdapEntry::new("uid=ada,ou=Users,dc=example,dc=test")
                            .with_binary_attr("objectGUID", [vec![0x01, 0xab, 0xcd, 0xef]])
                            .with_attr("givenName", ["Ada"])
                            .with_attr("sn", ["Lovelace"])
                            .with_attr("mail", ["ada@example.test"]),
                    ],
                )
                .with_search_result(
                    r"(&(uid=\6e\6f\65\6d\61\69\6c))",
                    vec![
                        LdapEntry::new(r"cn=Grace\, Hopper,ou=Users,dc=example,dc=test")
                            .with_binary_attr("objectGUID", [vec![0x02, 0xbb, 0xcc, 0xdd]]),
                    ],
                )
                .with_credential(r"cn=Grace\, Hopper,ou=Users,dc=example,dc=test", "noemail-secret")
                .with_search_result(
                    r"(&(uid=\63\6f\6c\6c\69\64\65\72))",
                    vec![
                        LdapEntry::new("uid=collider,ou=Users,dc=example,dc=test")
                            .with_binary_attr("objectGUID", [vec![0x03, 0x11, 0x22, 0x33]])
                            .with_attr("cn", ["Collider"])
                            .with_attr("mail", [ADMIN_EMAIL]),
                    ],
                ),
        );

        let srv = Server::start(
            &fixture,
            base_ldap_env(vec![
                ("LDAP_ID_ATTRIBUTE", "BIN;objectGUID".to_owned()),
                ("LDAP_DISPLAY_NAME_ATTRIBUTE", "givenName|sn".to_owned()),
            ]),
            Some(mock.clone()),
            None,
        )
        .await?;

        let mut c = srv.client();

        // Guard checks: SAML2 and OIDC routes redirect to / with permission error when AUTH_METHOD=ldap.
        let bad_saml = c.get("/saml2/metadata").await?;
        bad_saml.status(302);
        assert_eq!(bad_saml.location()?, "/");

        // GET /login renders Auth/Login with auth_method=ldap.
        let login_page = c.get("/login").await?;
        login_page.status(200);
        let login_props =
            crate::inertia_test::parse_props(&login_page.text).ok_or("expected Inertia login props")?;
        assert_eq!(login_props["auth_method"], "ldap");
        assert_eq!(login_props["mode"], "standard");
        let csrf = login_page.token()?.to_owned();

        // Filter injection attempt is full-byte hex-escaped and never matches wildcard.
        let inj = c
            .post_form(
                "/login",
                &[
                    ("_token", &csrf),
                    ("username", "ada)(|(uid=*"),
                    ("password", "ada-secret"),
                ],
            )
            .await?;
        inj.status(302);
        assert_eq!(inj.location()?, "/login");
        let last_search = mock
            .recorded_searches()
            .last()
            .cloned()
            .ok_or("expected recorded search")?;
        assert_eq!(
            last_search.filter,
            r"(&(uid=\61\64\61\29\28\7c\28\75\69\64\3d\2a))"
        );
        // Wire attributes strip `BIN;` prefix.
        assert!(last_search.attributes.iter().any(|a| a == "objectGUID"));
        assert!(!last_search.attributes.iter().any(|a| a.starts_with("BIN;")));

        // Full valid LDAP login: creates user with lowercase hex BIN;objectGUID external_auth_id.
        let login_page = c.get("/login").await?;
        let csrf = login_page.token()?.to_owned();
        let before_sid = c.session_id()?.to_owned();
        let ok = c
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "ada"), ("password", "ada-secret")],
            )
            .await?;
        ok.status(302);
        assert_eq!(ok.location()?, "/");
        assert_ne!(c.session_id()?, before_sid, "session must rotate on LDAP login");
        // Connection must be rebound as service account, never left user-bound.
        assert_eq!(mock.bound_as().as_deref(), Some("cn=svc,dc=example,dc=test"));

        let users_tbl = fixture.table("users");
        let (uid, name, email, ext_id): (u32, String, String, String) = sqlx::query_as(AssertSqlSafe(
            format!("SELECT id, name, email, external_auth_id FROM {users_tbl} WHERE email=?"),
        ))
        .bind("ada@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(name, "Ada Lovelace");
        assert_eq!(email, "ada@example.test");
        assert_eq!(ext_id, "01abcdef");

        let activities_tbl = fixture.table("activities");
        let login_detail: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {activities_tbl} WHERE type=? AND user_id=? ORDER BY id DESC LIMIT 1"
        )))
        .bind(ActivityType::AUTH_LOGIN)
        .bind(uid)
        .fetch_one(&fixture.pool)
        .await?;
        assert!(login_detail.starts_with("ldap; "), "got: {login_detail}");

        // Header menu posts to /logout when AUTH_METHOD=ldap.
        let home = c.get("/").await?;
        home.status(200);
        let home_props = crate::inertia_test::parse_props(&home.text).ok_or("expected Inertia home props")?;
        assert_eq!(home_props["app"]["logoutUrl"], "/logout");
        let logout_csrf = home.token()?.to_owned();
        let out = c.post_form("/logout", &[("_token", &logout_csrf)]).await?;
        out.status(302);

        // First login with missing LDAP email -> LoginAttemptEmailNeeded -> re-shows /login with request_email.
        let mut c2 = srv.client();
        let p2 = c2.get("/login").await?;
        let csrf2 = p2.token()?.to_owned();
        let need_email = c2
            .post_form(
                "/login",
                &[
                    ("_token", &csrf2),
                    ("username", "noemail"),
                    ("password", "noemail-secret"),
                ],
            )
            .await?;
        need_email.status(302);
        assert_eq!(need_email.location()?, "/login");

        let reprompt = c2.get("/login").await?;
        reprompt.status(200);
        let reprompt_props =
            crate::inertia_test::parse_props(&reprompt.text).ok_or("expected Inertia login props")?;
        assert_eq!(reprompt_props["request_email"].as_bool(), Some(true));
        assert_eq!(reprompt_props["old"]["username"], "noemail");
        assert!(!reprompt.text.contains("noemail-secret"));
        let csrf2b = reprompt.token()?.to_owned();

        // Submit supplied email -> registers user using first RDN fallback display name ("Grace, Hopper").
        let with_email = c2
            .post_form(
                "/login",
                &[
                    ("_token", &csrf2b),
                    ("username", "noemail"),
                    ("email", "grace@example.test"),
                    ("password", "noemail-secret"),
                ],
            )
            .await?;
        with_email.status(302);
        assert_eq!(with_email.location()?, "/");
        let (g_name, g_ext): (String, String) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT name, external_auth_id FROM {users_tbl} WHERE email=?"
        )))
        .bind("grace@example.test")
        .fetch_one(&fixture.pool)
        .await?;
        assert_eq!(g_name, "Grace, Hopper");
        assert_eq!(g_ext, "02bbccdd");

        // No email auto-linking: LDAP user whose email collides with existing admin account fails!
        let mut c3 = srv.client();
        let p3 = c3.get("/login").await?;
        let csrf3 = p3.token()?.to_owned();
        let collide = c3
            .post_form(
                "/login",
                &[
                    ("_token", &csrf3),
                    ("username", "collider"),
                    ("password", "collider-secret"),
                ],
            )
            .await?;
        collide.status(302);
        assert_eq!(collide.location()?, "/login");
        let err_page = c3.get("/login").await?;
        assert!(
            err_page.text.contains(ADMIN_EMAIL),
            "expected error_user_exists_different_creds flash"
        );
        Ok(())
    })
    .await
}

// ===========================================================================
// 2. LDAP: empty/whitespace passwords, ambiguous/partial fail-closed, StartTLS
// ===========================================================================

#[tokio::test]
async fn ldap_empty_password_ambiguous_partial_and_starttls_fail_closed() -> Result<()> {
    live(|fixture| async move {
        let mock = Arc::new(
            MockTransport::new()
                .with_allow_anonymous(true)
                .with_credential("uid=dup1,ou=Users,dc=example,dc=test", "pw")
                .with_search_result(
                    r"(&(uid=\64\75\70))",
                    vec![
                        LdapEntry::new("uid=dup1,ou=Users,dc=example,dc=test").with_attr("uid", ["dup1"]),
                        LdapEntry::new("uid=dup2,ou=Users,dc=example,dc=test").with_attr("uid", ["dup2"]),
                    ],
                )
                .with_partial_search_result(
                    r"(&(uid=\70\61\72\74\69\61\6c))",
                    vec![
                        LdapEntry::new("uid=partial,ou=Users,dc=example,dc=test")
                            .with_attr("uid", ["partial"]),
                    ],
                )
                .with_credential("uid=partial,ou=Users,dc=example,dc=test", "pw"),
        );

        // Anonymous bind config (both LDAP_DN and LDAP_PASS unset).
        let srv = Server::start(
            &fixture,
            vec![
                ("AUTH_METHOD", "ldap".to_owned()),
                ("LDAP_SERVER", "ldap.example.test:389".to_owned()),
                ("LDAP_BASE_DN", "ou=Users,dc=example,dc=test".to_owned()),
            ],
            Some(mock.clone()),
            None,
        )
        .await?;

        let mut c = srv.client();
        for bad_pw in ["", "   ", "\t\n "] {
            let p = c.get("/login").await?;
            let csrf = p.token()?.to_owned();
            let resp = c
                .post_form(
                    "/login",
                    &[("_token", &csrf), ("username", "dup"), ("password", bad_pw)],
                )
                .await?;
            resp.status(302);
            assert_eq!(resp.location()?, "/login");
        }
        assert!(
            mock.recorded_binds().is_empty(),
            "empty/whitespace passwords must be rejected BEFORE any LDAP bind"
        );

        // Ambiguous match (>1 entry) fails closed.
        let p = c.get("/login").await?;
        let csrf = p.token()?.to_owned();
        let dup = c
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "dup"), ("password", "pw")],
            )
            .await?;
        dup.status(302);
        assert_eq!(dup.location()?, "/login");
        assert!(mock.recorded_binds().iter().all(|b| b.anonymous));

        // Partial search (sizeLimitExceeded) fails closed without user bind.
        let p = c.get("/login").await?;
        let csrf = p.token()?.to_owned();
        let partial = c
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "partial"), ("password", "pw")],
            )
            .await?;
        partial.status(302);
        assert_eq!(partial.location()?, "/login");
        assert!(mock.recorded_binds().iter().all(|b| b.anonymous));

        // Plaintext ldap:// with LDAP_START_TLS=false is rejected at config load when AUTH_METHOD=ldap.
        assert!(
            OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("AUTH_METHOD", "ldap"),
                ("LDAP_SERVER", "ldap://127.0.0.1:389"),
                ("LDAP_BASE_DN", "ou=Users,dc=example,dc=test"),
                ("LDAP_START_TLS", "false"),
            ])
            .is_err(),
            "plaintext ldap:// with LDAP_START_TLS=false must be rejected"
        );

        // Mandatory StartTLS is the default for ldap:// (even without setting LDAP_START_TLS):
        // against a plain TCP socket that closes on StartTLS it fails closed (no plaintext fallback).
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let stopper = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });
        let tls_srv = Server::start(
            &fixture,
            vec![
                ("AUTH_METHOD", "ldap".to_owned()),
                ("LDAP_SERVER", format!("ldap://127.0.0.1:{port}")),
                ("LDAP_BASE_DN", "ou=Users,dc=example,dc=test".to_owned()),
            ],
            None,
            None,
        )
        .await?;
        let mut ct = tls_srv.client();
        let pt = ct.get("/login").await?;
        let csrft = pt.token()?.to_owned();
        let failed_tls = ct
            .post_form(
                "/login",
                &[("_token", &csrft), ("username", "ada"), ("password", "pw")],
            )
            .await?;
        failed_tls.status(302);
        assert_eq!(failed_tls.location()?, "/login");
        let _ = stopper.await;
        Ok(())
    })
    .await
}

// ===========================================================================
// 3. LDAP: recursive groups (cycles + sync) & dump details / dump groups
// ===========================================================================

#[tokio::test]
async fn ldap_recursive_groups_cycles_sync_and_debug_dumps() -> Result<()> {
    live(|fixture| async move {
        let admin = fixture.repo.user_context(1).await?;
        let editors_role = fixture
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Wiki Editors",
                    description: "",
                    external_auth_id: r"eng\,core",
                    mfa_enforced: false,
                    permissions: &[],
                },
            )
            .await?;
        let leads_role = fixture
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Team Leads",
                    description: "",
                    external_auth_id: "team-leads",
                    mfa_enforced: false,
                    permissions: &[],
                },
            )
            .await?;

        // Cycle: leaf -> mid -> top -> leaf, plus a non-DN junk value that gets filtered out.
        let leaf_dn = r"cn=Eng\,Core,ou=Groups,dc=example,dc=test";
        let mid_dn = "cn=Team Leads,ou=Groups,dc=example,dc=test";
        let top_dn = "cn=All Staff,ou=Groups,dc=example,dc=test";

        let user_entry = LdapEntry::new("uid=linus,ou=Users,dc=example,dc=test")
            .with_attr("uid", ["linus"])
            .with_attr("cn", ["Linus"])
            .with_attr("mail", ["linus@example.test"])
            .with_binary_attr("thumbnailPhoto", [vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]])
            .with_attr("memberOf", [leaf_dn, "not-a-valid-dn"]);

        let mock = Arc::new(
            MockTransport::new()
                .with_credential("cn=svc,dc=example,dc=test", "svc-super-secret")
                .with_credential("uid=linus,ou=Users,dc=example,dc=test", "linus-pw")
                .with_search_result(r"(&(uid=\6c\69\6e\75\73))", vec![user_entry])
                .with_entry(LdapEntry::new(leaf_dn).with_attr("memberOf", [mid_dn]))
                .with_entry(LdapEntry::new(mid_dn).with_attr("memberOf", [top_dn]))
                .with_entry(LdapEntry::new(top_dn).with_attr("memberOf", [leaf_dn])),
        );

        // 3a. LDAP_DUMP_USER_DETAILS returns binary length redaction + Cache-Control: no-store.
        let dump_details_srv = Server::start(
            &fixture,
            base_ldap_env(vec![
                ("LDAP_DUMP_USER_DETAILS", "true".to_owned()),
                ("LDAP_THUMBNAIL_ATTRIBUTE", "thumbnailPhoto".to_owned()),
            ]),
            Some(mock.clone()),
            None,
        )
        .await?;
        let mut cd = dump_details_srv.client();
        let pd = cd.get("/login").await?;
        let csrf = pd.token()?.to_owned();
        let dump_resp = cd
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "linus"), ("password", "linus-pw")],
            )
            .await?;
        dump_resp.status(200);
        assert!(dump_resp.cache_control().contains("no-store"));
        assert!(!dump_resp.text.contains("svc-super-secret"));
        let dumped: Value = serde_json::from_str(&dump_resp.text)?;
        assert_eq!(
            dumped["details_from_ldap"]["thumbnailphoto"][0],
            json!("<6 bytes>")
        );
        assert_eq!(dumped["details_bookstack_parsed"]["avatar"], json!("<6 bytes>"));
        assert_eq!(dumped["details_bookstack_parsed"]["uid"], json!("linus"));

        // 3b. LDAP_DUMP_USER_GROUPS returns the 5-stage group trace JSON + Cache-Control: no-store.
        let dump_groups_srv = Server::start(
            &fixture,
            base_ldap_env(vec![
                ("LDAP_USER_TO_GROUPS", "true".to_owned()),
                ("LDAP_DUMP_USER_GROUPS", "true".to_owned()),
                ("LDAP_THUMBNAIL_ATTRIBUTE", "thumbnailPhoto".to_owned()),
            ]),
            Some(mock.clone()),
            None,
        )
        .await?;
        let mut cg = dump_groups_srv.client();
        let pg = cg.get("/login").await?;
        let csrf = pg.token()?.to_owned();
        let groups_resp = cg
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "linus"), ("password", "linus-pw")],
            )
            .await?;
        groups_resp.status(200);
        assert!(groups_resp.cache_control().contains("no-store"));
        let gd: Value = serde_json::from_str(&groups_resp.text)?;
        assert_eq!(gd["details_from_ldap"]["thumbnailphoto"][0], json!("<6 bytes>"));
        assert_eq!(
            gd["parsed_direct_user_groups"],
            json!([leaf_dn, "not-a-valid-dn"])
        );
        assert_eq!(gd["parsed_filtered_user_groups"], json!([leaf_dn]));
        assert_eq!(
            gd["parsed_recursive_user_groups"],
            json!([leaf_dn, mid_dn, top_dn])
        );
        assert_eq!(
            gd["parsed_resulting_group_names"],
            json!(["Eng,Core", "Team Leads", "All Staff"])
        );

        // 3c. Normal login with LDAP_USER_TO_GROUPS=true + LDAP_REMOVE_FROM_GROUPS=true syncs roles.
        let sync_srv = Server::start(
            &fixture,
            base_ldap_env(vec![
                ("LDAP_USER_TO_GROUPS", "true".to_owned()),
                ("LDAP_REMOVE_FROM_GROUPS", "true".to_owned()),
            ]),
            Some(mock.clone()),
            None,
        )
        .await?;
        let mut cs = sync_srv.client();
        let ps = cs.get("/login").await?;
        let csrf = ps.token()?.to_owned();
        let ok = cs
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "linus"), ("password", "linus-pw")],
            )
            .await?;
        ok.status(302);
        assert_eq!(ok.location()?, "/");

        let users_tbl = fixture.table("users");
        let pivot_tbl = fixture.table("role_user");
        let linus_id: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {users_tbl} WHERE external_auth_id='linus'"
        )))
        .fetch_one(&fixture.pool)
        .await?;
        let role_ids: Vec<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT role_id FROM {pivot_tbl} WHERE user_id=? ORDER BY role_id"
        )))
        .bind(linus_id)
        .fetch_all(&fixture.pool)
        .await?;
        assert!(role_ids.contains(&editors_role.id));
        assert!(role_ids.contains(&leads_role.id));

        // 3d. Depth cap (32 levels): a 36-level chain terminates cleanly and stops at depth 32.
        let mut chain_mock = MockTransport::new()
            .with_credential("cn=svc,dc=example,dc=test", "svc-super-secret")
            .with_credential("uid=deep,ou=Users,dc=example,dc=test", "deep-pw")
            .with_search_result(
                r"(&(uid=\64\65\65\70))",
                vec![
                    LdapEntry::new("uid=deep,ou=Users,dc=example,dc=test")
                        .with_attr("uid", ["deep"])
                        .with_attr("cn", ["Deep User"])
                        .with_attr("mail", ["deep@example.test"])
                        .with_attr("memberOf", ["cn=lvl0,ou=Groups,dc=example,dc=test"]),
                ],
            );
        for level in 0..36usize {
            let dn = format!("cn=lvl{level},ou=Groups,dc=example,dc=test");
            let next_dn = format!("cn=lvl{},ou=Groups,dc=example,dc=test", level + 1);
            chain_mock = chain_mock.with_entry(LdapEntry::new(dn).with_attr("memberOf", [next_dn]));
        }
        let deep_srv = Server::start(
            &fixture,
            base_ldap_env(vec![
                ("LDAP_USER_TO_GROUPS", "true".to_owned()),
                ("LDAP_DUMP_USER_GROUPS", "true".to_owned()),
            ]),
            Some(Arc::new(chain_mock)),
            None,
        )
        .await?;
        let mut c_deep = deep_srv.client();
        let p_deep = c_deep.get("/login").await?;
        let csrf_deep = p_deep.token()?.to_owned();
        let deep_resp = c_deep
            .post_form(
                "/login",
                &[
                    ("_token", &csrf_deep),
                    ("username", "deep"),
                    ("password", "deep-pw"),
                ],
            )
            .await?;
        deep_resp.status(200);
        let deep_json: Value = serde_json::from_str(&deep_resp.text)?;
        let deep_names = deep_json["parsed_resulting_group_names"]
            .as_array()
            .ok_or("expected array")?;
        assert_eq!(deep_names.len(), 33, "depth 0..=32 yields exactly 33 groups");
        assert!(deep_names.iter().any(|v| v == "lvl32"));
        assert!(!deep_names.iter().any(|v| v == "lvl33"));

        // Startup warnings include LDAP_DUMP_USER_DETAILS, LDAP_DUMP_USER_GROUPS, LDAP_TLS_INSECURE,
        // SAML2_DUMP_USER_DETAILS, and SAML2 rejectDeprecatedAlgorithm=false.
        let warn_cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("LDAP_DUMP_USER_DETAILS", "true"),
            ("LDAP_DUMP_USER_GROUPS", "true"),
            ("LDAP_TLS_INSECURE", "true"),
            ("SAML2_DUMP_USER_DETAILS", "true"),
            (
                "SAML2_ONELOGIN_OVERRIDES",
                r#"{"security":{"rejectDeprecatedAlgorithm":false}}"#,
            ),
        ])?;
        let warnings = startup_dump_warnings(&warn_cfg);
        assert!(warnings.iter().any(|w| w.contains("LDAP_DUMP_USER_DETAILS")));
        assert!(warnings.iter().any(|w| w.contains("LDAP_DUMP_USER_GROUPS")));
        assert!(warnings.iter().any(|w| w.contains("LDAP_TLS_INSECURE")));
        assert!(warnings.iter().any(|w| w.contains("SAML2_DUMP_USER_DETAILS")));
        assert!(warnings.iter().any(|w| w.contains("rejectDeprecatedAlgorithm")));
        Ok(())
    })
    .await
}

// ===========================================================================
// 4. LDAP: JPEG thumbnail + oversized/SVG fail-open + MFA handoff
// ===========================================================================

#[tokio::test]
async fn ldap_thumbnails_and_mfa_handoff() -> Result<()> {
    live(|fixture| async move {
        let jpeg = valid_jpeg_bytes()?;
        let oversized = vec![0xffu8; 1024 * 1024 + 64];
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>".to_vec();

        let mock = Arc::new(
            MockTransport::new()
                .with_credential("cn=svc,dc=example,dc=test", "svc-super-secret")
                .with_credential("uid=jpguser,ou=Users,dc=example,dc=test", "pw")
                .with_credential("uid=biguser,ou=Users,dc=example,dc=test", "pw")
                .with_credential("uid=svguser,ou=Users,dc=example,dc=test", "pw")
                .with_credential("uid=mfauser,ou=Users,dc=example,dc=test", "pw")
                .with_search_result(
                    r"(&(uid=\6a\70\67\75\73\65\72))",
                    vec![
                        LdapEntry::new("uid=jpguser,ou=Users,dc=example,dc=test")
                            .with_attr("uid", ["jpguser"])
                            .with_attr("cn", ["Jpg User"])
                            .with_attr("mail", ["jpg@example.test"])
                            .with_binary_attr("thumbnailPhoto", [jpeg]),
                    ],
                )
                .with_search_result(
                    r"(&(uid=\62\69\67\75\73\65\72))",
                    vec![
                        LdapEntry::new("uid=biguser,ou=Users,dc=example,dc=test")
                            .with_attr("uid", ["biguser"])
                            .with_attr("cn", ["Big User"])
                            .with_attr("mail", ["big@example.test"])
                            .with_binary_attr("thumbnailPhoto", [oversized]),
                    ],
                )
                .with_search_result(
                    r"(&(uid=\73\76\67\75\73\65\72))",
                    vec![
                        LdapEntry::new("uid=svguser,ou=Users,dc=example,dc=test")
                            .with_attr("uid", ["svguser"])
                            .with_attr("cn", ["Svg User"])
                            .with_attr("mail", ["svg@example.test"])
                            .with_binary_attr("thumbnailPhoto", [svg]),
                    ],
                )
                .with_search_result(
                    r"(&(uid=\6d\66\61\75\73\65\72))",
                    vec![
                        LdapEntry::new("uid=mfauser,ou=Users,dc=example,dc=test")
                            .with_attr("uid", ["mfauser"])
                            .with_attr("cn", ["Mfa User"])
                            .with_attr("mail", ["mfa-ldap@example.test"]),
                    ],
                ),
        );

        let srv = Server::start(
            &fixture,
            base_ldap_env(vec![("LDAP_THUMBNAIL_ATTRIBUTE", "thumbnailPhoto".to_owned())]),
            Some(mock),
            None,
        )
        .await?;

        let users_tbl = fixture.table("users");

        // Valid JPEG attaches avatar.
        let mut c1 = srv.client();
        let p = c1.get("/login").await?;
        let csrf = p.token()?.to_owned();
        let r = c1
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "jpguser"), ("password", "pw")],
            )
            .await?;
        r.status(302);
        assert_eq!(r.location()?, "/");
        let jpg_image_id: i32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT image_id FROM {users_tbl} WHERE external_auth_id='jpguser'"
        )))
        .fetch_one(&fixture.pool)
        .await?;
        assert!(jpg_image_id > 0, "valid JPEG thumbnail must be assigned");

        // Oversized (>1 MiB) and SVG thumbnails fail open: login succeeds, image_id stays 0.
        for (uname, ext) in [("biguser", "biguser"), ("svguser", "svguser")] {
            let mut c = srv.client();
            let p = c.get("/login").await?;
            let csrf = p.token()?.to_owned();
            let r = c
                .post_form(
                    "/login",
                    &[("_token", &csrf), ("username", uname), ("password", "pw")],
                )
                .await?;
            r.status(302);
            assert_eq!(r.location()?, "/");
            let img_id: i32 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT image_id FROM {users_tbl} WHERE external_auth_id=?"
            )))
            .bind(ext)
            .fetch_one(&fixture.pool)
            .await?;
            assert_eq!(img_id, 0, "{uname} invalid thumbnail must not be stored");
        }

        // MFA handoff for LDAP user with enrolled TOTP.
        let admin = fixture.repo.session_user(1).await?.ok_or("missing admin")?;
        let mfa_user = fixture
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Mfa User",
                    email: "mfa-ldap@example.test",
                    password: Some("unused-password-1234"),
                    role_ids: &[1],
                },
            )
            .await?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users_tbl} SET external_auth_id='mfauser', email_confirmed=1 WHERE id=?"
        )))
        .bind(mfa_user.id)
        .execute(&fixture.pool)
        .await?;
        let app_key = oxshelf_core::config::AppKey::parse(FIXTURE_KEY)?;
        let secret = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        MfaValueRepo::new(&fixture.repo)
            .upsert_totp(Some(&app_key), mfa_user.id, secret, None)
            .await?;

        let mut cm = srv.client();
        let pm = cm.get("/login").await?;
        let csrf = pm.token()?.to_owned();
        let stopped = cm
            .post_form(
                "/login",
                &[("_token", &csrf), ("username", "mfauser"), ("password", "pw")],
            )
            .await?;
        stopped.status(302);
        assert_eq!(stopped.location()?, "/mfa/verify");

        let verify_page = cm.get("/mfa/verify").await?;
        verify_page.status(200);
        let v_csrf = verify_page.token()?.to_owned();
        let code = Google2Fa::new().oath_totp_at(secret, now_unix() as u64)?;
        let verified = cm
            .post_form("/mfa/totp/verify", &[("_token", &v_csrf), ("code", &code)])
            .await?;
        verified.status(302);
        assert_eq!(verified.location()?, "/");

        let activities_tbl = fixture.table("activities");
        let method_detail: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {activities_tbl} WHERE type=? AND user_id=? ORDER BY id DESC LIMIT 1"
        )))
        .bind(ActivityType::AUTH_LOGIN)
        .bind(mfa_user.id)
        .fetch_one(&fixture.pool)
        .await?;
        assert!(method_detail.starts_with("ldap; "));
        Ok(())
    })
    .await
}

// ===========================================================================
// 5. SAML2: SP-initiated login, stateless ACS handoff, atomic replay cache, views
// ===========================================================================

#[tokio::test]
async fn saml2_sp_initiated_login_acs_handoff_replay_cache_and_views() -> Result<()> {
    live(|fixture| async move {
        let srv = Server::start(
            &fixture,
            base_saml2_env(vec![
                ("SAML2_SP_x509", SP_CERT_PEM.to_owned()),
                ("SAML2_SP_x509_KEY", SP_KEY_PEM.to_owned()),
                ("SAML2_EXTERNAL_ID_ATTRIBUTE", "ext_id".to_owned()),
                (
                    "SAML2_DISPLAY_NAME_ATTRIBUTES",
                    "given_name|family_name".to_owned(),
                ),
                ("AUTH_AUTO_INITIATE", "true".to_owned()),
            ]),
            None,
            None,
        )
        .await?;

        let mut c = srv.client();

        // Method checks and guard:saml2 checks.
        c.get("/saml2/login").await?.status(405);
        c.get("/saml2/logout").await?.status(405);
        c.post_form("/saml2/metadata", &[]).await?.status(405);

        // GET /saml2/metadata returns text/xml with SP entityID, ACS, SLS, NameIDFormat, and SP cert.
        let meta = c.get("/saml2/metadata").await?;
        meta.status(200);
        assert_eq!(
            meta.headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/xml; charset=utf-8")
        );
        assert!(meta.text.contains(SP_ENTITY_ID));
        assert!(meta.text.contains(SP_ACS_URL));
        assert!(meta.text.contains(SP_SLS_URL));
        assert!(meta.text.contains(NAMEID_EMAIL_ADDRESS));
        assert!(meta.text.contains("AuthnRequestsSigned=\"true\""));
        assert!(meta.text.contains(&sp_cert()?.to_base64()));

        // AUTH_AUTO_INITIATE renders Auth/Login with mode=initiate; ?prevent_auto_init=true suppresses it.
        let auto = c.get("/login").await?;
        auto.status(200);
        let auto_props = crate::inertia_test::parse_props(&auto.text).ok_or("expected Inertia props")?;
        assert_eq!(auto_props["mode"], "initiate");
        assert_eq!(auto_props["auth_method"], "saml2");

        let prevented = c.get("/login?prevent_auto_init=true").await?;
        prevented.status(200);
        let prevented_props =
            crate::inertia_test::parse_props(&prevented.text).ok_or("expected Inertia props")?;
        assert_eq!(prevented_props["mode"], "standard");
        assert_eq!(prevented_props["app"]["saml2Name"], "Corp SAML");

        // Failed ACS flashes an error -> next /login skips auto-initiate (no infinite redirect loop!).
        let bad_acs = c.get("/saml2/acs?id=doesnotexist1234").await?;
        bad_acs.status(302);
        assert_eq!(bad_acs.location()?, "/login");
        let after_err = c.get("/login").await?;
        after_err.status(200);
        let after_props =
            crate::inertia_test::parse_props(&after_err.text).ok_or("expected Inertia props")?;
        assert_eq!(after_props["mode"], "standard");
        assert_eq!(after_props["app"]["saml2Name"], "Corp SAML");
        let again = c.get("/login").await?;
        again.status(200);
        let again_props = crate::inertia_test::parse_props(&again.text).ok_or("expected Inertia props")?;
        assert_eq!(again_props["mode"], "initiate");

        // Active Socialite driver also suppresses AUTH_AUTO_INITIATE for SAML2.
        let social_srv = Server::start(
            &fixture,
            base_saml2_env(vec![
                ("AUTH_AUTO_INITIATE", "true".to_owned()),
                ("GITHUB_APP_ID", "gh-id".to_owned()),
                ("GITHUB_APP_SECRET", "gh-secret".to_owned()),
            ]),
            None,
            None,
        )
        .await?;
        let mut cs = social_srv.client();
        let no_auto = cs.get("/login").await?;
        no_auto.status(200);
        let no_auto_props =
            crate::inertia_test::parse_props(&no_auto.text).ok_or("expected Inertia props")?;
        assert_eq!(no_auto_props["mode"], "standard");
        assert_eq!(no_auto_props["app"]["saml2Name"], "Corp SAML");

        // Empty SAMLResponse on stateless POST /saml2/acs redirects to /login with no Set-Cookie.
        let empty_acs = c.post_form_stateless("/saml2/acs", &[]).await?;
        empty_acs.status(302);
        assert_eq!(empty_acs.location()?, "/login");
        assert!(empty_acs.headers.get(header::SET_COOKIE).is_none());

        // Start SP-initiated SAML2 login and verify AuthnRequest HTTP-Redirect signature with SP cert.
        let (req_id, redirect_url) = start_saml2_login(&mut c).await?;
        let raw_q = Url::parse(&redirect_url)?
            .query()
            .ok_or("missing redirect query")?
            .to_owned();
        let verified_authn = parse_and_verify_redirect_query(
            &raw_q,
            "SAMLRequest",
            true,
            &[sp_cert()?],
            &SignatureAlgorithm::default_allowed(),
            256 * 1024,
            512 * 1024,
        )?;
        assert!(verified_authn.xml.contains("RequestedAuthnContext"));
        assert!(verified_authn.xml.contains(SP_ACS_URL));

        // Build real signed SAMLResponse matching req_id.
        let spec = SamlResponseSpec {
            response_id: "_resp_sp_1".to_owned(),
            assertion_id: "_assert_sp_1".to_owned(),
            in_response_to: Some(req_id.clone()),
            name_id: "alice.saml@example.test".to_owned(),
            attributes: vec![
                ("ext_id".to_owned(), vec!["saml-ext-1".to_owned()]),
                ("email".to_owned(), vec!["alice.saml@example.test".to_owned()]),
                ("given_name".to_owned(), vec!["Alice".to_owned()]),
                ("family_name".to_owned(), vec!["Saml".to_owned()]),
            ],
            ..Default::default()
        };
        let xml = build_signed_saml_response_xml(&spec, &idp_key()?, Some(&idp_cert()?))?;
        let b64 = STANDARD.encode(xml.as_bytes());

        // Stateless POST /saml2/acs encrypts payload in cache under saml2_acs:<16 chars> (no plaintext).
        let post_acs = c
            .post_form_stateless("/saml2/acs", &[("SAMLResponse", &b64)])
            .await?;
        post_acs.status(302);
        assert!(post_acs.headers.get(header::SET_COOKIE).is_none());
        let acs_loc = post_acs.location()?.to_owned();
        let acs_id = acs_loc
            .strip_prefix("/saml2/acs?id=")
            .ok_or("bad acs loc")?
            .to_owned();
        assert_eq!(
            FileCache::new(srv.cache_dir.path()).get(&saml2_acs_cache_key(&acs_id))?,
            None,
            "bounded ACS handoffs must be isolated from regular cache keys"
        );
        let bounded_acs_dir = srv.cache_dir.path().join("_bounded").join("saml2_acs");
        let bounded_entry_path = std::fs::read_dir(&bounded_acs_dir)?
            .flatten()
            .find(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
            .map(|entry| entry.path())
            .ok_or("expected encrypted bounded ACS cache entry")?;
        let raw_cached = std::fs::read(&bounded_entry_path)?;
        let raw_cached_str = String::from_utf8_lossy(&raw_cached);
        assert!(
            !raw_cached_str.contains(&b64),
            "ACS cache entry must be encrypted"
        );
        assert!(!raw_cached_str.contains("alice.saml@example.test"));

        // GET /saml2/acs consumes entry once, verifies response, creates user, rotates session.
        let before_sid = c.session_id()?.to_owned();
        let done = c.get(&acs_loc).await?;
        done.status(302);
        assert_eq!(done.location()?, "/");
        assert_ne!(c.session_id()?, before_sid);

        // Single-use ACS handoff: repeating GET /saml2/acs?id=<same> fails.
        let reuse_acs = c.get(&acs_loc).await?;
        reuse_acs.status(302);
        assert_eq!(reuse_acs.location()?, "/login");

        // Header menu posts to /saml2/logout when AUTH_METHOD=saml2.
        let home = c.get("/").await?;
        home.status(200);
        assert!(home.text.contains("/saml2/logout\""));

        // Signed-in user cannot complete another SAML2 ACS login (errors.saml_already_logged_in).
        let spec_other = SamlResponseSpec {
            response_id: "_resp_already".to_owned(),
            assertion_id: "_assert_already".to_owned(),
            name_id: "bob.saml@example.test".to_owned(),
            attributes: vec![("email".to_owned(), vec!["bob.saml@example.test".to_owned()])],
            ..Default::default()
        };
        let xml_other = build_signed_saml_response_xml(&spec_other, &idp_key()?, Some(&idp_cert()?))?;
        let (_, _, already_resp) = post_acs_and_follow(&mut c, &xml_other).await?;
        already_resp.status(302);
        assert_eq!(already_resp.location()?, "/login");

        // CRITICAL: Atomic assertion replay cache (including past `not_on_or_after` but still inside
        // `clock_skew` / `replay_cache_until`, AND concurrent race!).
        let spec_skew = SamlResponseSpec {
            response_id: "_resp_skew_replay".to_owned(),
            assertion_id: "_assert_skew_replay".to_owned(),
            // `not_on_or_after` is ALREADY 30 seconds in the past, yet accepted under 180 s clock skew!
            // A cache keyed to `not_on_or_after` would expire immediately; keying to `replay_cache_until`
            // keeps it cached for the full remaining skew window.
            not_before_offset: -120,
            not_on_or_after_offset: -30,
            name_id: "replay.victim@example.test".to_owned(),
            attributes: vec![
                ("ext_id".to_owned(), vec!["replay-ext-1".to_owned()]),
                ("email".to_owned(), vec!["replay.victim@example.test".to_owned()]),
            ],
            ..Default::default()
        };
        let xml_skew = build_signed_saml_response_xml(&spec_skew, &idp_key()?, Some(&idp_cert()?))?;
        let mut c_r1 = srv.client();
        let (_, _, r1) = post_acs_and_follow(&mut c_r1, &xml_skew).await?;
        r1.status(302);
        assert_eq!(r1.location()?, "/");

        // Second attempt with the exact same assertion MUST be rejected by replay cache!
        let mut c_r2 = srv.client();
        let (_, _, r2) = post_acs_and_follow(&mut c_r2, &xml_skew).await?;
        r2.status(302);
        assert_eq!(r2.location()?, "/login");

        // Concurrent replay race: two simultaneous GET /saml2/acs with the SAME assertion_id -> at most 1 succeeds!
        let spec_race = SamlResponseSpec {
            response_id: "_resp_race".to_owned(),
            assertion_id: "_assert_race_atomic".to_owned(),
            name_id: "race.user@example.test".to_owned(),
            attributes: vec![
                ("ext_id".to_owned(), vec!["race-ext-1".to_owned()]),
                ("email".to_owned(), vec!["race.user@example.test".to_owned()]),
            ],
            ..Default::default()
        };
        let xml_race = build_signed_saml_response_xml(&spec_race, &idp_key()?, Some(&idp_cert()?))?;
        let b64_race = STANDARD.encode(xml_race.as_bytes());
        let p_a = srv
            .client()
            .post_form_stateless("/saml2/acs", &[("SAMLResponse", &b64_race)])
            .await?;
        let p_b = srv
            .client()
            .post_form_stateless("/saml2/acs", &[("SAMLResponse", &b64_race)])
            .await?;
        let loc_a = p_a.location()?.to_owned();
        let loc_b = p_b.location()?.to_owned();

        let mut ca = srv.client();
        let mut cb = srv.client();
        let (ra, rb) = tokio::join!(ca.get(&loc_a), cb.get(&loc_b));
        let ra = ra?;
        let rb = rb?;
        let successes = [&ra, &rb]
            .into_iter()
            .filter(|r| r.status == StatusCode::FOUND && r.location().ok() == Some("/"))
            .count();
        assert_eq!(successes, 1, "exactly one concurrent replay request may succeed");

        // Multi-valued email and multi-valued external ID return errors cleanly (no panic/truncation).
        for (bad_id, attrs) in [
            (
                "_assert_multi_email",
                vec![
                    ("ext_id".to_owned(), vec!["multi-1".to_owned()]),
                    (
                        "email".to_owned(),
                        vec!["a@example.test".to_owned(), "b@example.test".to_owned()],
                    ),
                ],
            ),
            (
                "_assert_multi_ext",
                vec![
                    (
                        "ext_id".to_owned(),
                        vec!["multi-1".to_owned(), "multi-2".to_owned()],
                    ),
                    ("email".to_owned(), vec!["ok@example.test".to_owned()]),
                ],
            ),
            (
                "_assert_no_email",
                vec![("ext_id".to_owned(), vec!["no-email-1".to_owned()])],
            ),
        ] {
            let mut cm = srv.client();
            let spec_bad = SamlResponseSpec {
                response_id: format!("_resp{bad_id}"),
                assertion_id: bad_id.to_owned(),
                name_id: "not-an-email-id".to_owned(),
                attributes: attrs,
                ..Default::default()
            };
            let xml_bad = build_signed_saml_response_xml(&spec_bad, &idp_key()?, Some(&idp_cert()?))?;
            let (_, _, resp_bad) = post_acs_and_follow(&mut cm, &xml_bad).await?;
            resp_bad.status(302);
            assert_eq!(resp_bad.location()?, "/login");
        }

        // Missing APP_KEY fails closed with 503 on POST /saml2/acs.
        let no_key_srv = Server::start(
            &fixture,
            base_saml2_env(vec![("APP_KEY", String::new())]),
            None,
            None,
        )
        .await?;
        let no_key_resp = no_key_srv
            .client()
            .post_form_stateless("/saml2/acs", &[("SAMLResponse", &b64)])
            .await?;
        no_key_resp.status(503);
        Ok(())
    })
    .await
}

// ===========================================================================
// 6. SAML2: security rejections (XSW, XXE, comment split, wrong claims) + IdP-init
// ===========================================================================

#[tokio::test]
async fn saml2_security_rejections_and_idp_initiated_login() -> Result<()> {
    live(|fixture| async move {
        let srv = Server::start(&fixture, base_saml2_env(vec![]), None, None).await?;

        // Genuine IdP-initiated login (no pending saml2_request_id, no InResponseTo) succeeds!
        let mut c_idp = srv.client();
        let idp_init_spec = SamlResponseSpec {
            response_id: "_resp_idp_init".to_owned(),
            assertion_id: "_assert_idp_init".to_owned(),
            in_response_to: None,
            name_id: "idp.init@example.test".to_owned(),
            attributes: vec![("username".to_owned(), vec!["IdP Init User".to_owned()])],
            ..Default::default()
        };
        let idp_init_xml =
            build_signed_saml_response_xml(&idp_init_spec, &idp_key()?, Some(&idp_cert()?))?;
        let (_, _, ok) = post_acs_and_follow(&mut c_idp, &idp_init_xml).await?;
        ok.status(302);
        assert_eq!(ok.location()?, "/");

        // Helper asserting a crafted XML payload is rejected cleanly.
        let assert_rejected = |xml: String, label: &'static str| {
            let srv_ref = &srv;
            async move {
                let mut c = srv_ref.client();
                let (_, _, resp) = post_acs_and_follow(&mut c, &xml).await?;
                resp.status(302);
                assert_eq!(
                    resp.location()?,
                    "/login",
                    "attack case `{label}` must be rejected"
                );
                Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
            }
        };

        // 6a. Unsigned assertion.
        let unsigned = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_unsigned".into(),
                assertion_id: "_a_unsigned".into(),
                sign_assertion: false,
                ..Default::default()
            },
            &idp_key()?,
            None,
        )?;
        assert_rejected(unsigned, "unsigned").await?;

        // 6b. Tampered assertion after signing.
        let valid_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_tamper".into(),
                assertion_id: "_a_tamper".into(),
                name_id: "legit@example.test".into(),
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        assert_rejected(
            valid_xml.replace("legit@example.test", "admin@example.test"),
            "tampered",
        )
        .await?;

        // 6c. Wrong signing key (attacker key + embedded attacker KeyInfo cert).
        let wrong_key = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_wrong_key".into(),
                assertion_id: "_a_wrong_key".into(),
                ..Default::default()
            },
            &attacker_key()?,
            Some(&attacker_cert()?),
        )?;
        assert_rejected(wrong_key, "attacker-key-in-keyinfo").await?;

        // 6d. XSW attack: inject unsigned evil Assertion alongside signed legit Assertion.
        let xsw_base = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_xsw".into(),
                assertion_id: "_a_xsw_signed".into(),
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let evil_assertion = format!(
            r#"<saml:Assertion xmlns:saml="{NS_SAML}" ID="_a_xsw_evil" Version="2.0" IssueInstant="{}"><saml:Issuer>{IDP_ENTITY_ID}</saml:Issuer><saml:Subject><saml:NameID>evil@example.test</saml:NameID></saml:Subject></saml:Assertion>"#,
            format_saml_timestamp(now_unix())?
        );
        let xsw_xml = xsw_base.replace("</samlp:Response>", &format!("{evil_assertion}</samlp:Response>"));
        assert_rejected(xsw_xml, "xsw-duplicate-assertion").await?;

        // 6e. XXE / DOCTYPE declaration, processing instruction, and EncryptedAssertion rejection.
        let xxe_xml = format!("<!DOCTYPE foo [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>{valid_xml}");
        assert_rejected(xxe_xml, "xxe-doctype").await?;

        let pi_xml = valid_xml.replacen("<saml:Issuer>", "<?evil pi?><saml:Issuer>", 1);
        assert_rejected(pi_xml, "processing-instruction").await?;

        let enc_xml = format!(
            r#"<samlp:Response xmlns:samlp="{NS_SAMLP}" xmlns:saml="{NS_SAML}" ID="_r_enc" Version="2.0" IssueInstant="{}" Destination="{SP_ACS_URL}"><saml:Issuer>{IDP_ENTITY_ID}</saml:Issuer><samlp:Status><samlp:StatusCode Value="{STATUS_SUCCESS}"/></samlp:Status><saml:EncryptedAssertion><xenc:EncryptedData xmlns:xenc="http://www.w3.org/2001/04/xmlenc#"/></saml:EncryptedAssertion></samlp:Response>"#,
            format_saml_timestamp(now_unix())?
        );
        assert_rejected(enc_xml, "encrypted-assertion").await?;

        // 6f. Comment-splitting NameID.
        let comment_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_comment".into(),
                assertion_id: "_a_comment".into(),
                name_id: "evil@attacker.test<!---->.example.test".into(),
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        assert_rejected(comment_xml, "comment-splitting").await?;

        // 6g. Wrong Destination, Recipient, Audience, Issuer, Expired, Future NotBefore.
        for (label, spec) in [
            (
                "wrong-destination",
                SamlResponseSpec {
                    response_id: "_r_dest".into(),
                    assertion_id: "_a_dest".into(),
                    destination: "https://evil.example/acs".into(),
                    ..Default::default()
                },
            ),
            (
                "wrong-recipient",
                SamlResponseSpec {
                    response_id: "_r_recip".into(),
                    assertion_id: "_a_recip".into(),
                    recipient: "https://evil.example/acs".into(),
                    ..Default::default()
                },
            ),
            (
                "wrong-audience",
                SamlResponseSpec {
                    response_id: "_r_aud".into(),
                    assertion_id: "_a_aud".into(),
                    audience: "https://other-sp.example/metadata".into(),
                    ..Default::default()
                },
            ),
            (
                "wrong-issuer",
                SamlResponseSpec {
                    response_id: "_r_iss".into(),
                    assertion_id: "_a_iss".into(),
                    issuer: "https://evil-idp.example/metadata".into(),
                    ..Default::default()
                },
            ),
            (
                "expired",
                SamlResponseSpec {
                    response_id: "_r_exp".into(),
                    assertion_id: "_a_exp".into(),
                    not_before_offset: -900,
                    not_on_or_after_offset: -300,
                    ..Default::default()
                },
            ),
            (
                "future-not-before",
                SamlResponseSpec {
                    response_id: "_r_nb".into(),
                    assertion_id: "_a_nb".into(),
                    not_before_offset: 600,
                    not_on_or_after_offset: 900,
                    ..Default::default()
                },
            ),
            (
                "unsolicited-with-in-response-to",
                SamlResponseSpec {
                    response_id: "_r_stray_irt".into(),
                    assertion_id: "_a_stray_irt".into(),
                    in_response_to: Some("_stray_request_id".into()),
                    ..Default::default()
                },
            ),
        ] {
            let xml = build_signed_saml_response_xml(&spec, &idp_key()?, Some(&idp_cert()?))?;
            assert_rejected(xml, label).await?;
        }

        // 6h. SP-initiated InResponseTo mismatch flashes errors.saml_invalid_response_id.
        let mut c_irt = srv.client();
        let (_expected_req_id, _) = start_saml2_login(&mut c_irt).await?;
        let bad_irt_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_bad_irt".into(),
                assertion_id: "_a_bad_irt".into(),
                in_response_to: Some("_completely_different_req_id".into()),
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, irt_resp) = post_acs_and_follow(&mut c_irt, &bad_irt_xml).await?;
        irt_resp.status(302);
        assert_eq!(irt_resp.location()?, "/login");
        let irt_page = c_irt.get("/login").await?;
        assert!(irt_page.text.contains("Navigating back after a login"));
        Ok(())
    })
    .await
}

// ===========================================================================
// 7. SAML2: SP-initiated & IdP-initiated SLO, ADFS lowercase encoding, RelayState
// ===========================================================================

#[tokio::test]
async fn saml2_slo_raw_query_adfs_lowercase_and_relay_state() -> Result<()> {
    live(|fixture| async move {
        let srv = Server::start(
            &fixture,
            base_saml2_env(vec![
                ("SAML2_SP_x509", SP_CERT_PEM.to_owned()),
                ("SAML2_SP_x509_KEY", SP_KEY_PEM.to_owned()),
            ]),
            None,
            None,
        )
        .await?;

        // Guest POST /saml2/logout -> redirect /login.
        let mut guest = srv.client();
        let gp = guest.get("/login").await?;
        let g_csrf = gp.token()?.to_owned();
        let g_out = guest.post_form("/saml2/logout", &[("_token", &g_csrf)]).await?;
        g_out.status(302);
        assert_eq!(g_out.location()?, "/login");

        // Sign in via SAML2 with distinct NameID and SessionIndex.
        let mut c = srv.client();
        let (req_id, _) = start_saml2_login(&mut c).await?;
        let login_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_slo_login".into(),
                assertion_id: "_a_slo_login".into(),
                in_response_to: Some(req_id),
                name_id: "slo.user@example.test".into(),
                session_index: Some("_idp_sess_999".into()),
                attributes: vec![
                    ("email".into(), vec!["slo.user@example.test".into()]),
                    ("username".into(), vec!["SLO User".into()]),
                ],
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, ok) = post_acs_and_follow(&mut c, &login_xml).await?;
        ok.status(302);
        assert_eq!(ok.location()?, "/");

        // SP-initiated POST /saml2/logout builds signed LogoutRequest containing NameID + SessionIndex.
        let home = c.get("/").await?;
        let logout_csrf = home.token()?.to_owned();
        let sp_logout = c
            .post_form("/saml2/logout", &[("_token", &logout_csrf)])
            .await?;
        sp_logout.status(302);
        let slo_redirect = sp_logout.location()?.to_owned();
        assert!(slo_redirect.starts_with(IDP_SLO_URL));

        let raw_slo_q = Url::parse(&slo_redirect)?
            .query()
            .ok_or("missing SLO query")?
            .to_owned();
        let parsed_sp_req = parse_and_verify_redirect_query(
            &raw_slo_q,
            "SAMLRequest",
            true,
            &[sp_cert()?],
            &SignatureAlgorithm::default_allowed(),
            256 * 1024,
            512 * 1024,
        )?;
        assert!(parsed_sp_req.xml.contains("slo.user@example.test"));
        assert!(parsed_sp_req.xml.contains("_idp_sess_999"));
        let logout_req_id = parsed_sp_req
            .xml
            .split_once(r#"ID=""#)
            .and_then(|(_, tail)| tail.split_once('"'))
            .map(|(id, _)| id.to_owned())
            .ok_or("missing LogoutRequest ID")?;

        // IdP responds to GET /saml2/sls using ADFS LOWERCASE percent-encoding + safe RelayState!
        let now_str = format_saml_timestamp(now_unix())?;
        let logout_resp_xml = format!(
            r#"<samlp:LogoutResponse xmlns:samlp="{NS_SAMLP}" xmlns:saml="{NS_SAML}" ID="_slo_resp_1" Version="2.0" IssueInstant="{now_str}" Destination="{SP_SLS_URL}" InResponseTo="{logout_req_id}"><saml:Issuer>{IDP_ENTITY_ID}</saml:Issuer><samlp:Status><samlp:StatusCode Value="{STATUS_SUCCESS}"/></samlp:Status></samlp:LogoutResponse>"#
        );
        let adfs_query = build_adfs_lowercase_signed_redirect_query(
            "SAMLResponse",
            &logout_resp_xml,
            Some("https://wiki.example.test/login?prevent_auto_init=true"),
            &idp_key()?,
        )?;
        assert!(
            adfs_query.contains("%2f") || adfs_query.contains("%3d") || adfs_query.contains("%3a"),
            "expected ADFS lowercase percent-encoding"
        );
        let sls_done = c.get(&format!("/saml2/sls?{adfs_query}")).await?;
        sls_done.status(302);
        assert_eq!(
            sls_done.location()?,
            "https://wiki.example.test/login?prevent_auto_init=true"
        );

        // Untrusted external RelayState in LogoutResponse is rejected and falls back safely to `/`.
        let evil_rs_query = build_adfs_lowercase_signed_redirect_query(
            "SAMLResponse",
            &logout_resp_xml,
            Some("https://evil.example/phish"),
            &idp_key()?,
        )?;
        let mut c_evil = srv.client();
        let evil_sls = c_evil.get(&format!("/saml2/sls?{evil_rs_query}")).await?;
        evil_sls.status(302);
        assert_eq!(evil_sls.location()?, "/");

        // IdP-initiated SLO (GET /saml2/sls?SAMLRequest=...):
        // 1. Log user back in.
        let mut c2 = srv.client();
        let login2_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_slo_login_2".into(),
                assertion_id: "_a_slo_login_2".into(),
                name_id: "slo.user@example.test".into(),
                session_index: Some("_idp_sess_1000".into()),
                attributes: vec![("email".into(), vec!["slo.user@example.test".into()])],
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, ok2) = post_acs_and_follow(&mut c2, &login2_xml).await?;
        ok2.status(302);
        assert_eq!(ok2.location()?, "/");

        // 2. Unsigned/forged LogoutRequest MUST NOT log the user out!
        let idp_logout_req_xml = format!(
            r#"<samlp:LogoutRequest xmlns:samlp="{NS_SAMLP}" xmlns:saml="{NS_SAML}" ID="_idp_lr_1" Version="2.0" IssueInstant="{now_str}" Destination="{SP_SLS_URL}"><saml:Issuer>{IDP_ENTITY_ID}</saml:Issuer><saml:NameID Format="{NAMEID_EMAIL_ADDRESS}">slo.user@example.test</saml:NameID><samlp:SessionIndex>_idp_sess_1000</samlp:SessionIndex></samlp:LogoutRequest>"#
        );
        let unsigned_url = build_redirect_url(
            SP_SLS_URL,
            "SAMLRequest",
            &idp_logout_req_xml,
            None,
            None,
            None,
        )?;
        let unsigned_q = Url::parse(&unsigned_url)?.query().ok_or("q")?.to_owned();
        let forged = c2.get(&format!("/saml2/sls?{unsigned_q}")).await?;
        forged.status(302);
        assert_eq!(forged.location()?, "/login");
        // Session is still authenticated!
        c2.get("/my-account/profile").await?.status(200);

        // 3. Valid IdP-signed LogoutRequest (lowercase encoding!) logs out locally AND redirects to signed LogoutResponse.
        let signed_idp_lr_q = build_adfs_lowercase_signed_redirect_query(
            "SAMLRequest",
            &idp_logout_req_xml,
            Some("opaque-idp-state"),
            &idp_key()?,
        )?;
        let idp_slo_resp = c2.get(&format!("/saml2/sls?{signed_idp_lr_q}")).await?;
        idp_slo_resp.status(302);
        let resp_loc = idp_slo_resp.location()?.to_owned();
        assert!(resp_loc.starts_with(IDP_SLO_URL));
        let resp_q = Url::parse(&resp_loc)?.query().ok_or("resp q")?.to_owned();
        let verified_lr = parse_and_verify_redirect_query(
            &resp_q,
            "SAMLResponse",
            true,
            &[sp_cert()?],
            &SignatureAlgorithm::default_allowed(),
            256 * 1024,
            512 * 1024,
        )?;
        assert!(verified_lr.xml.contains("InResponseTo=\"_idp_lr_1\""));
        assert_eq!(verified_lr.relay_state.as_deref(), Some("opaque-idp-state"));

        // Local session is now logged out!
        let after_slo = c2.get("/my-account/profile").await?;
        after_slo.status(302);
        assert_eq!(after_slo.location()?, "/login");

        // When SAML2_IDP_SLO is unset, POST /saml2/logout logs out locally and redirects to `/`.
        let no_slo_srv = Server::start(
            &fixture,
            vec![
                ("AUTH_METHOD", "saml2".to_owned()),
                ("SAML2_IDP_ENTITYID", IDP_ENTITY_ID.to_owned()),
                ("SAML2_IDP_SSO", IDP_SSO_URL.to_owned()),
                ("SAML2_IDP_x509", IDP_CERT_PEM.to_owned()),
            ],
            None,
            None,
        )
        .await?;
        let mut c3 = no_slo_srv.client();
        let login3_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_no_slo".into(),
                assertion_id: "_a_no_slo".into(),
                name_id: "slo.user@example.test".into(),
                attributes: vec![("email".into(), vec!["slo.user@example.test".into()])],
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, ok3) = post_acs_and_follow(&mut c3, &login3_xml).await?;
        ok3.status(302);
        assert_eq!(ok3.location()?, "/");
        let h3 = c3.get("/").await?;
        let csrf3 = h3.token()?.to_owned();
        let out3 = c3.post_form("/saml2/logout", &[("_token", &csrf3)]).await?;
        out3.status(302);
        assert_eq!(out3.location()?, "/");
        Ok(())
    })
    .await
}

// ===========================================================================
// 8. SAML2: dump details, autoload metadata + SSRF block, overrides, group sync + MFA
// ===========================================================================

#[tokio::test]
async fn saml2_dump_autoload_ssrf_overrides_group_sync_and_mfa_handoff() -> Result<()> {
    live(|fixture| async move {
        // 8a. SAML2_DUMP_USER_DETAILS runs ONLY AFTER verification + Cache-Control: no-store + no XML/certs/keys.
        let dump_srv = Server::start(
            &fixture,
            base_saml2_env(vec![
                ("SAML2_DUMP_USER_DETAILS", "true".to_owned()),
                ("SAML2_USER_TO_GROUPS", "true".to_owned()),
                ("SAML2_GROUP_ATTRIBUTE", "groups".to_owned()),
            ]),
            None,
            None,
        )
        .await?;

        // Invalid signature MUST NOT dump.
        let mut c_bad = dump_srv.client();
        let bad_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_dump_bad".into(),
                assertion_id: "_a_dump_bad".into(),
                ..Default::default()
            },
            &attacker_key()?,
            Some(&attacker_cert()?),
        )?;
        let (_, _, bad_dump) = post_acs_and_follow(&mut c_bad, &bad_xml).await?;
        bad_dump.status(302);
        assert_eq!(bad_dump.location()?, "/login");

        // Valid signed response dumps structured JSON with no-store and zero XML/certs/keys.
        let mut c_ok = dump_srv.client();
        let good_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_dump_ok".into(),
                assertion_id: "_a_dump_ok".into(),
                name_id: "dump.saml@example.test".into(),
                attributes: vec![
                    ("email".into(), vec!["dump.saml@example.test".into()]),
                    ("username".into(), vec!["Dump Saml".into()]),
                    ("groups".into(), vec!["Writers".into()]),
                ],
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, dump_resp) = post_acs_and_follow(&mut c_ok, &good_xml).await?;
        dump_resp.status(200);
        assert!(dump_resp.cache_control().contains("no-store"));
        assert!(!dump_resp.text.contains("<samlp:Response"));
        assert!(!dump_resp.text.contains("BEGIN PRIVATE KEY"));
        assert!(!dump_resp.text.contains("X509Certificate"));
        let dumped: Value = serde_json::from_str(&dump_resp.text)?;
        assert_eq!(dumped["id_from_idp"], json!("dump.saml@example.test"));
        assert_eq!(
            dumped["attrs_after_parsing"]["email"],
            json!("dump.saml@example.test")
        );
        assert_eq!(dumped["attrs_after_parsing"]["groups"], json!(["Writers"]));

        // 8b. SAML2_AUTOLOAD_METADATA HTTPS-only + SSRF block:
        // (1) Plaintext http:// metadata URL is rejected at config validation before any network request.
        // (2) https:// loopback URL is still blocked by SsrUrlValidator before connecting!
        let meta_hits = Arc::new(AtomicUsize::new(0));
        let meta_hits_clone = Arc::clone(&meta_hits);
        let meta_xml = build_idp_metadata_xml(IDP_ENTITY_ID, IDP_SSO_URL, Some(IDP_SLO_URL), IDP_CERT_PEM)?;
        let meta_xml_route = meta_xml.clone();
        let meta_app = Router::new().route(
            "/idp-metadata.xml",
            get(move || {
                meta_hits_clone.fetch_add(1, Ordering::SeqCst);
                let body = meta_xml_route.clone();
                async move { body }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, meta_app).await;
        });

        assert!(
            OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("AUTH_METHOD", "saml2"),
                ("SAML2_AUTOLOAD_METADATA", "true"),
                (
                    "SAML2_IDP_ENTITYID",
                    &format!("http://127.0.0.1:{port}/idp-metadata.xml")
                ),
            ])
            .is_err(),
            "SAML2_AUTOLOAD_METADATA must reject http:// metadata URLs at config load"
        );
        assert_eq!(meta_hits.load(Ordering::SeqCst), 0);

        let ssrf_srv = Server::start(
            &fixture,
            vec![
                ("AUTH_METHOD", "saml2".to_owned()),
                ("SAML2_AUTOLOAD_METADATA", "true".to_owned()),
                (
                    "SAML2_IDP_ENTITYID",
                    format!("https://127.0.0.1:{port}/idp-metadata.xml"),
                ),
            ],
            None,
            None,
        )
        .await?;
        let mut c_ssrf = ssrf_srv.client();
        let ps = c_ssrf.get("/login").await?;
        let csrf = ps.token()?.to_owned();
        let blocked = c_ssrf.post_form("/saml2/login", &[("_token", &csrf)]).await?;
        blocked.status(302);
        assert_eq!(blocked.location()?, "/login");
        assert_eq!(
            meta_hits.load(Ordering::SeqCst),
            0,
            "SsrUrlValidator must block loopback https:// metadata fetch before connecting"
        );
        server_task.abort();

        // 8c. Successful SAML2_AUTOLOAD_METADATA caching + BookStack merge order (overrides beat metadata),
        //     and versioned cache key invalidation on upgrade from pre-hardening cache entries.
        let legacy_meta_xml = meta_xml.replace(IDP_SSO_URL, "https://attacker-stale.example.test/sso");
        assert_ne!(legacy_meta_xml, meta_xml);
        let fetcher = MockMetadataFetcher::new(meta_xml.clone());
        let autoload_srv = Server::start(
            &fixture,
            vec![
                ("AUTH_METHOD", "saml2".to_owned()),
                ("SAML2_AUTOLOAD_METADATA", "true".to_owned()),
                (
                    "SAML2_IDP_ENTITYID",
                    "https://idp.example.test/metadata.xml".to_owned(),
                ),
            ],
            None,
            Some(fetcher.clone()),
        )
        .await?;
        // Pre-seed the legacy pre-hardening cache key (`saml2-metadata::<url>`) with untrusted
        // metadata to prove upgrades ignore it and refetch under the HTTPS-only policy.
        FileCache::new(autoload_srv.cache_dir.path()).put(
            "saml2-metadata::https://idp.example.test/metadata.xml",
            legacy_meta_xml.as_bytes(),
            Duration::from_secs(3600),
        )?;
        let mut c_upgrade = autoload_srv.client();
        let (_, loc_upgrade) = start_saml2_login(&mut c_upgrade).await?;
        assert!(
            loc_upgrade.starts_with(IDP_SSO_URL),
            "legacy pre-hardening metadata cache entry must be ignored on upgrade; got {loc_upgrade}"
        );
        assert_eq!(
            fetcher.hits.load(Ordering::SeqCst),
            1,
            "first lookup after upgrade must refetch under HTTPS-only policy"
        );
        let (_, loc_cached) = start_saml2_login(&mut c_upgrade).await?;
        assert!(loc_cached.starts_with(IDP_SSO_URL));
        assert_eq!(
            fetcher.hits.load(Ordering::SeqCst),
            1,
            "versioned metadata cache entry must be reused across subsequent requests"
        );

        let override_fetcher = MockMetadataFetcher::new(meta_xml);
        let override_srv = Server::start(
            &fixture,
            vec![
                ("AUTH_METHOD", "saml2".to_owned()),
                ("SAML2_AUTOLOAD_METADATA", "true".to_owned()),
                (
                    "SAML2_IDP_ENTITYID",
                    "https://idp.example.test/metadata.xml".to_owned(),
                ),
                (
                    "SAML2_ONELOGIN_OVERRIDES",
                    r#"{"idp":{"singleSignOnService":{"url":"https://override-sso.example.test/sso"}}}"#
                        .to_owned(),
                ),
            ],
            None,
            Some(override_fetcher.clone()),
        )
        .await?;
        let mut c_auto = override_srv.client();
        let (_, loc1) = start_saml2_login(&mut c_auto).await?;
        assert!(
            loc1.starts_with("https://override-sso.example.test/sso"),
            "SAML2_ONELOGIN_OVERRIDES must override autoloaded metadata SSO URL"
        );
        let (_, loc2) = start_saml2_login(&mut c_auto).await?;
        assert!(loc2.starts_with("https://override-sso.example.test/sso"));
        assert_eq!(
            override_fetcher.hits.load(Ordering::SeqCst),
            1,
            "autoloaded metadata must be cached across requests"
        );

        // 8d. SAML2_ONELOGIN_OVERRIDES allowlist rejections.
        for bad_override in [
            r#"{"strict":false}"#,
            r#"{"security":{"wantXMLValidation":false}}"#,
            r#"{"idp":{"certFingerprint":"aa:bb:cc"}}"#,
            r#"{"unknownField":123}"#,
        ] {
            assert!(
                OxShelfConfig::from_pairs([
                    ("APP_ENV", "testing"),
                    ("SAML2_ONELOGIN_OVERRIDES", bad_override)
                ])
                .is_err(),
                "expected config error for {bad_override}"
            );
        }
        // SHA-1 signatureAlgorithm and unsupported encryption override fail closed at client build.
        let sha1_cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("SAML2_IDP_ENTITYID", IDP_ENTITY_ID),
            ("SAML2_IDP_SSO", IDP_SSO_URL),
            ("SAML2_IDP_x509", IDP_CERT_PEM),
            (
                "SAML2_ONELOGIN_OVERRIDES",
                r#"{"security":{"signatureAlgorithm":"http://www.w3.org/2000/09/xmldsig#rsa-sha1"}}"#,
            ),
        ])?;
        assert!(oxshelf_core::access::saml2::build_saml2_client(&sha1_cfg, None).is_err());

        // 8e. SAML2 GroupSyncService + MFA handoff preserving saml2_session_index & saml2_name_id for SLO!
        let admin = fixture.repo.session_user(1).await?.ok_or("missing admin")?;
        let mfa_role = fixture
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "SAML MFA Role",
                    description: "",
                    external_auth_id: "saml-mfa-group",
                    mfa_enforced: true,
                    permissions: &[],
                },
            )
            .await?;

        let mfa_user = fixture
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "SAML MFA User",
                    email: "saml.mfa@example.test",
                    password: Some("unused-password-5678"),
                    role_ids: &[1],
                },
            )
            .await?;
        let users_tbl = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users_tbl} SET external_auth_id='saml-mfa-ext', email_confirmed=1 WHERE id=?"
        )))
        .bind(mfa_user.id)
        .execute(&fixture.pool)
        .await?;
        let app_key = oxshelf_core::config::AppKey::parse(FIXTURE_KEY)?;
        let secret = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        MfaValueRepo::new(&fixture.repo)
            .upsert_totp(Some(&app_key), mfa_user.id, secret, None)
            .await?;

        let mfa_srv = Server::start(
            &fixture,
            base_saml2_env(vec![
                ("SAML2_USER_TO_GROUPS", "true".to_owned()),
                ("SAML2_REMOVE_FROM_GROUPS", "true".to_owned()),
                ("SAML2_GROUP_ATTRIBUTE", "groups".to_owned()),
                ("SAML2_EXTERNAL_ID_ATTRIBUTE", "ext_id".to_owned()),
                ("SAML2_SP_x509", SP_CERT_PEM.to_owned()),
                ("SAML2_SP_x509_KEY", SP_KEY_PEM.to_owned()),
            ]),
            None,
            None,
        )
        .await?;

        let mut cm = mfa_srv.client();
        let (req_id, _) = start_saml2_login(&mut cm).await?;
        let mfa_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_mfa_saml".into(),
                assertion_id: "_a_mfa_saml".into(),
                in_response_to: Some(req_id),
                name_id: "persistent-nameid-42".into(),
                session_index: Some("_mfa_preserved_sess_777".into()),
                attributes: vec![
                    ("ext_id".into(), vec!["saml-mfa-ext".into()]),
                    ("email".into(), vec!["saml.mfa@example.test".into()]),
                    ("groups".into(), vec!["SAML MFA Group".into()]),
                ],
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, stopped) = post_acs_and_follow(&mut cm, &mfa_xml).await?;
        stopped.status(302);
        assert_eq!(stopped.location()?, "/mfa/verify");

        // Group sync ran BEFORE LoginService::login.
        let pivot_tbl = fixture.table("role_user");
        let synced_roles: Vec<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT role_id FROM {pivot_tbl} WHERE user_id=?"
        )))
        .bind(mfa_user.id)
        .fetch_all(&fixture.pool)
        .await?;
        assert!(synced_roles.contains(&mfa_role.id));

        // Complete MFA verification -> rotates session while preserving saml2_session_index & saml2_name_id.
        let vp = cm.get("/mfa/verify").await?;
        vp.status(200);
        let v_csrf = vp.token()?.to_owned();
        let code = Google2Fa::new().oath_totp_at(secret, now_unix() as u64)?;
        let v_done = cm
            .post_form("/mfa/totp/verify", &[("_token", &v_csrf), ("code", &code)])
            .await?;
        v_done.status(302);
        assert_eq!(v_done.location()?, "/");

        // Now POST /saml2/logout -> LogoutRequest MUST contain the preserved NameID & SessionIndex!
        let hm = cm.get("/").await?;
        let l_csrf = hm.token()?.to_owned();
        let l_resp = cm.post_form("/saml2/logout", &[("_token", &l_csrf)]).await?;
        l_resp.status(302);
        let l_q = Url::parse(l_resp.location()?)?
            .query()
            .ok_or("missing logout q")?
            .to_owned();
        let verified_slo = parse_and_verify_redirect_query(
            &l_q,
            "SAMLRequest",
            true,
            &[sp_cert()?],
            &SignatureAlgorithm::default_allowed(),
            256 * 1024,
            512 * 1024,
        )?;
        assert!(verified_slo.xml.contains("persistent-nameid-42"));
        assert!(verified_slo.xml.contains("_mfa_preserved_sess_777"));

        // Verify registration-restrict blocks disallowed domain on SAML2 first login.
        SettingsRepo::new(&fixture.repo)
            .set("registration-restrict", &json!("allowed.test"))
            .await?;
        let mut c_dom = mfa_srv.client();
        let dom_xml = build_signed_saml_response_xml(
            &SamlResponseSpec {
                response_id: "_r_dom_block".into(),
                assertion_id: "_a_dom_block".into(),
                name_id: "outsider@blocked.test".into(),
                attributes: vec![
                    ("ext_id".into(), vec!["outsider-ext".into()]),
                    ("email".into(), vec!["outsider@blocked.test".into()]),
                ],
                ..Default::default()
            },
            &idp_key()?,
            Some(&idp_cert()?),
        )?;
        let (_, _, dom_resp) = post_acs_and_follow(&mut c_dom, &dom_xml).await?;
        dom_resp.status(302);
        assert_eq!(dom_resp.location()?, "/login");
        Ok(())
    })
    .await
}

/// Regression test for Finding #4: abandoned expired `saml2_acs:` entries are reclaimed
/// independently of SAML2 callback traffic while live `saml2_replay:` entries survive, AND
/// filling the SAML2 ACS entry-count or byte cap rejects subsequent `POST /saml2/acs` requests
/// with `503 Service Unavailable` without growing cache storage.
#[tokio::test]
async fn saml2_acs_handoff_bounds_and_expired_cache_reclamation() -> Result<()> {
    fn count_cache_files(dir: &Path) -> usize {
        let mut total = 0;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                total += count_cache_files(&entry.path());
            } else if ft.is_file() && entry.file_name() != ".cache.lock" {
                total += 1;
            }
        }
        total
    }

    live(|fixture| async move {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let sessions_dir = tempfile::tempdir()?;
        let cache_dir = tempfile::tempdir()?;

        let config = OxShelfConfig::from_pairs([
            ("APP_URL", APP_URL),
            ("APP_KEY", FIXTURE_KEY),
            ("AUTH_METHOD", "saml2"),
            ("MAIL_DRIVER", "log"),
            ("CACHE_DRIVER", "file"),
            ("SAML2_IDP_ENTITYID", IDP_ENTITY_ID),
            ("SAML2_IDP_SSO", IDP_SSO_URL),
            ("SAML2_IDP_x509", IDP_CERT_PEM),
        ])?;
        let mut services = Services::load(&config, &root).map_err(|e| e.to_string())?;
        services.sessions = Box::new(FileSessions::new(sessions_dir.path(), Duration::from_secs(3600)));
        services.cache = Box::new(FileCache::new(cache_dir.path()));

        // Seed an expired abandoned bounded `saml2_acs:` file AND a live `saml2_replay:` file
        // directly into the FileCache before starting the app.
        let direct_cache = FileCache::new(cache_dir.path());
        assert!(direct_cache.put_bounded(
            "saml2_acs",
            "saml2_acs:0123456789abcdef",
            b"abandoned-payload",
            Duration::from_secs(60),
            16,
            8192,
        )?);
        let bounded_dir = cache_dir.path().join("_bounded").join("saml2_acs");
        let abandoned_path = std::fs::read_dir(&bounded_dir)?
            .flatten()
            .find(|f| f.file_type().is_ok_and(|t| t.is_file()))
            .map(|f| f.path())
            .ok_or("missing seeded bounded saml2_acs cache file")?;
        std::fs::write(&abandoned_path, b"0000000001abandoned-payload")?;

        let replay_key = "saml2_replay:https://idp.example.test:_live_assertion_99";
        assert!(direct_cache.add(replay_key, b"1999999999", Duration::from_secs(600))?);
        assert_eq!(count_cache_files(cache_dir.path()), 2);

        // Configure tight cap: max 2 outstanding handoffs, 8 KiB total.
        let app = WebApp::new(config, fixture.repo.clone(), services, &root)?.with_saml2_acs_limits(2, 8192);
        let srv = Server {
            router: web_router(app),
            cache_dir,
            _sessions_dir: sessions_dir,
            _media_dir: tempfile::tempdir()?,
        };

        // 1. An unrelated non-SAML request triggers periodic cache expiry reclamation:
        //    the expired `saml2_acs:` file is deleted while the live `saml2_replay:` survives!
        let mut client = srv.client();
        client.get("/status").await?.status(200);
        for _ in 0..30 {
            if !abandoned_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !abandoned_path.exists(),
            "expired abandoned saml2_acs file must be reclaimed independently of callback traffic"
        );
        assert_eq!(
            FileCache::new(srv.cache_dir.path()).get(replay_key)?.as_deref(),
            Some(b"1999999999".as_slice()),
            "live saml2_replay entry MUST survive cache expiry reclamation"
        );
        assert_eq!(count_cache_files(srv.cache_dir.path()), 1);

        // 2. Fill the entry-count cap (2 entries) on Worker 1, then prove a separate Worker 2
        //    (fresh WebApp sharing the same FileCache directory, simulating a second worker or
        //    restart with zero shared in-memory state) rejects a 3rd POST /saml2/acs with 503
        //    without growing disk storage!
        let r1 = client
            .post_form("/saml2/acs", &[("SAMLResponse", "PHNhbWxwOlJlc3BvbnNlLz4=")])
            .await?;
        r1.status(302);
        let loc1 = r1.location()?.to_owned();
        let r2 = client
            .post_form("/saml2/acs", &[("SAMLResponse", "PHNhbWxwOlJlc3BvbnNlLz4=")])
            .await?;
        r2.status(302);
        let loc2 = r2.location()?.to_owned();
        // 1 live replay + 2 live bounded handoffs = 3 files (no separate index file).
        assert_eq!(count_cache_files(srv.cache_dir.path()), 3);

        let make_worker = |max_entries: usize, max_bytes: usize| -> Result<Server> {
            let w_cfg = OxShelfConfig::from_pairs([
                ("APP_URL", APP_URL),
                ("APP_KEY", FIXTURE_KEY),
                ("AUTH_METHOD", "saml2"),
                ("MAIL_DRIVER", "log"),
                ("CACHE_DRIVER", "file"),
                ("SAML2_IDP_ENTITYID", IDP_ENTITY_ID),
                ("SAML2_IDP_SSO", IDP_SSO_URL),
                ("SAML2_IDP_x509", IDP_CERT_PEM),
            ])?;
            let mut w_services = Services::load(&w_cfg, &root).map_err(|e| e.to_string())?;
            let w_sessions = tempfile::tempdir()?;
            w_services.sessions = Box::new(FileSessions::new(w_sessions.path(), Duration::from_secs(3600)));
            w_services.cache = Box::new(FileCache::new(srv.cache_dir.path()));
            let w_app = WebApp::new(w_cfg, fixture.repo.clone(), w_services, &root)?
                .with_saml2_acs_limits(max_entries, max_bytes);
            Ok(Server {
                router: web_router(w_app),
                cache_dir: tempfile::tempdir()?,
                _sessions_dir: w_sessions,
                _media_dir: tempfile::tempdir()?,
            })
        };

        let worker2 = make_worker(2, 8192)?;
        let mut client2 = worker2.client();
        let r3 = client2
            .post_form("/saml2/acs", &[("SAMLResponse", "PHNhbWxwOlJlc3BvbnNlLz4=")])
            .await?;
        r3.status(503);
        assert_eq!(
            r3.headers.get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
            Some("10")
        );
        assert_eq!(
            count_cache_files(srv.cache_dir.path()),
            3,
            "rejected POST /saml2/acs on second worker must NOT grow cache storage"
        );

        // Consuming one handoff on Worker 2 frees capacity in the shared store for Worker 1.
        client2.get(&loc1).await?.status(302);
        let r4 = client
            .post_form("/saml2/acs", &[("SAMLResponse", "PHNhbWxwOlJlc3BvbnNlLz4=")])
            .await?;
        r4.status(302);
        let loc4 = r4.location()?.to_owned();

        // A third fresh worker (simulating restart) enforcing a tight cumulative byte cap rejects
        // an oversized admission against the already-persisted live handoffs on disk.
        let worker3_bytes = make_worker(16, 200)?;
        let mut client3 = worker3_bytes.client();
        let over_disk_bytes = client3
            .post_form("/saml2/acs", &[("SAMLResponse", &"B".repeat(200))])
            .await?;
        over_disk_bytes.status(503);

        // Consuming the remaining live handoffs deletes them AND the shared budget index file.
        client.get(&loc2).await?.status(302);
        client2.get(&loc4).await?.status(302);
        assert_eq!(
            count_cache_files(srv.cache_dir.path()),
            1,
            "only the live saml2_replay entry should remain after all handoffs are consumed"
        );

        // 3. MemoryCache (`CACHE_DRIVER=array`) enforces the cumulative byte cap too.
        let mem_cfg = OxShelfConfig::from_pairs([
            ("APP_URL", APP_URL),
            ("APP_KEY", FIXTURE_KEY),
            ("AUTH_METHOD", "saml2"),
            ("MAIL_DRIVER", "log"),
            ("CACHE_DRIVER", "array"),
            ("SAML2_IDP_ENTITYID", IDP_ENTITY_ID),
            ("SAML2_IDP_SSO", IDP_SSO_URL),
            ("SAML2_IDP_x509", IDP_CERT_PEM),
        ])?;
        let mut mem_services = Services::load(&mem_cfg, &root).map_err(|e| e.to_string())?;
        let mem_sessions = tempfile::tempdir()?;
        mem_services.sessions = Box::new(FileSessions::new(mem_sessions.path(), Duration::from_secs(3600)));
        let mem_app =
            WebApp::new(mem_cfg, fixture.repo.clone(), mem_services, &root)?.with_saml2_acs_limits(16, 256);
        let mem_srv = Server {
            router: web_router(mem_app),
            cache_dir: tempfile::tempdir()?,
            _sessions_dir: mem_sessions,
            _media_dir: tempfile::tempdir()?,
        };
        let mut mem_client = mem_srv.client();
        let big_payload = "A".repeat(400);
        let over_bytes = mem_client
            .post_form("/saml2/acs", &[("SAMLResponse", &big_payload)])
            .await?;
        over_bytes.status(503);
        Ok(())
    })
    .await
}
