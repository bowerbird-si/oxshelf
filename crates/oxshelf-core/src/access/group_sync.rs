//! External IdP group-to-role synchronization matching BookStack `GroupSyncService.php`
//! with strict byte equality and ASCII-only lowercasing (ADR 0009 §9).

use std::collections::BTreeSet;

use sqlx::AssertSqlSafe;

use crate::{
    DomainError, DomainResult,
    access::php_trim,
    activity::{ActivityDetail, ActivityType},
    permissions::JointPermissionBuilder,
    repository::Repository,
    settings::SettingsRepo,
};

/// Result of synchronizing a user's roles from IdP groups.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GroupSyncResult {
    /// Role IDs matched directly against the provided IdP group names.
    pub matched_role_ids: Vec<u32>,
    /// Final assigned role IDs after applying detach/keep and default-role rules.
    pub assigned_role_ids: Vec<u32>,
    /// True when sync granted the built-in `admin` role.
    pub granted_admin: bool,
    /// True when sync stripped the `admin` role from the last remaining administrator.
    pub removed_last_admin: bool,
}

/// Normalizes a single IdP group name or fallback role display name:
/// ASCII lowercase + PHP trim (`" \t\n\r\0\x0B"`) + ASCII space to hyphen.
pub fn normalize_group_name(name: &str) -> String {
    php_trim(&name.to_ascii_lowercase()).replace(' ', "-")
}

/// Splits a role's `external_auth_id` on commas NOT immediately preceded by `\`,
/// trims each entry with PHP `trim`, and unescapes `\,` -> `,` while preserving internal spaces.
pub fn parse_role_external_auth_id(external_id: &str) -> Vec<String> {
    let lower = external_id.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b',' && (idx == 0 || bytes[idx - 1] != b'\\') {
            parts.push(&lower[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&lower[start..]);

    parts
        .into_iter()
        .map(|part| php_trim(part).replace("\\,", ","))
        .collect()
}

/// Checks whether a role matches any pre-normalized IdP group name using strict byte equality.
///
/// Uses `external_auth_id` when PHP-truthy (preserving spaces per BookStack), otherwise falls back
/// to `normalize_group_name(display_name)`. Like `if ($role->external_auth_id)`, the strings `""`
/// and `"0"` count as unset.
pub fn role_matches_group_names(
    role_external_auth_id: &str,
    role_display_name: Option<&str>,
    normalized_groups: &[String],
) -> bool {
    if !matches!(role_external_auth_id, "" | "0") {
        parse_role_external_auth_id(role_external_auth_id)
            .iter()
            .any(|entry| {
                normalized_groups
                    .iter()
                    .any(|group| group.as_bytes() == entry.as_bytes())
            })
    } else {
        let role_name = normalize_group_name(role_display_name.unwrap_or_default());
        normalized_groups
            .iter()
            .any(|group| group.as_bytes() == role_name.as_bytes())
    }
}

/// Synchronizes external IdP group names (LDAP, OIDC, SAML2) to BookStack roles.
pub struct GroupSyncService<'a>(pub(crate) &'a Repository);

#[derive(sqlx::FromRow)]
struct RoleMatchRow {
    id: u32,
    display_name: Option<String>,
    system_name: String,
    external_auth_id: String,
}
crate::db::row_projection!(RoleMatchRow {
    id,
    display_name,
    system_name,
    external_auth_id,
});

impl<'a> GroupSyncService<'a> {
    /// Creates a group sync service bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Synchronizes `user_id`'s roles against `groups` in a single transaction.
    ///
    /// When `detach_existing` is `true`, replaces all roles with matched roles and attaches
    /// the configured default registration role if present. When `false`, adds matched roles
    /// without detaching existing memberships.
    pub async fn sync_user_with_found_groups(
        &self,
        user_id: u32,
        groups: &[String],
        detach_existing: bool,
    ) -> DomainResult<GroupSyncResult> {
        let normalized_groups: Vec<String> = groups.iter().map(|g| normalize_group_name(g)).collect();

        let mut tx = self.0.begin_domain().await?;

        let users_table = self.0.table("users");
        let user_name: String = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT name FROM {users_table} WHERE id=? FOR UPDATE"
        )))
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DomainError::NotFound)?;

        let roles_table = self.0.table("roles");
        let roles: Vec<RoleMatchRow> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id, display_name, system_name, external_auth_id FROM {roles_table} ORDER BY id"
        )))
        .fetch_all(&mut *tx)
        .await?;

        let admin_role_id = roles
            .iter()
            .find(|role| role.system_name == "admin")
            .map(|role| role.id);

        let mut matched = BTreeSet::new();
        for role in &roles {
            if role_matches_group_names(
                &role.external_auth_id,
                role.display_name.as_deref(),
                &normalized_groups,
            ) {
                matched.insert(role.id);
            }
        }

        let pivot = self.0.table("role_user");
        let current_vec: Vec<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT role_id FROM {pivot} WHERE user_id=? FOR UPDATE"
        )))
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await?;
        let current: BTreeSet<u32> = current_vec.into_iter().collect();

        let mut final_roles = if detach_existing {
            let mut next = matched.clone();
            // Same rule as standard and external registration: a system role (`admin`,
            // `public`) is never attached as the default registration role.
            if let Some(default_role) = SettingsRepo::new(self.0)
                .registration_roles(&mut tx)
                .await?
                .effective
                && roles
                    .iter()
                    .any(|r| r.id == default_role && r.system_name.is_empty())
            {
                next.insert(default_role);
            }
            next
        } else {
            let mut next = current.clone();
            next.extend(matched.iter().copied());
            next
        };

        let granted_admin =
            admin_role_id.is_some_and(|aid| !current.contains(&aid) && final_roles.contains(&aid));
        if granted_admin {
            log::warn!("Group sync granted the admin role to user_id={user_id}");
        }

        let mut removed_last_admin = false;
        if let Some(aid) = admin_role_id
            && current.contains(&aid)
            && !final_roles.contains(&aid)
        {
            let admin_users: Vec<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT user_id FROM {pivot} WHERE role_id=? FOR UPDATE"
            )))
            .bind(aid)
            .fetch_all(&mut *tx)
            .await?;
            if admin_users.as_slice() == [user_id] {
                removed_last_admin = true;
                log::warn!(
                    "Group sync removed the admin role from the last administrator (user_id={user_id})"
                );
            }
        }

        let changed_roles: BTreeSet<u32> = current.symmetric_difference(&final_roles).copied().collect();

        if detach_existing {
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {pivot} WHERE user_id=?")))
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            for &role_id in &final_roles {
                crate::db::query(AssertSqlSafe(format!(
                    "INSERT INTO {pivot} (user_id, role_id) VALUES (?, ?)"
                )))
                .bind(user_id)
                .bind(role_id)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            for &role_id in matched.difference(&current) {
                crate::db::query(AssertSqlSafe(format!(
                    "INSERT INTO {pivot} (user_id, role_id) VALUES (?, ?)"
                )))
                .bind(user_id)
                .bind(role_id)
                .execute(&mut *tx)
                .await?;
            }
            // Keep final_roles in sync with what was written.
            final_roles = current.union(&matched).copied().collect();
        }

        for role_id in changed_roles {
            JointPermissionBuilder(self.0)
                .rebuild(&mut tx, None, Some(role_id))
                .await?;
        }

        if removed_last_admin {
            let event = self
                .0
                .record_activity_with_ip(
                    &mut tx,
                    user_id,
                    ActivityType::USER_UPDATE,
                    ActivityDetail::Text(format!(
                        "({user_id}) {user_name}; group sync removed last admin role"
                    )),
                    None,
                )
                .await?;
            self.0.commit_with_activities(tx, [&event]).await?;
        } else {
            tx.commit().await?;
        }

        Ok(GroupSyncResult {
            matched_role_ids: matched.into_iter().collect(),
            assigned_role_ids: final_roles.into_iter().collect(),
            granted_admin,
            removed_last_admin,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_name_normalization_matches_php_oracle() {
        assert_eq!(normalize_group_name("  Wiki Admins \t\r\n\0\x0B"), "wiki-admins");
        assert_eq!(normalize_group_name("A  B"), "a--b");
        // ASCII-only lowercasing: Turkish capital İ stays unchanged, only ASCII A-Z lowercases.
        assert_eq!(normalize_group_name("İTEAM K"), "İteam-k");
    }

    #[test]
    fn external_auth_id_parsing_matches_php_oracle() {
        assert_eq!(parse_role_external_auth_id("a,b"), vec!["a", "b"]);
        assert_eq!(parse_role_external_auth_id(r"Wiki\,Admins"), vec!["wiki,admins"]);
        assert_eq!(
            parse_role_external_auth_id(r"Wiki\, Admins"),
            vec!["wiki, admins"]
        );
        assert_eq!(
            parse_role_external_auth_id("Editors, Writers"),
            vec!["editors", "writers"]
        );
        assert_eq!(parse_role_external_auth_id(r"a\\,b"), vec![r"a\,b"]);
        assert_eq!(parse_role_external_auth_id(r"trail\"), vec![r"trail\"]);
        assert_eq!(
            parse_role_external_auth_id("  Tab\t , \0Zero\x0B "),
            vec!["tab", "zero"]
        );
    }

    #[test]
    fn role_matching_preserves_spaces_and_uses_strict_byte_equality() {
        let groups = vec![
            normalize_group_name("Wiki,Admins"),
            normalize_group_name("Wiki Admins"),
            normalize_group_name("010"),
            normalize_group_name("1e1"),
            normalize_group_name("Admin"),
            normalize_group_name("Public"),
        ];

        // Escaped comma matches literal comma in group name.
        assert!(role_matches_group_names(r"Wiki\,Admins", Some("Custom"), &groups));
        // Spaces in external_auth_id are NOT hyphenated, so "Wiki Admins" never matches "wiki-admins".
        assert!(!role_matches_group_names("Wiki Admins", Some("Custom"), &groups));
        assert!(!role_matches_group_names(
            r"Wiki\, Admins",
            Some("Custom"),
            &groups
        ));
        // Hyphenated external_auth_id matches normalized "Wiki Admins" -> "wiki-admins".
        assert!(role_matches_group_names("wiki-admins", Some("Custom"), &groups));

        // Strict byte equality: "10" must NOT match "010" or "1e1" (unlike PHP loose in_array).
        assert!(!role_matches_group_names("10", Some("Numeric"), &groups));
        assert!(role_matches_group_names("010", Some("Numeric"), &groups));
        assert!(role_matches_group_names("1e1", Some("Numeric"), &groups));

        // Empty external_auth_id falls back to normalized display_name, including system roles.
        assert!(role_matches_group_names("", Some("Admin"), &groups));
        assert!(role_matches_group_names("", Some("Public"), &groups));
        assert!(role_matches_group_names("", Some("Wiki Admins"), &groups));

        // Non-empty external_auth_id overrides display_name (does NOT fall back).
        assert!(!role_matches_group_names("non-matching", Some("Admin"), &groups));
        // PHP-falsy "0" counts as unset, so the display name is used (`if ($role->external_auth_id)`).
        assert!(role_matches_group_names("0", Some("Admin"), &groups));
        assert!(!role_matches_group_names(
            "0",
            Some("Custom"),
            &[normalize_group_name("0")]
        ));
    }
}
