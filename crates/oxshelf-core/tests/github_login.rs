//! Strict parsing and configuration tests for GitHub sign-in and operator recovery.

use oxshelf_core::config::{ConfigError, OxShelfConfig};

const GITHUB: [(&str, &str); 3] = [
    ("APP_URL", "https://wiki.example.test"),
    ("GITHUB_APP_ID", "github-test-id"),
    ("GITHUB_APP_SECRET", "github-test-secret"),
];
const KEY: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn configuration_validates_the_org_list_and_recheck_interval() {
    for invalid in [
        "",
        " ",
        "a",
        "a:",
        ":1",
        "a:1,,b:2",
        "a:1,",
        "a_b:1",
        "é:1",
        "-a:1",
        "a-:1",
        "a--b:1",
        "abcdefghijklmnopqrstuvwxyzabcdefghijklmn:1",
        "a:0",
        "a:-1",
        "a:+1",
        "a:01",
        "a: 1",
        "a:1:2",
        "a:18446744073709551616",
        "a:1,b:1",
        "a:1,a:1,a:1,a:1,a:1,a:1,a:1,a:1,a:1,a:1,a:1",
    ] {
        assert!(
            matches!(
                OxShelfConfig::from_pairs(GITHUB.into_iter().chain([("GITHUB_ALLOWED_ORGS", invalid)])),
                Err(ConfigError::Invalid("GITHUB_ALLOWED_ORGS"))
            ),
            "{invalid}"
        );
    }
    let valid = OxShelfConfig::from_pairs(GITHUB.into_iter().chain([(
        "GITHUB_ALLOWED_ORGS",
        " Acme-Docs:1000001, acme-docs:1000001, max:18446744073709551615 ",
    )]))
    .unwrap();
    let orgs = valid.social().github_allowed_orgs();
    assert_eq!(orgs.len(), 2);
    assert_eq!(orgs[0].name(), "acme-docs");
    assert_eq!(orgs[1].id(), u64::MAX);
    assert_eq!(valid.social().github_org_recheck_minutes(), 480);

    for invalid in ["", "4", "10081", "5.5", "-5", "+5", "invalid"] {
        assert!(
            matches!(
                OxShelfConfig::from_pairs([("APP_ENV", "local"), ("GITHUB_ORG_RECHECK_MINUTES", invalid)]),
                Err(ConfigError::Invalid("GITHUB_ORG_RECHECK_MINUTES"))
            ),
            "{invalid}"
        );
    }
    for good in ["5", "10080"] {
        assert!(
            OxShelfConfig::from_pairs([("APP_ENV", "local"), ("GITHUB_ORG_RECHECK_MINUTES", good)]).is_ok()
        );
    }
}

#[test]
fn configuration_requires_an_exclusive_standard_github_driver_and_key() {
    for key in ["APP_URL", "GITHUB_APP_ID", "GITHUB_APP_SECRET"] {
        let partial = GITHUB
            .into_iter()
            .filter(|(candidate, _)| *candidate != key)
            .chain([("APP_ENV", "local")]);
        assert!(
            OxShelfConfig::from_pairs(
                partial
                    .clone()
                    .chain([("GITHUB_ALLOWED_ORGS", "acme-docs:1000001"),])
            )
            .is_err()
        );
        assert!(
            OxShelfConfig::from_pairs(partial.chain([("GITHUB_LOGIN_ONLY", "true"), ("APP_KEY", KEY),]))
                .is_err()
        );
    }
    for invalid in [
        vec![],
        vec![("APP_KEY", "bad")],
        vec![("APP_KEY", KEY), ("AUTH_METHOD", "oidc")],
        vec![
            ("APP_KEY", KEY),
            ("GOOGLE_APP_ID", "google-test-id"),
            ("GOOGLE_APP_SECRET", "google-test-secret"),
        ],
    ] {
        assert!(
            OxShelfConfig::from_pairs(
                GITHUB
                    .into_iter()
                    .chain([("GITHUB_LOGIN_ONLY", "true")])
                    .chain(invalid)
            )
            .is_err()
        );
    }
    let config = OxShelfConfig::from_pairs(GITHUB.into_iter().chain([
        ("GITHUB_LOGIN_ONLY", "true"),
        ("APP_KEY", KEY),
        ("AUTH_AUTO_INITIATE", "true"),
    ]))
    .unwrap();
    assert!(config.should_auto_initiate());
}

#[test]
fn the_refusal_event_stays_out_of_the_bookstack_catalog() {
    use oxshelf_core::activity::ActivityType;
    assert!(!ActivityType::all().contains(&ActivityType::AUTH_LOGIN_REFUSED));
    assert!(ActivityType::all().contains(&ActivityType::AUTH_LOGIN));
}
