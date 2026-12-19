use super::*;
use laravel_rust_socialite_providers_core::{HttpRequest, SocialUser};
use oxshelf_core::access::github_org::{Membership, Refusal, refusal, verified_email};
use tokio::time::{Instant as Deadline, timeout_at};

fn request(url: impl Into<String>, user: &SocialUser) -> HttpRequest {
    HttpRequest::get(url)
        .header("Authorization", format!("Bearer {}", user.token.expose()))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", concat!("oxshelf/", env!("CARGO_PKG_VERSION")))
}

pub(super) struct CheckedMembership {
    pub(super) github_user_id: u64,
    pub(super) org_id: u64,
    pub(super) at: u64,
}

impl CheckedMembership {
    pub(super) fn evidence(&self, user_id: u32) -> AuthEvidence {
        AuthEvidence {
            user_id,
            kind: AuthEvidenceKind::GithubOrg {
                github_user_id: self.github_user_id,
                org_id: self.org_id,
            },
            at: self.at,
        }
    }
}

pub(super) async fn membership(
    app: &WebApp,
    user: &SocialUser,
) -> std::result::Result<CheckedMembership, Refusal> {
    let organizations = app.config.social().github_allowed_orgs();
    let transport = app.social_transport.as_deref().ok_or(Refusal::Unverified)?;
    let user_id = user.raw.get("id").and_then(Value::as_u64);
    let deadline = Deadline::now()
        .checked_add(app.github_check_deadline)
        .ok_or(Refusal::Unverified)?;
    let mut answers = Vec::with_capacity(organizations.len());
    for org in organizations {
        if Deadline::now() >= deadline {
            break;
        }
        let url = format!("https://api.github.com/user/memberships/orgs/{}", org.name());
        let answer = match timeout_at(deadline, transport.send(request(url, user))).await {
            Ok(Ok(response)) => org.membership(response.status, &response.body, user_id),
            Ok(Err(_)) => Membership::Unverified,
            Err(_) => break,
        };
        // A ready future may win over the timer. Include synchronous body parsing in the budget.
        if Deadline::now() >= deadline {
            break;
        }
        if answer == Membership::Active
            && let Some(github_user_id) = user_id
        {
            return Ok(CheckedMembership {
                github_user_id,
                org_id: org.id(),
                at: (app.unix_clock)(),
            });
        }
        answers.push(answer);
    }
    Err(refusal(&answers, organizations.len()))
}

pub(super) async fn email(app: &WebApp, user: &SocialUser) -> Option<String> {
    let deadline = Deadline::now().checked_add(app.github_check_deadline)?;
    let req = request("https://api.github.com/user/emails?per_page=100", user);
    let response = timeout_at(deadline, app.social_transport.as_deref()?.send(req))
        .await
        .ok()?
        .ok()?;
    if response.status != 200 {
        return None;
    }
    let email = verified_email(&response.body, user.email.as_deref()).ok()?;
    (Deadline::now() < deadline).then_some(email)
}
