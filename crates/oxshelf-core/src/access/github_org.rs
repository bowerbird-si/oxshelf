//! Strict configuration and response parsing for the GitHub organization gate.

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{fmt, marker::PhantomData};

/// A GitHub organization pinned by login and numeric ID.
///
/// ```
/// use oxshelf_core::access::github_org::Organization;
/// let orgs = Organization::parse_list("Acme-Docs:1000001")?;
/// assert_eq!(orgs[0].name(), "acme-docs");
/// # Ok::<(), oxshelf_core::access::github_org::InvalidOrganizationList>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Organization {
    name: String,
    id: u64,
}

/// The configured organization list failed validation.
///
/// ```
/// use oxshelf_core::access::github_org::Organization;
/// assert!(Organization::parse_list("acme:01").is_err());
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
#[error("invalid GitHub organization list")]
pub struct InvalidOrganizationList;

impl Organization {
    /// Parses and deduplicates organization pins, retaining their configured order.
    ///
    /// ```
    /// # use oxshelf_core::access::github_org::Organization;
    /// assert_eq!(Organization::parse_list("Acme:1,acme:1")?.len(), 1);
    /// # Ok::<(), oxshelf_core::access::github_org::InvalidOrganizationList>(())
    /// ```
    pub fn parse_list(raw: &str) -> Result<Vec<Self>, InvalidOrganizationList> {
        let mut organizations: Vec<Self> = Vec::new();
        for (index, entry) in raw.split(',').enumerate() {
            if index >= 10 {
                return Err(InvalidOrganizationList);
            }
            let (name, id) = entry.trim().split_once(':').ok_or(InvalidOrganizationList)?;
            if !(1..=39).contains(&name.len())
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || name.starts_with('-')
                || name.ends_with('-')
                || name.contains("--")
                || id.starts_with('0')
                || !id.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(InvalidOrganizationList);
            }
            let id: u64 = id.parse().map_err(|_| InvalidOrganizationList)?;
            let name = name.to_ascii_lowercase();
            if let Some(previous) = organizations.iter().find(|org| org.id == id) {
                if previous.name != name {
                    return Err(InvalidOrganizationList);
                }
            } else {
                organizations.push(Self { name, id });
            }
        }
        Ok(organizations)
    }

    /// The canonical login used in the API path.
    ///
    /// ```
    /// # use oxshelf_core::access::github_org::Organization;
    /// assert_eq!(Organization::parse_list("Acme:1")?[0].name(), "acme");
    /// # Ok::<(), oxshelf_core::access::github_org::InvalidOrganizationList>(())
    /// ```
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The pinned numeric organization ID.
    ///
    /// ```
    /// # use oxshelf_core::access::github_org::Organization;
    /// assert_eq!(Organization::parse_list("acme:1")?[0].id(), 1);
    /// # Ok::<(), oxshelf_core::access::github_org::InvalidOrganizationList>(())
    /// ```
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Classifies a GitHub membership response for this pin and the raw profile ID.
    ///
    /// ```
    /// # use oxshelf_core::access::github_org::{Organization, Membership};
    /// let org = &Organization::parse_list("acme:1")?[0];
    /// assert_eq!(org.membership(404, b"", Some(42)), Membership::Missing);
    /// # Ok::<(), oxshelf_core::access::github_org::InvalidOrganizationList>(())
    /// ```
    pub fn membership(&self, status: u16, body: &[u8], user_id: Option<u64>) -> Membership {
        match status {
            404 => return Membership::Missing,
            200 => {}
            _ => return Membership::Unverified,
        }
        let Ok(Object(body)) = serde_json::from_slice::<Object<MembershipBody>>(body) else {
            return Membership::Unverified;
        };
        if !matches!(body.role.as_str(), "admin" | "member")
            || body.organization.0.id != self.id
            || !body.organization.0.login.eq_ignore_ascii_case(&self.name)
            || Some(body.user.0.id) != user_id
        {
            return Membership::Unverified;
        }
        match body.state.as_str() {
            "active" => Membership::Active,
            "pending" => Membership::Pending,
            _ => Membership::Unverified,
        }
    }
}

/// The result of querying one organization. See [Organization::membership] for an example.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Membership {
    /// The profile is an active member or administrator of the pinned organization.
    Active,
    /// The profile has a valid invitation to the pinned organization.
    Pending,
    /// GitHub returned 404.
    Missing,
    /// The answer could not establish membership or a pending invitation.
    Unverified,
}

/// The reason reported when the organization gate could not admit the profile.
///
/// ```
/// use oxshelf_core::access::github_org::{Membership, Refusal, refusal};
/// assert_eq!(refusal(&[Membership::Missing], 1), Refusal::NotMember);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Refusal {
    /// At least one valid invitation is pending.
    Pending,
    /// Every configured organization returned 404.
    NotMember,
    /// An answer was ambiguous or the check did not finish.
    Unverified,
}

/// Aggregates answers when no active membership was found.
///
/// ```
/// use oxshelf_core::access::github_org::{Membership, Refusal, refusal};
/// assert_eq!(refusal(&[Membership::Missing], 2), Refusal::Unverified);
/// ```
pub fn refusal(answers: &[Membership], total: usize) -> Refusal {
    if answers.contains(&Membership::Pending) {
        Refusal::Pending
    } else if total > 0 && answers.len() == total && answers.iter().all(|r| *r == Membership::Missing) {
        Refusal::NotMember
    } else {
        Refusal::Unverified
    }
}

// Derived structs reject duplicate fields but also accept positional sequences. Restrict
// deserialization to maps, including at the nested object boundaries.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(Deserialize)]
struct MembershipBody {
    state: String,
    role: String,
    organization: Object<OrganizationBody>,
    user: Object<UserBody>,
}

#[derive(Deserialize)]
struct OrganizationBody {
    login: String,
    id: u64,
}

#[derive(Deserialize)]
struct UserBody {
    id: u64,
}

#[derive(Deserialize)]
struct EmailBody {
    primary: bool,
    verified: bool,
    email: String,
}

/// GitHub did not supply a usable verified email address.
///
/// ```
/// use oxshelf_core::access::github_org::verified_email;
/// assert!(verified_email(b"[]", None).is_err());
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
#[error("GitHub did not supply a usable verified primary email")]
pub struct InvalidEmail;

/// Returns the verified primary email from a complete, unambiguous GitHub email response.
///
/// ```
/// use oxshelf_core::access::github_org::verified_email;
/// let body = br#"[{"primary":true,"verified":true,"email":"jane@example.test"}]"#;
/// assert_eq!(verified_email(body, None)?.as_str(), "jane@example.test");
/// # Ok::<(), oxshelf_core::access::github_org::InvalidEmail>(())
/// ```
pub fn verified_email(body: &[u8], driver_email: Option<&str>) -> Result<String, InvalidEmail> {
    let entries = serde_json::from_slice::<Vec<Object<EmailBody>>>(body).map_err(|_| InvalidEmail)?;
    if entries.len() >= 100 {
        return Err(InvalidEmail);
    }
    let mut primaries = entries
        .into_iter()
        .map(|Object(entry)| entry)
        .filter(|entry| entry.primary);
    let primary = primaries.next().ok_or(InvalidEmail)?;
    // The registration service trims addresses. Reject padding so the verified and stored addresses agree.
    if primaries.next().is_some()
        || !primary.verified
        || primary.email.trim() != primary.email
        || !primary.email.contains('@')
        || primary.email.chars().count() > 191
        || driver_email.is_some_and(|email| !email.eq_ignore_ascii_case(&primary.email))
    {
        return Err(InvalidEmail);
    }
    Ok(primary.email)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_requires_typed_identity_exact_ids_and_qualifying_role() {
        let org = Organization::parse_list("acme-docs:1000001").unwrap().remove(0);
        let response = r#"{"state":"active","role":"member","organization":{"login":"Acme-Docs","id":1000001},"user":{"id":9007199254740993}}"#;
        let user = Some(9007199254740993);
        let check = |body: &str| org.membership(200, body.as_bytes(), user);
        assert_eq!(check(response), Membership::Active);
        assert_eq!(check(&response.replace("member", "admin")), Membership::Active);
        assert_eq!(check(&response.replace("active", "pending")), Membership::Pending);
        for malformed in [
            response.replace("active", "invited"),
            response.replace("member", "billing_manager"),
            response.replace("member", "owner"),
            response.replace(r#""role":"member","#, ""),
            response.replace("Acme-Docs", "acme-labs"),
            response.replace("1000001", "1000002"),
            response.replace(r#"{"id":9007199254740993}"#, "null"),
            response.replace("9007199254740993", "9007199254740992"),
            response.replace("9007199254740993", "9007199254740993.0"),
            response.replace("9007199254740993", r#""9007199254740993""#),
            response.replace("9007199254740993", "-1"),
            response.replace("9007199254740993", "18446744073709551616"),
            response.replace(r#""state":"active""#, r#""state":"pending","state":"active""#),
            "[]".into(),
            r#"["active","member",["acme-docs",1000001],[9007199254740993]]"#.into(),
            response.replace(r#"{"id":9007199254740993}"#, "[9007199254740993]"),
        ] {
            assert_eq!(check(&malformed), Membership::Unverified, "{malformed}");
        }
        assert_eq!(
            org.membership(200, response.as_bytes(), None),
            Membership::Unverified
        );
        for status in [204, 301, 401, 403, 429, 500, 502] {
            assert_eq!(
                org.membership(status, response.as_bytes(), user),
                Membership::Unverified
            );
        }
        assert_eq!(
            org.membership(404, response.as_bytes(), user),
            Membership::Missing
        );
    }

    #[test]
    fn refusal_requires_every_answer_to_be_missing_to_report_nonmembership() {
        use Membership::{Missing, Pending, Unverified};
        assert_eq!(refusal(&[Missing, Missing], 2), Refusal::NotMember);
        assert_eq!(refusal(&[Missing], 2), Refusal::Unverified);
        assert_eq!(refusal(&[Missing, Unverified], 2), Refusal::Unverified);
        assert_eq!(refusal(&[Pending, Unverified], 2), Refusal::Pending);
        assert_eq!(refusal(&[], 0), Refusal::Unverified);
    }

    #[test]
    fn verified_email_requires_a_unique_primary_in_a_complete_typed_response() {
        let good = r#"{"primary":true,"verified":true,"email":"jane@example.test"}"#;
        let secondary = good.replace(r#""primary":true"#, r#""primary":false"#);
        let parse = |entry: &str| verified_email(format!("[{entry}]").as_bytes(), None);
        assert_eq!(parse(good).as_deref(), Ok("jane@example.test"));
        for body in [
            "".to_owned(),
            format!("{good},{good}"),
            format!(
                "{},{secondary}",
                good.replace(r#""verified":true"#, r#""verified":false"#)
            ),
            format!("{good},{}", vec![secondary.as_str(); 99].join(",")),
            good.replace("jane@example.test", "jane.example.test"),
            good.replace("jane@example.test", " jane@example.test "),
            good.replace("jane@example.test", &format!("{}@example.test", "x".repeat(191))),
            good.replace(r#""primary":true"#, r#""primary":false,"primary":true"#),
            r#"[true,true,"jane@example.test"]"#.to_owned(),
        ] {
            assert!(parse(&body).is_err(), "{body}");
        }
        let body = format!("[{good}]");
        assert!(verified_email(body.as_bytes(), Some("JANE@example.test")).is_ok());
        assert!(verified_email(body.as_bytes(), Some("other@example.test")).is_err());
    }
}
