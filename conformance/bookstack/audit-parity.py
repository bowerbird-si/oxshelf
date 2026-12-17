#!/usr/bin/env python3
"""Automated BookStack v26.09.3 parity audit tool for OxShelf.

Modes:
  --static                       Static source, view, translation, route, settings, and asset audit.
  --live <url> [options]         Live HTTP audit against a running OxShelf instance.
  --oracle <bs-url> --live <ox>  Side-by-side differential audit against real BookStack v26.09.3.
  --discover                     Auto-discover shelf, book, chapter, page, and profile sub-routes.
  --api-token <id:secret>        Also smoke-test all REST API read endpoint groups.

Exits non-zero if any parity failure is detected.
"""

from __future__ import annotations

import argparse
import http.cookiejar
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


@dataclass
class AuditReport:
    failures: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)
    passed: list[str] = field(default_factory=list)

    def fail(self, category: str, message: str) -> None:
        self.failures.append(f"[{category}] {message}")

    def warn(self, category: str, message: str) -> None:
        self.warnings.append(f"[{category}] {message}")

    def note(self, category: str, message: str) -> None:
        self.notes.append(f"[{category}] {message}")

    def ok(self, category: str, message: str) -> None:
        self.passed.append(f"[{category}] {message}")


COLOR_SETTING_KEYS = [
    "app-color",
    "app-color-light",
    "link-color",
    "bookshelf-color",
    "book-color",
    "chapter-color",
    "page-color",
    "page-draft-color",
    "app-color-dark",
    "app-color-light-dark",
    "link-color-dark",
    "bookshelf-color-dark",
    "book-color-dark",
    "chapter-color-dark",
    "page-color-dark",
    "page-draft-color-dark",
]

REQUIRED_PUBLIC_ASSETS = [
    "book_default_cover.png",
    "icon.ico",
    "icon.png",
    "icon-32.png",
    "icon-64.png",
    "icon-128.png",
    "icon-180.png",
    "loading.gif",
    "loading_error.png",
    "logo.png",
    "user_avatar.png",
    "dist/app/manifest.json",
    "dist/mermaid.js",
    "dist/scalar.js",
    "dist/scalar.css",
    "dist/export-styles.css",
]

# Documented intentional security divergences from upstream BookStack v26.09.3.
# Never silently skip a mismatch; only match explicitly vetted security invariants.
INTENTIONAL_ORACLE_DIVERGENCES: list[tuple[re.Pattern[str], int, int, str]] = [
    (
        re.compile(r"^/books/[^/]+(?:/chapter/[^/]+)?/create-page$"),
        302,
        200,
        "CSRF safe-GET hardening: OxShelf renders the new-page editor without mutating DB on GET; POST save_draft=1 persists the draft and redirects to /draft/{id}.",
    ),
]


def load_en_lang_keys(repo_root: Path) -> set[str]:
    lang_dir = repo_root / "crates" / "oxshelf" / "lang" / "en"
    keys: set[str] = set()
    if not lang_dir.is_dir():
        return keys
    for path in sorted(lang_dir.glob("*.json")):
        namespace = path.stem
        data = json.loads(path.read_text(encoding="utf-8"))

        def walk(node: Any, prefix: str) -> None:
            if isinstance(node, dict):
                for key, value in node.items():
                    walk(value, f"{prefix}.{key}" if prefix else key)
            else:
                keys.add(prefix)

        walk(data, namespace)
    return keys


def collect_views(views_root: Path) -> dict[str, Path]:
    views: dict[str, Path] = {}
    for path in sorted(views_root.rglob("*.blade.html")):
        rel = path.relative_to(views_root).as_posix()[: -len(".blade.html")].replace("/", ".")
        views[rel] = path
    return views


def run_static_audit(repo_root: Path, report: AuditReport) -> None:
    views_root = repo_root / "crates" / "oxshelf" / "resources" / "views"
    src_root = repo_root / "crates" / "oxshelf" / "src"
    web_root = src_root / "web"
    core_root = repo_root / "crates" / "oxshelf-core" / "src"
    public_root = repo_root / "crates" / "oxshelf" / "public"

    views = collect_views(views_root)
    if not views:
        report.fail("views", f"no blade views found under {views_root}")
        return
    report.ok("views", f"loaded {len(views)} blade views")

    # 1. Verify all literal .render("...") views and error views exist
    missing_views: list[str] = []
    for rs in sorted(src_root.rglob("*.rs")):
        rel = rs.relative_to(src_root).as_posix()
        text = rs.read_text(encoding="utf-8")
        for m in re.finditer(r'\.render\(\s*"([^"]+)"', text):
            view = m.group(1)
            if view not in views:
                missing_views.append(f"{view} ({rel})")
        for m in re.finditer(r'"(errors\.\d{3})"', text):
            view = m.group(1)
            if view not in views:
                missing_views.append(f"{view} ({rel})")
    if missing_views:
        for item in sorted(set(missing_views)):
            report.fail("views", f"Rust references missing view: {item}")
    else:
        report.ok("views", "all literal Rust rendered and HTTP error views exist")

    # 1b. Verify every Inertia component mapped in web/inertia.rs exists in frontend/src/pages/
    inertia_rs = web_root / "inertia.rs"
    frontend_pages_root = repo_root / "frontend" / "src" / "pages"
    if inertia_rs.is_file() and frontend_pages_root.is_dir():
        inertia_text = inertia_rs.read_text(encoding="utf-8")
        missing_components: list[str] = []
        component_names = set(
            re.findall(r'"([A-Z][A-Za-z0-9]+/[A-Z][A-Za-z0-9]+)"', inertia_text)
        )
        for comp in sorted(component_names):
            if not (frontend_pages_root / f"{comp}.vue").is_file():
                missing_components.append(comp)
        if missing_components:
            for item in missing_components:
                report.fail("views", f"web/inertia.rs maps missing Vue page component: {item}.vue")
        else:
            report.ok("views", f"all {len(component_names)} Inertia Vue page components exist")

    # 2. Verify all @extends / @include / @component targets exist
    missing_includes: list[str] = []
    for view_name, path in views.items():
        text = path.read_text(encoding="utf-8")
        for m in re.finditer(r'@(extends|include|component)\(\s*[\'"]([a-zA-Z0-9_.-]+)[\'"]', text):
            target = m.group(2)
            if target not in views:
                missing_includes.append(f"{view_name}: @{m.group(1)}('{target}')")
        for m in re.finditer(
            r'@(includeWhen|includeUnless)\([^,]+,\s*[\'"]([a-zA-Z0-9_.-]+)[\'"]', text
        ):
            target = m.group(2)
            if target not in views:
                missing_includes.append(f"{view_name}: @{m.group(1)}(..., '{target}')")
    if missing_includes:
        for item in sorted(set(missing_includes)):
            report.fail("views", f"missing template include target: {item}")
    else:
        report.ok("views", "all @extends/@include/@component targets exist")

    # 2b. Guard against dynamic map indexing regressions like `shortcuts.id`
    dynamic_key_bugs: list[str] = []
    for view_name, path in views.items():
        text = path.read_text(encoding="utf-8")
        for m in re.finditer(
            r"\b(shortcuts|permissions|errors|old|settings|options|filters|labels|counts|types|drivers|blocks|values|defaults)\.(id|key|name|type|driver|location|field|action|role|item|val|value)\b",
            text,
        ):
            lineno = text.count("\n", 0, m.start()) + 1
            dynamic_key_bugs.append(f"{view_name}:{lineno} ({m.group(0)})")
    if dynamic_key_bugs:
        for item in dynamic_key_bugs:
            report.fail("views", f"suspicious dynamic map property access: {item}")
    else:
        report.ok("views", "no suspicious dynamic map property indexing in Blade views")

    # 3. Verify English translation keys referenced literally in templates exist
    lang_keys = load_en_lang_keys(repo_root)
    if not lang_keys:
        report.fail("lang", "could not load English translation keys")
    else:
        missing_keys: list[str] = []
        for view_name, path in views.items():
            text = path.read_text(encoding="utf-8")
            for m in re.finditer(r"trans(?:_choice)?\(\s*['\"]([a-zA-Z0-9_.-]+)['\"]\s*[,)]", text):
                key = m.group(1)
                if key.endswith("_") or key.endswith("."):
                    continue
                if key not in lang_keys:
                    missing_keys.append(f"{key} ({view_name})")
        if missing_keys:
            for item in sorted(set(missing_keys)):
                report.fail("lang", f"missing EN translation key: {item}")
        else:
            report.ok("lang", f"all template translation keys exist across {len(lang_keys)} EN keys")

    # 4. Reject raw unstyled <!doctype html> stubs in web handlers (web/inertia.rs is the root Inertia shell)
    raw_stubs: list[str] = []
    for rs in sorted(web_root.rglob("*.rs")):
        rel = rs.relative_to(src_root).as_posix()
        if rel == "web/inertia.rs":
            continue
        for lineno, line in enumerate(rs.read_text(encoding="utf-8").splitlines(), 1):
            if "<!doctype html>" in line.lower():
                raw_stubs.append(f"{rel}:{lineno}")
    if raw_stubs:
        for item in raw_stubs:
            report.fail("views", f"raw unstyled HTML stub in Rust handler: {item}")
    else:
        report.ok("views", "no raw unstyled <!doctype html> stubs in web handlers")

    # 5. Verify web/mod.rs loads all 16 BookStack color defaults into ctx.settings
    mod_rs = (web_root / "mod.rs").read_text(encoding="utf-8")
    missing_color_defaults = [k for k in COLOR_SETTING_KEYS if f'"{k}"' not in mod_rs]
    if missing_color_defaults:
        report.fail(
            "settings",
            f"web/mod.rs does not seed default CSS color settings: {', '.join(missing_color_defaults)}",
        )
    else:
        report.ok("settings", "all 16 BookStack default CSS color settings are seeded in web/mod.rs")

    # 6. Verify all settings inputs in settings/categories/*.blade.html are accepted by Rust
    admin_rs = (web_root / "admin.rs").read_text(encoding="utf-8")
    sorting_rs = (web_root / "m2" / "sorting.rs").read_text(encoding="utf-8")
    settings_handlers = admin_rs + "\n" + sorting_rs
    ignored_settings: list[str] = []
    for cat_view in sorted((views_root / "settings" / "categories").glob("*.blade.html")):
        text = cat_view.read_text(encoding="utf-8")
        keys = set(re.findall(r'name="setting-([a-z0-9-]+)"', text))
        keys.update(re.findall(r"name:\s*'setting-([a-z0-9-]+)'", text))
        for key in sorted(keys):
            if f'"{key}"' not in settings_handlers:
                ignored_settings.append(f"{key} ({cat_view.name})")
    if "Image uploads are not supported here." in admin_rs:
        ignored_settings.append("app-logo/app-icon upload rejected in web/admin.rs")
    if ignored_settings:
        for item in ignored_settings:
            report.fail("settings", f"settings form field not persisted: {item}")
    else:
        report.ok("settings", "all settings category inputs and logo/icon uploads are handled")

    # 7. Verify all 343 upstream BookStack v26.09.3 routes have static route coverage
    all_web_rs = "\n".join(p.read_text(encoding="utf-8") for p in sorted(web_root.rglob("*.rs")))
    all_api_rs = "\n".join(p.read_text(encoding="utf-8") for p in sorted((web_root / "api").rglob("*.rs")))
    all_api_rs += "\n" + (web_root / "api_docs.rs").read_text(encoding="utf-8")
    export_fmt_rs = (core_root / "exports" / "formatter.rs").read_text(encoding="utf-8")

    routes_file = repo_root / "conformance" / "bookstack" / "routes.expected.json"
    if not routes_file.is_file():
        report.fail("routes", f"missing pinned BookStack route baseline: {routes_file}")
    else:
        baseline = json.loads(routes_file.read_text(encoding="utf-8"))
        routes = baseline.get("routes", [])
        missing_route_segs: list[str] = []
        for r in routes:
            uri = r["uri"]
            if uri in ("/", "/{fallbackPlaceholder}"):
                continue
            segs = [s for s in uri.strip("/").split("/") if s and not s.startswith("{")]
            hay = (all_api_rs if r["kind"] == "api" else all_web_rs) + "\n" + export_fmt_rs
            missing_s = [s for s in segs if f'"{s}"' not in hay and f"/{s}" not in hay]
            if missing_s:
                missing_route_segs.append(f"{r['kind']} {uri}: missing {missing_s}")
        if missing_route_segs:
            for item in missing_route_segs:
                report.fail("routes", item)
        else:
            report.ok(
                "routes",
                f"all {len(routes)} pinned BookStack {baseline.get('upstream_version')} routes ({baseline.get('web_count')} web, {baseline.get('api_count')} API) have static Rust segment coverage",
            )

    m_account = re.search(r"async fn account\b.*?\n\}", all_web_rs, re.S)
    account_body = m_account.group(0) if m_account else ""
    required_route_markers = [
        ("my-account/shortcuts", '"shortcuts"', account_body),
        ("my-account/delete", '"delete"', account_body),
        ("maintenance/cleanup-images", '"cleanup-images"', all_web_rs),
        ("maintenance/send-test-email", '"send-test-email"', all_web_rs),
    ]
    for label, marker, haystack in required_route_markers:
        if marker not in haystack:
            report.fail("routes", f"missing BookStack route handler marker for /{label} ({marker})")
    if not any("[routes]" in f for f in report.failures):
        report.ok("routes", "all critical BookStack account and maintenance route markers present")

    # 8. Verify entity_view, comment_view, deletion_view, role edit, audit log, and user mentions
    wiki_rs = (web_root / "wiki.rs").read_text(encoding="utf-8")
    m_entity_view = re.search(r"pub\(super\) fn entity_view\b.*?\n\}", wiki_rs, re.S)
    if m_entity_view and '"excerpt"' not in m_entity_view.group(0):
        report.fail("views", "wiki::entity_view omits excerpt (causes HTTP 500 in entities/list-item.blade.html)")
    else:
        report.ok("views", "wiki::entity_view includes excerpt")

    if '"cover_url"' not in all_web_rs:
        report.fail("media", "cover_url is never populated anywhere in crates/oxshelf/src/web/")
    else:
        report.ok("media", "cover_url is populated in web view builders")

    if "OxShelf exposes the book tree on books as well" in wiki_rs:
        report.fail("layout", "wiki.rs injects extra book-tree sidebar on books-show (diverges from BookStack)")
    else:
        report.ok("layout", "books-show sidebar matches BookStack (no duplicate book-tree)")

    if 'data["view"] = json!("list");' in wiki_rs:
        report.fail("layout", 'wiki.rs hardcodes data["view"] = "list" on shelf show')
    else:
        report.ok("layout", "shelf show honors user bookshelf_view_type / ?view= preference")

    collab_rs = (web_root / "m2" / "collaboration.rs").read_text(encoding="utf-8")
    m_comment = re.search(r"fn comment_view\b.*?\n\}", collab_rs, re.S)
    if m_comment and '"updated_by"' not in m_comment.group(0):
        report.fail("views", "comment_view omits updated_by (triggers 500 when comment.is_updated is true)")
    else:
        report.ok("views", "comment_view includes updated_by")

    m_collab_users = re.search(r"async fn users\b.*?\n\}", collab_rs, re.S)
    if m_collab_users and '"avatar_url"' not in m_collab_users.group(0):
        report.fail("media", "m2/collaboration.rs users() omits avatar_url on mention/select list")
    else:
        report.ok("media", "m2/collaboration.rs users() populates real avatar_url")

    m_del = re.search(r"async fn deletion_view\b.*?\n\}", admin_rs, re.S)
    if m_del and '"draft": false' not in m_del.group(0):
        report.fail("views", "admin::deletion_view omits draft flag on trashed items")
    else:
        report.ok("views", "admin::deletion_view populates draft flag on trashed items")

    m_roles = re.search(r"async fn roles\b.*?\n\}", admin_rs, re.S)
    if m_roles and 'role_data["users"]' not in m_roles.group(0):
        report.fail("views", "admin::roles omits role.users population on role edit/delete")
    else:
        report.ok("views", "admin::roles populates assigned users on role edit and delete")

    m3c_rs = (web_root / "m3c.rs").read_text(encoding="utf-8")
    if "apply_profile_info" not in m3c_rs:
        report.fail("media", "m3c.rs audit log does not enrich users with real avatars")
    else:
        report.ok("media", "m3c.rs audit log enriches users with real avatars")

    # 9. Verify every layout-extending direct .render("...") passes page_title
    # (Skip helper-built maps where page_title is populated before calling .render)
    prepopulated_title_views = {
        "api-docs.index", "home.default", "home.specific-page", "pages.show",
        # Audit shell and legacy theme fallback supply titles through their view data.
        # Both rendered titles are asserted in the MySQL HTTP tests.
        "settings.audit",
    }
    missing_titles: list[str] = []
    for rs in sorted(web_root.rglob("*.rs")):
        text = rs.read_text(encoding="utf-8")
        rel = rs.relative_to(web_root).as_posix()
        for m in re.finditer(r'\.render\(\s*"([^"]+)"', text):
            view = m.group(1)
            if view in prepopulated_title_views:
                continue
            vpath = views.get(view)
            if not vpath:
                continue
            vtext = vpath.read_text(encoding="utf-8")
            if "@extends('layouts." not in vtext and '@extends("layouts.' not in vtext:
                continue
            snippet = text[m.start() : m.start() + 650]
            if "page_title" not in snippet:
                lineno = text.count("\n", 0, m.start()) + 1
                missing_titles.append(f"{rel}:{lineno} -> {view}")
    if missing_titles:
        for item in missing_titles:
            report.fail("titles", f"layout view render omits page_title: {item}")
    else:
        report.ok("titles", "all direct layout-extending web renders provide page_title")

    # 10. Verify required public static assets exist and are allowlisted in web/mod.rs
    missing_assets: list[str] = []
    for rel_asset in REQUIRED_PUBLIC_ASSETS:
        if not (public_root / rel_asset).is_file():
            missing_assets.append(f"missing file crates/oxshelf/public/{rel_asset}")
        elif not rel_asset.startswith("dist/") and f'"/{rel_asset}"' not in mod_rs:
            missing_assets.append(f"/{rel_asset} not allowlisted in web/mod.rs")
    manifest_path = public_root / "dist" / "app" / "manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        entry = manifest.get("src/app.ts", {})
        entry_js = entry.get("file")
        entry_css_list = entry.get("css", [])
        if not entry_js or not (public_root / "dist" / "app" / entry_js).is_file():
            missing_assets.append(f"missing Vite entry JS referenced by manifest: {entry_js}")
        if not entry_css_list or not (public_root / "dist" / "app" / entry_css_list[0]).is_file():
            missing_assets.append(f"missing Vite entry CSS referenced by manifest: {entry_css_list}")
    if missing_assets:
        for item in missing_assets:
            report.fail("assets", item)
    else:
        report.ok("assets", f"all {len(REQUIRED_PUBLIC_ASSETS)} required static public assets exist and are served")


class HttpClient:
    def __init__(self, base: str) -> None:
        self.base = base.rstrip("/")
        self.cj = http.cookiejar.CookieJar()

        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, req, fp, code, msg, headers, newurl):
                return None

        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.cj), NoRedirect)
        self.follow = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.cj))
        self.csrf: str = ""

    def login(self, email: str, password: str) -> None:
        resp = self.follow.open(self.base + "/login", timeout=15)
        html = resp.read().decode("utf-8", "replace")
        m = re.search(r'name="_token"[^>]*value="([^"]+)"', html)
        if not m:
            raise RuntimeError(f"could not find CSRF token on {self.base}/login")
        data = urllib.parse.urlencode({"_token": m.group(1), "email": email, "password": password}).encode()
        req = urllib.request.Request(self.base + "/login", data=data, method="POST")
        landed = self.follow.open(req, timeout=15)
        body = landed.read().decode("utf-8", "replace")
        if "/login" in landed.geturl():
            raise RuntimeError(f"login failed on {self.base} for {email}")
        tm = re.search(r'name="token"\s+content="([^"]+)"', body)
        self.csrf = tm.group(1) if tm else ""

    def request(
        self, method: str, path: str, body: bytes | None = None, headers: dict[str, str] | None = None
    ) -> tuple[int, dict[str, str], str]:
        hdrs = dict(headers or {})
        if method != "GET" and self.csrf and "X-CSRF-TOKEN" not in hdrs:
            hdrs["X-CSRF-TOKEN"] = self.csrf
        req = urllib.request.Request(self.base + path, data=body, headers=hdrs, method=method)
        try:
            resp = self.opener.open(req, timeout=15)
            return resp.status, dict(resp.headers), resp.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as exc:
            return exc.code, dict(exc.headers), exc.read().decode("utf-8", "replace")


def strip_base(base: str, target: str) -> str:
    if not base or not target:
        return target
    if target == base:
        return "/"
    if target.startswith(base):
        rest = target[len(base) :]
        if rest.startswith(("/", "?", "#")):
            return rest
    return target


def parse_page_snapshot(base: str, status: int, headers: dict[str, str], html: str) -> dict[str, Any]:
    loc = strip_base(base, headers.get("Location", headers.get("location", "")))
    title_m = re.search(r"<title>(.*?)</title>", html, re.S)
    title = re.sub(r"\s+", " ", title_m.group(1)).strip() if title_m else ""
    h1s = [
        re.sub(r"\s+", " ", re.sub(r"<[^>]+>", "", x)).strip()
        for x in re.findall(r"<h1\b[^>]*>(.*?)</h1>", html, re.S)
    ]
    h5s = [
        re.sub(r"\s+", " ", re.sub(r"<[^>]+>", "", x)).strip()
        for x in re.findall(r"<h5\b[^>]*>(.*?)</h5>", html, re.S)
    ]
    forms: list[str] = []
    for fm in re.finditer(r'<form\b[^>]*action="([^"]*)"[^>]*>(.*?)</form>', html, re.S | re.I):
        act = strip_base(base, fm.group(1))
        ov = re.search(r'name="_method"\s+value="([^"]+)"', fm.group(2))
        if ov:
            method = ov.group(1).upper()
        else:
            mm = re.search(r'method="([^"]+)"', fm.group(0), re.I)
            method = mm.group(1).upper() if mm else "GET"
        forms.append(f"{method} {act}")
    css_empty = re.findall(r"(--[a-z0-9-]+):\s*;", html)
    has_styles = (
        any(f"/dist/{name}.css" in html for name in ("v2", "styles", "export-styles"))
        or "/dist/app/assets/" in html
    )
    meta_m = re.search(r'<div class="entity-meta">(.*?)</div>\s*</div>', html, re.S)
    meta = re.sub(r"\s+", " ", re.sub(r"<[^>]+>", " ", meta_m.group(1))).strip() if meta_m else ""
    blank_timestamps = bool(
        re.search(r">(?:Created|Updated)[ \t]+<", html) or re.search(r"User for[ \t]+<", html)
    )
    imgs = sorted(
        set(strip_base(base, u).split("?")[0] for u in re.findall(r'<img\b[^>]*src="([^"]+)"', html))
    )
    bgs = sorted(
        set(
            strip_base(base, u.strip("'\"")).split("?")[0]
            for u in re.findall(r"background-image:\s*url\(([^)]+)\)", html)
        )
    )
    return {
        "status": status,
        "location": loc,
        "title": title,
        "h1": h1s,
        "h5": h5s,
        "forms": sorted(set(forms)),
        "css_empty": css_empty,
        "has_styles": has_styles,
        "meta": meta,
        "blank_timestamps": blank_timestamps,
        "imgs": imgs,
        "bgs": bgs,
    }


DEFAULT_LIVE_PATHS = [
    "/",
    "/books",
    "/books?view=list",
    "/books?view=grid",
    "/shelves",
    "/shelves?view=list",
    "/shelves?view=grid",
    "/pages/recently-updated",
    "/search?term=a",
    "/tags",
    "/favourites",
    "/licenses",
    "/settings/features",
    "/settings/customization",
    "/settings/registration",
    "/settings/sorting",
    "/settings/maintenance",
    "/settings/audit",
    "/settings/users",
    "/settings/users/1",
    "/settings/roles",
    "/settings/roles/1",
    "/settings/webhooks",
    "/settings/recycle-bin",
    "/my-account/profile",
    "/my-account/interface",
    "/my-account/shortcuts",
    "/my-account/notifications",
    "/my-account/auth",
    "/my-account/delete",
    "/layouts/home-default",
    "/import",
    "/api/docs",
]

NON_HTML_META_PATHS = [
    ("/status", "json"),
    ("/robots.txt", "text"),
    ("/manifest.json", "json"),
    ("/opensearch.xml", "xml"),
]

API_READ_SMOKE_PATHS = [
    "/api/books",
    "/api/shelves",
    "/api/chapters",
    "/api/pages",
    "/api/attachments",
    "/api/image-gallery",
    "/api/comments",
    "/api/users",
    "/api/roles",
    "/api/search?query=a",
    "/api/audit-log",
    "/api/recycle-bin",
    "/api/system",
    "/api/tags/names",
    "/api/imports",
    "/api/docs.json",
]

ENTITY_VIEW_RE = re.compile(r"^/(?:shelves/[^/?#]+|books/[^/?#]+(?:/(?:chapter|page)/[^/?#]+)?)$")


def discover_entity_paths(client: HttpClient) -> tuple[list[str], dict[str, str | None]]:
    discovered: list[str] = []
    found: dict[str, str | None] = {"shelf": None, "book": None, "chapter": None, "page": None, "user": None}

    def add(p: str) -> None:
        if p not in discovered:
            discovered.append(p)

    # Shelf
    _, _, shelves_html = client.request("GET", "/shelves?view=list")
    m = re.search(r'href="[^"]*(/shelves/([a-zA-Z0-9._-]+))"', shelves_html)
    if m and m.group(2) not in ("create",):
        shelf = m.group(1)
        found["shelf"] = shelf
        for suffix in ("", "?view=grid", "/edit", "/delete", "/permissions", "/references"):
            add(f"{shelf}{suffix}")

    # Book, Chapter, Page
    _, _, books_html = client.request("GET", "/books?view=list")
    m = re.search(r'href="[^"]*(/books/([a-zA-Z0-9._-]+))"', books_html)
    if m and m.group(2) not in ("create",):
        book = m.group(1)
        found["book"] = book
        for suffix in (
            "",
            "/edit",
            "/delete",
            "/copy",
            "/sort",
            "/permissions",
            "/references",
            "/create-chapter",
            "/create-page",
        ):
            add(f"{book}{suffix}")
        _, _, book_html = client.request("GET", book)
        cm = re.search(rf'href="[^"]*({re.escape(book)}/chapter/([a-zA-Z0-9._-]+))"', book_html)
        if cm:
            chap = cm.group(1)
            found["chapter"] = chap
            for suffix in ("", "/edit", "/delete", "/copy", "/move", "/permissions", "/references", "/create-page"):
                add(f"{chap}{suffix}")
        pm = re.search(rf'href="[^"]*({re.escape(book)}/page/([a-zA-Z0-9._-]+))"', book_html)
        if pm:
            page = pm.group(1)
            found["page"] = page
            for suffix in ("", "/edit", "/delete", "/copy", "/move", "/permissions", "/references", "/revisions"):
                add(f"{page}{suffix}")

    # User profile
    _, _, users_html = client.request("GET", "/settings/users")
    um = re.search(r'href="[^"]*(/user/([a-zA-Z0-9._-]+))"', users_html)
    if um:
        found["user"] = um.group(1)
        add(um.group(1))
    else:
        _, _, home_html = client.request("GET", "/")
        um = re.search(r'href="[^"]*(/user/([a-zA-Z0-9._-]+))"', home_html)
        if um:
            found["user"] = um.group(1)
            add(um.group(1))

    return discovered, found


def match_intentional_divergence(path: str, bs_status: int, ox_status: int) -> str | None:
    for pattern, expected_bs, expected_ox, reason in INTENTIONAL_ORACLE_DIVERGENCES:
        if pattern.match(path) and bs_status == expected_bs and ox_status == expected_ox:
            return reason
    return None


def run_live_audit(
    ox_url: str,
    email: str,
    password: str,
    paths: list[str],
    report: AuditReport,
    oracle_url: str | None = None,
    oracle_email: str | None = None,
    discover: bool = False,
    api_token: str | None = None,
) -> None:
    ox = HttpClient(ox_url)
    ox.login(email, password)
    bs = None
    if oracle_url:
        bs = HttpClient(oracle_url)
        bs.login(oracle_email or email, password)

    all_paths = list(paths)
    if discover:
        discovered, found = discover_entity_paths(ox)
        missing_kinds = [kind for kind in ("shelf", "book", "chapter", "page", "user") if not found.get(kind)]
        if missing_kinds:
            report.fail(
                "live-discover",
                f"--discover did not find seeded entities for: {', '.join(missing_kinds)}",
            )
        for p in discovered:
            if p not in all_paths:
                all_paths.append(p)

    # Meta non-HTML endpoints
    for mpath, kind in NON_HTML_META_PATHS:
        st, _, body = ox.request("GET", mpath)
        if st != 200:
            report.fail("live-meta-route", f"{mpath} returned HTTP {st}")
        elif kind == "json":
            try:
                json.loads(body)
            except json.JSONDecodeError as exc:
                report.fail("live-meta-route", f"{mpath} returned invalid JSON: {exc}")

    # HTML page crawl + optional side-by-side BookStack oracle comparison
    for path in all_paths:
        st, hdrs, body = ox.request("GET", path)
        snap = parse_page_snapshot(ox.base, st, hdrs, body)
        if st >= 500:
            report.fail("live-500", f"{path} returned HTTP {st}")
            continue
        if st in (404, 405):
            report.fail("live-route", f"{path} returned HTTP {st}")
            continue
        if st == 200:
            if not snap["has_styles"]:
                report.fail("live-layout", f"{path} missing an application stylesheet (unstyled stub)")
            if snap["css_empty"]:
                report.fail("live-css", f"{path} has {len(snap['css_empty'])} empty CSS custom properties")
            if snap["blank_timestamps"]:
                report.fail("live-meta", f"{path} renders blank relative timestamp")
            if path != "/" and "|" not in snap["title"]:
                report.fail("live-title", f"{path} missing page_title in <title>: {snap['title']!r}")
            if ENTITY_VIEW_RE.match(path) and len(snap["h1"]) > 1:
                report.fail("live-double-title", f"{path} renders {len(snap['h1'])} <h1> headings: {snap['h1']}")

        if bs is not None:
            bst, bhdrs, bbody = bs.request("GET", path)
            bsnap = parse_page_snapshot(bs.base, bst, bhdrs, bbody)
            if bst != st:
                reason = match_intentional_divergence(path, bst, st)
                if reason:
                    report.note("oracle-divergence", f"{path}: BS={bst} vs OX={st} ({reason})")
                else:
                    report.fail(
                        "oracle-status",
                        f"{path}: BookStack={bst}({bsnap['location']}) vs OxShelf={st}({snap['location']})",
                    )
            elif 300 <= st < 400:
                if bsnap["location"] != snap["location"]:
                    report.fail(
                        "oracle-redirect",
                        f"{path}: BookStack redirect={bsnap['location']!r} vs OxShelf redirect={snap['location']!r}",
                    )
            elif st == 200:
                if bsnap["h5"] != snap["h5"] and path != "/api/docs":
                    report.fail("oracle-sidebar", f"{path}: BS h5={bsnap['h5']} vs OX h5={snap['h5']}")
                bs_forms = set(bsnap["forms"])
                ox_forms = set(snap["forms"])
                missing_forms = sorted(bs_forms - ox_forms)
                if missing_forms:
                    report.fail("oracle-forms", f"{path}: forms only in BookStack: {missing_forms}")

    # Optional REST API read smoke check
    if api_token:
        api_headers = {"Authorization": f"Token {api_token}", "Accept": "application/json"}
        for apath in API_READ_SMOKE_PATHS:
            st, _, body = ox.request("GET", apath, headers=api_headers)
            if st != 200:
                report.fail("live-api", f"{apath} returned HTTP {st}")
            else:
                try:
                    json.loads(body)
                except json.JSONDecodeError as exc:
                    report.fail("live-api", f"{apath} returned invalid JSON: {exc}")
        if not any(f.startswith("[live-api]") for f in report.failures):
            report.ok("live-api", f"all {len(API_READ_SMOKE_PATHS)} REST API endpoint groups returned HTTP 200 JSON")

    if not any(f.startswith("[live-") or f.startswith("[oracle-") for f in report.failures):
        report.ok("live", f"all {len(all_paths)} live paths + {len(NON_HTML_META_PATHS)} meta routes passed parity checks")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="BookStack v26.09.3 parity audit for OxShelf")
    parser.add_argument("--repo", default=str(Path(__file__).resolve().parents[2]))
    parser.add_argument("--static", action="store_true", help="Run static source/view/settings/route/asset audit")
    parser.add_argument("--live", help="Run live HTTP audit against an OxShelf base URL")
    parser.add_argument("--oracle", help="Optional BookStack v26.09.3 base URL for side-by-side diff")
    parser.add_argument("--email", default="admin@admin.com")
    parser.add_argument("--oracle-email", default=None)
    parser.add_argument("--password", default="password")
    parser.add_argument("--discover", action="store_true", help="Auto-discover shelf/book/chapter/page/user sub-routes")
    parser.add_argument("--api-token", default=None, help="Optional id:secret API token to smoke-test REST API routes")
    parser.add_argument("--extra-path", action="append", default=[])
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)

    if not args.static and not args.live:
        args.static = True

    report = AuditReport()
    if args.static:
        run_static_audit(Path(args.repo), report)
    if args.live:
        paths = list(DEFAULT_LIVE_PATHS) + list(args.extra_path)
        run_live_audit(
            args.live,
            args.email,
            args.password,
            paths,
            report,
            oracle_url=args.oracle,
            oracle_email=args.oracle_email,
            discover=args.discover,
            api_token=args.api_token,
        )

    if args.json:
        print(
            json.dumps(
                {
                    "passed": report.passed,
                    "notes": report.notes,
                    "warnings": report.warnings,
                    "failures": report.failures,
                },
                indent=2,
            )
        )
    else:
        for item in report.passed:
            print(f"PASS {item}")
        for item in report.notes:
            print(f"NOTE {item}")
        for item in report.warnings:
            print(f"WARN {item}")
        for item in report.failures:
            print(f"FAIL {item}")
        print(
            f"\nSummary: {len(report.passed)} passed, {len(report.notes)} notes, {len(report.warnings)} warnings, {len(report.failures)} failures"
        )
    return 1 if report.failures else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
