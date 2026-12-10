//! Reactive audit log component (`/settings/audit`) mounted on the unified Oxwire host.

use super::{WireHost, forward, framework_error};
use crate::web::{Body, Failure, Method, QueryParams, Response, Result, StatusCode, WebRequest, json, m3c};
use oxshelf_core::{auth::UserContext, permissions::Permission};
use oxwire::{Cx, GuardCx, RenderView};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const PAGE: &str = "/settings/audit";
const URL_FIELDS: [&str; 8] = [
    "event",
    "user",
    "date_from",
    "date_to",
    "ip",
    "sort",
    "order",
    "page",
];

pub(super) fn can_view(actor: &UserContext) -> bool {
    !actor.is_guest() && actor.has(Permission::SettingsManage) && actor.has(Permission::UsersManage)
}

async fn audit_guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    let allowed = cx
        .request()
        .extension::<WireHost>()
        .and_then(|host| host.actor.as_ref())
        .is_some_and(can_view);
    if allowed { Ok(()) } else { Err(laravel::abort(403)) }
}

#[oxwire::component(name = "audit-log", view = "oxshelf-wire::audit-component", guard = audit_guard)]
#[derive(Default, Deserialize, Serialize)]
struct AuditLog {
    #[url(raw, history, except = "")]
    event: String,
    #[url(raw, history, except = "")]
    user: String,
    #[url(raw, history, except = "")]
    date_from: String,
    #[url(raw, history, except = "")]
    date_to: String,
    #[url(raw, history, except = "")]
    ip: String,
    #[url(raw, history, except = "")]
    sort: String,
    #[url(raw, history, except = "")]
    order: String,
    #[url(raw, history, except = "")]
    page: String,
    #[locked]
    extra_query: String,
}

impl oxwire::Hooks for AuditLog {
    fn updated(&mut self, path: &oxwire::Path<'_>, _: &mut Cx) -> oxwire::Result<()> {
        if matches!(path.segments(), ["date_from" | "date_to" | "user"]) {
            self.apply_filters();
        }
        Ok(())
    }
}

#[oxwire::actions]
impl AuditLog {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if !can_view(actor) {
            return Err(laravel::abort(403));
        }
        let query = QueryParams::parse(host.raw_query.as_bytes()).map_err(framework_error)?;
        self.extra_query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query.iter().filter(|(key, _)| !URL_FIELDS.contains(key)))
            .finish();
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let host: WireHost = cx.extract().await?;
        let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        if !can_view(actor) {
            return Err(laravel::abort(403));
        }
        let initial = host.screen.is_some();
        let query_string = if initial {
            host.raw_query
        } else {
            let properties = [
                &self.event,
                &self.user,
                &self.date_from,
                &self.date_to,
                &self.ip,
                &self.sort,
                &self.order,
                &self.page,
            ];
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.extend_pairs(url::form_urlencoded::parse(self.extra_query.as_bytes()));
            query.extend_pairs(
                URL_FIELDS
                    .into_iter()
                    .zip(properties)
                    .filter(|(_, value)| !value.is_empty()),
            );
            query.finish()
        };
        let query = QueryParams::parse(query_string.as_bytes()).map_err(framework_error)?;
        let data = m3c::audit_data(&host.app.repo, actor, &query, &host.view.locale)
            .await
            .map_err(framework_error)?;
        let mut ctx = host.view;
        ctx.query = query
            .iter()
            .map(|(key, value)| (key.to_owned(), json!(value)))
            .collect();
        if !initial {
            ctx.current_url = host.app.location(PAGE);
            if !query_string.is_empty() {
                ctx.current_url.push('?');
                ctx.current_url.push_str(&query_string);
            }
        }
        let markup = host
            .app
            .views
            .render_fragment("settings.audit", "audit-log", data, &ctx)
            .map_err(|error| {
                eprintln!("OxShelf audit view: {error}");
                laravel::abort(500)
            })?;
        cx.select_view(
            RenderView::named("oxshelf-wire::audit-component")
                .with_html("markup", laravel::view::Html::raw(markup)),
        );
        Ok(Value::Null)
    }

    pub fn apply_filters(&mut self) {
        self.page.clear();
    }

    pub fn select_event(&mut self, event: String) {
        self.event = event;
        self.apply_filters();
    }

    pub fn select_sort(&mut self, sort: String) {
        self.sort = if sort == "type" { sort } else { "created_at".into() };
        if self.order != "asc" {
            self.order = "desc".into();
        }
    }

    pub fn toggle_order(&mut self) {
        self.order = if self.order == "asc" { "desc" } else { "asc" }.into();
        if self.sort != "type" {
            self.sort = "created_at".into();
        }
    }

    pub fn go_to_page(&mut self, page: u32) {
        self.page = page.clamp(1, 1_000_000).to_string();
    }
}

pub(super) async fn host(request: laravel::http::Request) -> oxwire::Result<oxwire::PageView> {
    let data = request
        .extension::<WireHost>()
        .ok_or_else(|| laravel::abort(403))?;
    if !data.actor.as_ref().is_some_and(can_view) {
        return Err(laravel::abort(403));
    }
    let (before, after) = data.screen.as_ref().ok_or_else(|| laravel::abort(500))?;
    laravel::view::use_csp_nonce(&data.view.csp_nonce);
    Ok(oxwire::view("oxshelf-wire::audit-host", ())
        .with_html("before", laravel::view::Html::raw(before))
        .with_html("after", laravel::view::Html::raw(after)))
}

pub(crate) async fn mount(req: &mut WebRequest<'_>) -> Result<Response> {
    if !can_view(req.actor()?) {
        return Err(crate::web::forbidden());
    }
    let mut data = json!({"audit_shell": true, "page_title": "Audit Log"});
    crate::web::m4c_themes::apply_layout(req, "settings.audit", &mut data);
    let shell = req.app.views.render("settings.audit", data, &req.ctx);
    let slot = format!(r#"<div data-audit-mount="{}"></div>"#, req.ctx.csp_nonce);
    let Some((before, after)) = shell.as_deref().ok().and_then(|html| html.split_once(&slot)) else {
        if req.app.theme.root.is_some() {
            // A whole-page theme override predating the component may not
            // use the audit fragment or its mount slot. Keep its original GET.
            let mut data = m3c::audit_data(&req.app.repo, req.member()?, &req.query, &req.ctx.locale).await?;
            data["list_options"]["sort_control"]["audit_wire"] = Value::Bool(false);
            return req.render("settings.audit", data);
        }
        if let Err(error) = shell {
            eprintln!("OxShelf audit shell: {error}");
        }
        return Err(Failure::Internal);
    };
    let response = forward(
        req,
        Method::GET,
        PAGE,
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
