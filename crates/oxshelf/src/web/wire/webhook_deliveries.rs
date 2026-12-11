//! Reactive webhook delivery log inspector (`/settings/webhooks/{id}`) mounted on the unified Oxwire host.

use super::{WireHost, domain_error, forward};
use crate::web::{Body, Failure, Method, Response, Result, StatusCode, WebRequest, json};
use oxshelf_core::{
    auth::UserContext,
    permissions::Permission,
    webhooks::{WebhookDelivery, WebhookRepo},
};
use oxwire::{Cx, GuardCx, RenderView};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const ROUTE: &str = "/settings/webhooks/{id}";

pub(super) fn can_manage(actor: &UserContext) -> bool {
    !actor.is_guest() && actor.has(Permission::SettingsManage)
}

async fn webhook_guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    let Some(host) = cx.request().extension::<WireHost>().cloned() else {
        return Err(laravel::abort(403));
    };
    let Some(actor) = host.actor.as_ref().filter(|actor| can_manage(actor)) else {
        return Err(laravel::abort(403));
    };
    let fresh = host
        .app
        .repo
        .user_context(actor.id())
        .await
        .map_err(|_| laravel::abort(403))?;
    if can_manage(&fresh) {
        Ok(())
    } else {
        Err(laravel::abort(403))
    }
}

#[oxwire::component(
    name = "webhook-deliveries",
    view = "oxshelf-wire::webhook-deliveries-component",
    guard = webhook_guard
)]
#[derive(Default, Deserialize, Serialize)]
struct WebhookDeliveries {
    #[locked]
    webhook_id: u32,
    status_filter: String,
    notice: String,
}

#[oxwire::actions]
impl WebhookDeliveries {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if !can_manage(actor) {
            return Err(laravel::abort(403));
        }
        let webhook_id = host.webhook_id.ok_or_else(|| laravel::abort(404))?;
        WebhookRepo::new(&host.app.repo)
            .get(actor, webhook_id)
            .await
            .map_err(domain_error)?;
        self.webhook_id = webhook_id;
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if !can_manage(actor) {
            return Err(laravel::abort(403));
        }
        let filter = (!self.status_filter.is_empty()).then_some(self.status_filter.as_str());
        let rows = WebhookRepo::new(&host.app.repo)
            .list_deliveries(actor, self.webhook_id, filter, 50)
            .await
            .map_err(domain_error)?;
        let markup = render_deliveries_html(&self.status_filter, &self.notice, &rows);
        cx.select_view(
            RenderView::named("oxshelf-wire::webhook-deliveries-component")
                .with_html("markup", laravel::view::Html::raw(markup)),
        );
        Ok(Value::Null)
    }

    pub fn set_status(&mut self, status: String) {
        self.notice.clear();
        self.status_filter = match status.as_str() {
            "succeeded" | "retrying" | "failed" => status,
            _ => String::new(),
        };
    }

    pub fn refresh_log(&mut self) {
        self.notice = "Delivery history refreshed.".to_owned();
    }

    pub async fn clear_history(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if !can_manage(actor) {
            return Err(laravel::abort(403));
        }
        let cleared = WebhookRepo::new(&host.app.repo)
            .clear_deliveries(actor, self.webhook_id)
            .await
            .map_err(domain_error)?;
        self.notice = format!("Cleared {cleared} delivery record(s).");
        Ok(())
    }
}

pub(super) async fn host(request: laravel::http::Request) -> oxwire::Result<oxwire::PageView> {
    let data = request
        .extension::<WireHost>()
        .ok_or_else(|| laravel::abort(403))?;
    if !data.actor.as_ref().is_some_and(can_manage) {
        return Err(laravel::abort(403));
    }
    let (before, after) = data.screen.as_ref().ok_or_else(|| laravel::abort(500))?;
    laravel::view::use_csp_nonce(&data.view.csp_nonce);
    Ok(oxwire::view("oxshelf-wire::webhook-deliveries-host", ())
        .with_html("before", laravel::view::Html::raw(before))
        .with_html("after", laravel::view::Html::raw(after)))
}

pub(crate) async fn mount(req: &mut WebRequest<'_>, webhook_id: u32, mut data: Value) -> Result<Response> {
    if !can_manage(req.actor()?) {
        return Err(crate::web::forbidden());
    }
    data["webhook_deliveries_mount"] = json!(true);
    crate::web::m4c_themes::apply_layout(req, "settings.webhooks.edit", &mut data);
    let shell = req
        .app
        .views
        .render("settings.webhooks.edit", with_page_title(data.clone()), &req.ctx);
    let slot = format!(
        r#"<div data-webhook-deliveries-mount="{}"></div>"#,
        req.ctx.csp_nonce
    );
    let Some((before, after)) = shell.as_deref().ok().and_then(|html| html.split_once(&slot)) else {
        if req.app.theme.root.is_some() {
            return req.render("settings.webhooks.edit", with_page_title(data));
        }
        if let Err(error) = shell {
            eprintln!("OxShelf webhook deliveries shell: {error}");
        }
        return Err(Failure::Internal);
    };
    let path = format!("/settings/webhooks/{webhook_id}");
    let response = forward(
        req,
        Method::GET,
        &path,
        Some((before.to_owned(), after.to_owned())),
        None,
        Body::empty(),
    )
    .await?;
    match response.status() {
        StatusCode::OK => Ok(response),
        status => Err(Failure::Status(status)),
    }
}

fn with_page_title(mut data: Value) -> Value {
    data["page_title"] = json!("Edit Webhook");
    data
}

fn render_deliveries_html(active_filter: &str, notice: &str, rows: &[WebhookDelivery]) -> String {
    let mut html =
        String::from(r#"<div class="card content-wrap auto-height" data-ox-webhook-deliveries="true">"#);
    html.push_str(r#"<div class="flex-container-row justify-space-between items-center wrap gap-s mb-m">"#);
    html.push_str(r#"<div><h2 class="list-heading mb-none">Recent Deliveries</h2><p class="text-small text-muted mb-none">Up to 100 most recent delivery attempts. Response excerpts are omitted unless explicitly enabled.</p></div>"#);
    html.push_str(r#"<div class="flex-container-row wrap gap-xs">"#);
    for (value, label) in [
        ("", "All"),
        ("succeeded", "Succeeded"),
        ("retrying", "Retrying"),
        ("failed", "Failed"),
    ] {
        let active = if active_filter == value { "" } else { " outline" };
        html.push_str(&format!(
            r#"<button type="button" class="button small{active}" wire:click="set_status('{value}')">{label}</button>"#
        ));
    }
    html.push_str(
        r#"<button type="button" class="button small outline" wire:click="refresh_log">Refresh</button>"#,
    );
    html.push_str(
        r#"<button type="button" class="button small outline" wire:click="clear_history">Clear</button>"#,
    );
    html.push_str("</div></div>");

    if !notice.is_empty() {
        html.push_str(&format!(
            r#"<p class="text-small text-muted mb-s" role="status">{}</p>"#,
            escape(notice)
        ));
    }

    if rows.is_empty() {
        html.push_str(
            r#"<p class="text-muted italic mb-none">No delivery attempts recorded for this filter.</p>"#,
        );
    } else {
        html.push_str(r#"<div class="overflow-auto"><table class="table"><thead><tr><th>Delivery</th><th>Event</th><th>Attempt</th><th>Status</th><th>HTTP</th><th>Duration</th><th>Details</th></tr></thead><tbody>"#);
        for row in rows {
            let status_class = match row.status.as_str() {
                "succeeded" => "text-pos",
                "retrying" => "text-warn",
                _ => "text-neg",
            };
            let http = row
                .http_status
                .map_or_else(|| "—".to_owned(), |code| code.to_string());
            let mut details = String::new();
            if !row.error_summary.is_empty() {
                details.push_str(&format!(
                    r#"<div class="text-small text-warn">{}</div>"#,
                    escape(&row.error_summary)
                ));
            }
            if let Some(next_retry) = row.next_retry_at {
                details.push_str(&format!(
                    r#"<div class="text-small text-muted">Next retry: {}</div>"#,
                    escape(&next_retry.to_string())
                ));
            }
            if let Some(excerpt) = row.response_excerpt.as_deref().filter(|s| !s.is_empty()) {
                details.push_str(&format!(
                    r#"<pre class="text-small mb-none">{}</pre>"#,
                    escape(excerpt)
                ));
            }
            if details.is_empty() {
                details.push_str(r#"<span class="text-muted">—</span>"#);
            }
            html.push_str(&format!(
                r#"<tr><td class="text-mono text-small">{}</td><td class="text-mono text-small">{}</td><td>{}</td><td><span class="{status_class}">{}</span></td><td>{}</td><td>{} ms</td><td>{details}</td></tr>"#,
                escape(&row.delivery_id),
                escape(&row.event),
                row.attempt,
                escape(&row.status),
                escape(&http),
                row.duration_ms,
            ));
        }
        html.push_str("</tbody></table></div>");
    }
    html.push_str("</div>");
    html
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
