//! Live OxShelf report for the pinned BookStack permission scenarios.

#[path = "../tests/permission_scenarios/cases.rs"]
mod cases;
#[path = "../tests/common/fixture.rs"]
mod fixture;
#[path = "../tests/permission_scenarios/probe.rs"]
mod probe;

use std::{collections::BTreeMap, env, io};

use fixture::{Fixture, Result};
use oxshelf_core::{
    permissions::Permission::{PageViewAll as All, PageViewOwn as Own},
    schema::TablePrefix,
};
use probe::{
    Mutation::*,
    Owner::*,
    Scenario,
    ScenarioRole::{RoleA, RoleB},
    Scope::{Book as B, Chapter as C, Page as P},
    run,
};

macro_rules! table {
    ($($group:ident { $($name:ident => ($first:expr, $second:expr, $steps:expr, $visible:expr);)+ })+) => {
        const SCENARIOS: &[(&str, Scenario)] = &[
            $($((concat!(stringify!($group), "::", stringify!($name)), Scenario {
                first: $first,
                second: $second,
                steps: $steps,
                visible: $visible,
            }),)+)+
        ];
    };
}

cases::scenarios!(table);

#[tokio::main]
async fn main() -> Result {
    let url = env::var("TEST_MYSQL_URL")?;
    let prefix = env::var("DB_TABLE_PREFIX")?;
    if prefix != "ox_" {
        return Err("this runner requires DB_TABLE_PREFIX=ox_".into());
    }
    let fixture = Fixture::connect(&url, TablePrefix::new(&prefix)?).await?;
    let (database, account, tables): (String, String, i64) = sqlx::query_as(
        "SELECT DATABASE(), SUBSTRING_INDEX(CURRENT_USER(), '@', 1),
         (SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE())",
    )
    .fetch_one(&fixture.pool)
    .await?;
    if database != "oxshelf" || account != "candidate" || tables != 0 {
        return Err("this runner requires the empty oxshelf fixture database and candidate account".into());
    }

    let mut report = BTreeMap::new();
    for (name, scenario) in SCENARIOS {
        fixture.install().await?;
        let result = run(&fixture, *scenario).await;
        fixture.cleanup().await?;
        let observation = result.map_err(|err| format!("{name}: {err}"))?;
        if report.insert(name, observation).is_some() {
            return Err(format!("duplicate scenario: {name}").into());
        }
    }
    // Leave only the clean baseline for the schema check.
    fixture.install().await?;
    serde_json::to_writer_pretty(io::stdout().lock(), &report)?;
    println!();
    Ok(())
}
