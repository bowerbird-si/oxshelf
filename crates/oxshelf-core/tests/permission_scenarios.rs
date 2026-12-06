//! BookStack v26.09.3 permission scenario fixtures, adapted under MIT (see NOTICE).

#[path = "permission_scenarios/cases.rs"]
mod cases;
mod common;
#[path = "permission_scenarios/probe.rs"]
mod probe;

use common::{Result, fixture, live};
use oxshelf_core::permissions::Permission::{PageViewAll as All, PageViewOwn as Own};
use probe::{
    Owner::*,
    Scenario,
    Scope::{Book as B, Chapter as C, Page as P},
    run,
};

macro_rules! tests {
    ($($group:ident { $($name:ident => ($first:expr, $second:expr, $owner:expr, $rules:expr, $visible:expr);)+ })+) => {
        $(mod $group {
            use super::*;

            $(
                #[tokio::test]
                async fn $name() -> Result {
                    live(|f| async move {
                        let scenario = Scenario {
                            first: $first,
                            second: $second,
                            owner: $owner,
                            rules: $rules,
                            visible: $visible,
                        };
                        let has_second = scenario.second.is_some();
                        let report = run(&f, scenario).await?;
                        assert_eq!(report.func_view, report.expected_visible, "direct check");
                        assert_eq!(report.query_view, report.expected_visible, "SQL visibility");
                        assert_eq!(report.joint_statuses.len(), 5 + usize::from(has_second));
                        assert_eq!(report.joint_statuses.first(), Some(&("Admin".to_owned(), 3, true)));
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
