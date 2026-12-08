//! BookStack v26.09.3 permission scenario fixtures, adapted under MIT (see NOTICE).

#[path = "permission_scenarios/cases.rs"]
mod cases;
mod common;
#[path = "permission_scenarios/probe.rs"]
mod probe;

use std::{collections::BTreeMap, sync::OnceLock};

use common::{Result, fixture, live};
use oxshelf_core::permissions::Permission::{PageViewAll as All, PageViewOwn as Own};
use probe::{
    Mutation::*,
    Observation,
    Owner::*,
    Scenario,
    ScenarioRole::{RoleA, RoleB},
    Scope::{Book as B, Chapter as C, Page as P},
    run,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ExpectedFixture {
    generated_by: FixtureProvenance,
    scenarios: BTreeMap<String, Observation>,
}

#[derive(Deserialize)]
struct FixtureProvenance {
    generator: String,
    php: String,
    packages: BTreeMap<String, String>,
}

fn expected_fixture() -> Result<&'static ExpectedFixture> {
    static FIXTURE: OnceLock<std::result::Result<ExpectedFixture, String>> = OnceLock::new();
    match FIXTURE.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../conformance/bookstack/permission-scenarios.expected.json"
        ))
        .map_err(|error| error.to_string())
    }) {
        Ok(fixture) => Ok(fixture),
        Err(error) => Err(format!("failed to parse committed PHP permission fixture: {error}").into()),
    }
}

#[test]
fn committed_php_permission_fixture_has_35_scenarios_and_provenance() -> Result {
    let fixture = expected_fixture()?;
    assert_eq!(fixture.scenarios.len(), 35);
    assert_eq!(
        fixture.generated_by.generator,
        "conformance/bookstack/regenerate-baseline.sh"
    );
    assert!(fixture.generated_by.php.starts_with("8.4."));
    assert_eq!(
        fixture
            .generated_by
            .packages
            .get("bookstackapp/bookstack")
            .map(String::as_str),
        Some(oxshelf_core::schema::BOOKSTACK_TAG.trim_start_matches('v'))
    );
    Ok(())
}

macro_rules! tests {
    ($($group:ident { $($name:ident => ($first:expr, $second:expr, $steps:expr, $visible:expr);)+ })+) => {
        $(mod $group {
            use super::*;

            $(
                #[tokio::test]
                async fn $name() -> Result {
                    live(|f| async move {
                        let case_id = concat!(stringify!($group), "::", stringify!($name));
                        let expected = expected_fixture()?
                            .scenarios
                            .get(case_id)
                            .ok_or_else(|| format!("missing committed PHP fixture case {case_id}"))?;
                        let scenario = Scenario {
                            first: $first,
                            second: $second,
                            steps: $steps,
                            visible: $visible,
                        };
                        let has_second = scenario.second.is_some();
                        let report = run(&f, scenario).await?;
                        assert_eq!(report.func_view, expected.func_view, "{case_id}: direct check vs PHP fixture");
                        assert_eq!(report.query_view, expected.query_view, "{case_id}: SQL visibility vs PHP fixture");
                        assert_eq!(report.expected_visible, expected.expected_visible, "{case_id}: expected visibility vs PHP fixture");
                        assert_eq!(report.joint_statuses, expected.joint_statuses, "{case_id}: joint_statuses vs PHP fixture");
                        assert_eq!(report.joint_statuses.len(), 5 + usize::from(has_second), "{case_id}: joint role count");
                        assert_eq!(report.joint_statuses.first(), Some(&("Admin".to_owned(), 3, true)), "{case_id}: Admin status");
                        let mode: String = sqlx::query_scalar("SELECT @@SESSION.sql_mode")
                            .fetch_one(&f.pool)
                            .await?;
                        assert!(mode.contains("ONLY_FULL_GROUP_BY"));
                        Ok(())
                    }).await
                }
            )+
        })+
    };
}

cases::scenarios!(tests);
