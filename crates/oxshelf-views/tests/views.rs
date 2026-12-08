//! Integration tests against the pinned views and presentation data.
use oxshelf_views::ViewEngine;
use std::path::Path;

const BASE_VIEW_COUNT: usize = 323;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../oxshelf"))
}

#[test]
fn all_views_compile() -> Result<(), oxshelf_views::ViewError> {
    assert_eq!(ViewEngine::new(root(), None)?.compile_all()?, BASE_VIEW_COUNT);
    Ok(())
}

#[test]
fn smoke_renders_bookstack_screens_at_both_mounts() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let shelf = json!({"id": 8, "type": "bookshelf", "name": "Engineering shelf", "url": "/shelves/engineering", "books": []});
    let book = json!({"id": 3, "type": "book", "name": "Team handbook", "url": "/books/handbook", "excerpt": "Getting started"});
    let chapter = json!({"id": 4, "type": "chapter", "name": "Getting started", "url": "/books/handbook/chapter/start", "book": book});
    let page = json!({"id": 5, "type": "page", "name": "Welcome guide", "url": "/books/handbook/page/welcome", "book": book, "chapter": chapter,
        "has_chapter": true, "text": "Welcome", "html": "<p>Welcome from the handbook.</p>", "markdown": "Welcome", "attachments": [], "tags": []});
    let user = json!({"id": 7, "name": "Jane Van Placeholder", "email": "jane@example.test", "edit_url": "/settings/users/7",
        "profile_url": "/user/jane", "roles": [], "is_guest": false});
    let sort = json!({"sort": "name", "order": "asc", "type": "books", "options": {"name": "Name", "created": "Created"}, "use_query": true});
    let list_options = json!({"search": "", "sort_control": sort});
    let shared = json!({
        "page_title": "OxShelf", "view": "list", "list_options": list_options, "books": [book], "shelves": [shelf],
        "book": book, "shelf": shelf, "chapter": chapter, "page": page, "users": [user],
        "sorted_visible_shelf_books": [book], "book_children": [], "pages": [],
        "roles": [{"id": 8, "display_name": "Shelf editors", "mfa_enforced": true, "description": "Edits shelves", "users_count": 2, "permissions_count": 3}],
        "deletions": [{"url": "/settings/recycle-bin/12", "deletable": {"type": "page", "name": "Archived notes", "parent": book},
            "deleter": null, "created_at": "2026-12-01"}],
        "auth_method": "standard", "social_drivers": {"google": "Google"}, "view_blocks": {
            "home-default:center": [{"view": "home.parts.default-card-recently-viewed-or-recent-books", "data": {"recents": []}}]
        },
        "comment_tree": {"enabled": false}, "comments": {"enabled": false}, "watch_options": {"can_watch": false},
        "editor": "wysiwyg2024", "is_draft": false, "is_draft_revision": false, "drafts_enabled": true,
        "image_types": [], "search_results": [], "tags": []
    });
    let cases = [
        ("auth.login", "Log In", true),
        ("home.default", "My Recently Viewed", true),
        ("shelves.index", "Engineering shelf", false),
        ("shelves.show", "Engineering shelf", false),
        ("books.index", "Team handbook", false),
        ("books.show", "Team handbook", false),
        ("chapters.show", "Getting started", false),
        ("pages.show", "Welcome from the handbook.", true),
        ("pages.edit", "page-editor@titleContainer", true),
        ("settings.roles.index", "Shelf editors", false),
        ("settings.users.index", "Jane Van Placeholder", false),
        ("settings.recycle-bin.index", "Archived notes", false),
        ("errors.404", "Page Not Found", false),
    ];
    let mut failures = Vec::new();
    for mount in ["/", "/kb"] {
        let base = mount.trim_end_matches('/');
        for (screen, expected, form) in cases {
            let req = RenderRequestContext {
                app_url: mount.into(),
                current_url: format!("{base}/example"),
                csp_nonce: "nonce-123".into(),
                csrf_token: "request-token".into(),
                asset_version: "v26.09.3".into(),
                user: if screen == "auth.login" || screen == "errors.404" {
                    None
                } else {
                    user.as_object().cloned()
                },
                permissions: [
                    ("settings-manage".into(), true),
                    ("view:any:bookshelf".into(), true),
                    ("view:bookshelf:8".into(), true),
                    ("view:book:3".into(), true),
                    ("view:chapter:4".into(), true),
                    ("view:page:5".into(), true),
                ]
                .into(),
                settings: json!({"app-name": "OxShelf", "app-name-header": true})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                ..Default::default()
            };
            match engine.render(screen, shared.clone(), &req) {
                Ok(html) => {
                    let app_js = format!("{base}/dist/app.js?version=v26.09.3");
                    let styles = format!("{base}/dist/styles.css?version=v26.09.3");
                    for needle in [expected, &app_js, &styles, "<svg", "nonce=\"nonce-123\""] {
                        if !html.contains(needle) {
                            failures.push(format!("{mount} {screen}: missing {needle:?}"));
                        }
                    }
                    if screen == "pages.edit" {
                        for hook in [
                            "component=\"wysiwyg-editor\"",
                            "window.editor_translations",
                            "refs=\"wysiwyg-editor@input\"",
                            "name=\"_method\" value=\"PUT\"",
                        ] {
                            if !html.contains(hook) {
                                failures.push(format!("{mount} {screen}: missing editor hook {hook:?}"));
                            }
                        }
                    }
                    if form && !html.contains("name=\"_token\" value=\"request-token\"") {
                        failures.push(format!("{mount} {screen}: missing CSRF input"));
                    }
                }
                Err(error) => failures.push(format!("{mount} {screen}: {error}")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[test]
fn base_and_themed_icons_are_confined() -> Result<(), Box<dyn std::error::Error>> {
    use oxblade_icons::Attributes;
    use oxshelf_views::IconRegistry;
    use std::fs;

    let base = root().join("resources/icons");
    let theme = tempfile::tempdir()?;
    fs::write(
        theme.path().join("book.svg"),
        r#"<svg viewBox="0 0 42 42"><path d="M1 1"/></svg>"#,
    )?;
    let registry = IconRegistry::new(&base, Some(theme.path()))?;
    for name in ["book", "page", "bookshelf", "chapter", "auth/google"] {
        let html = registry.render(name, Attributes::new())?;
        assert!(html.contains("<svg"));
        assert!(html.contains("class=\"svg-icon\""));
        assert!(html.contains(&format!("data-icon=\"{name}\"")));
        assert!(html.contains("role=\"presentation\""));
    }
    let html = registry.render(
        "book",
        Attributes::new()
            .set("class", "text-book")
            .set("style", "width: 1em"),
    )?;
    assert!(html.contains("viewBox=\"0 0 42 42\""));
    assert!(html.contains("class=\"text-book\""));
    assert!(html.contains("style=\"width: 1em\""));
    for name in [
        "../etc/passwd",
        "/page",
        "auth/../page",
        "auth//google",
        "auth.google",
        "auth\\google",
    ] {
        assert!(registry.render(name, Attributes::new()).is_err(), "{name}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base.join("page.svg"), theme.path().join("linked.svg"))?;
        std::os::unix::fs::symlink(base.join("auth"), theme.path().join("aliased"))?;
        for name in ["linked", "aliased/google"] {
            assert!(registry.render(name, Attributes::new()).is_err());
        }
    }
    Ok(())
}

#[test]
fn public_files_are_confined_and_typed() -> std::io::Result<()> {
    use oxshelf_views::resolve_public_asset;
    use std::fs;
    let public = root().join("public");
    for (name, mime) in [
        ("dist/app.js", "text/javascript; charset=utf-8"),
        ("dist/styles.css", "text/css; charset=utf-8"),
        ("icon.png", "image/png"),
        ("loading.gif", "image/gif"),
        ("icon.ico", "image/vnd.microsoft.icon"),
    ] {
        let asset = resolve_public_asset(&public, name)?;
        assert_eq!(asset.content_type, mime);
        assert!(asset.file.metadata()?.len() > 0);
    }
    for file in [
        "/dist/app.js",
        "../secret.js",
        "dist/../icon.png",
        "dist//app.js",
        "dist/%2e%2e/icon.png",
        "dist\\app.js",
    ] {
        assert!(resolve_public_asset(&public, file).is_err(), "{file}");
    }
    let temp = tempfile::tempdir()?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(public.join("dist"), temp.path().join("alias"))?;
        std::os::unix::fs::symlink(public.join("icon.png"), temp.path().join("icon.png"))?;
        assert!(resolve_public_asset(temp.path(), "alias/app.js").is_err());
        assert!(resolve_public_asset(temp.path(), "icon.png").is_err());
    }
    fs::write(temp.path().join("outside.php"), "ignored")?;
    assert!(resolve_public_asset(temp.path(), "outside.php").is_err());
    Ok(())
}

#[test]
fn exported_catalogs_and_localized_render() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_lang::{Catalogs, Number, Translator};
    use oxshelf_views::RenderRequestContext;
    use std::fs;

    let path = root().join("lang");
    let locales = fs::read_dir(&path)?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!(locales.len(), 53);
    let mut files = 0;
    for locale in locales {
        files += fs::read_dir(locale.path())?.count();
    }
    assert_eq!(files, 689);
    let catalogs = Catalogs::load(&path, None, "en")?;
    assert_eq!(catalogs.translate("common.save", &[], Some("de")), "Speichern");
    assert_eq!(catalogs.translate("entities.books", &[], Some("fr")), "Livres");
    assert_eq!(catalogs.translate("auth.log_in", &[], Some("en")), "Log in");
    assert_eq!(
        catalogs.plural("entities.x_pages", Number::from(2), &[], Some("de")),
        "2 Seiten"
    );

    let req = RenderRequestContext {
        locale: "fr".into(),
        csrf_token: "csrf<&".into(),
        old_input: [("email".into(), serde_json::json!("old@example.test"))]
            .into_iter()
            .collect(),
        errors: [(
            "default".into(),
            serde_json::json!({"email": ["Adresse invalide"]}),
        )]
        .into_iter()
        .collect(),
        session: [("success".into(), serde_json::json!("<b>Flash</b>\nDone"))]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let html = ViewEngine::new(root(), None)?.render(
        "auth.login",
        serde_json::json!({"auth_method": "standard", "social_drivers": {}}),
        &req,
    )?;
    assert!(html.contains("lang=\"fr-FR\""));
    assert!(html.contains("Se Connecter"));
    assert!(html.contains("old@example.test"));
    assert!(html.contains("Adresse invalide"));
    assert!(html.contains("&lt;b&gt;Flash&lt;/b&gt;<br>"));
    assert!(html.contains("name=\"_token\" value=\"csrf&lt;&amp;\""));
    Ok(())
}

#[test]
fn theme_overrides_base_view_icon_and_catalog() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;
    use std::fs;

    let theme = tempfile::tempdir()?;
    for directory in ["views/errors", "icons", "lang/en"] {
        fs::create_dir_all(theme.path().join(directory))?;
    }
    fs::write(
        theme.path().join("views/errors/404.blade.html"),
        "@include('errors.parts.not-found-text', { title: trans('common.save'), subtitle: '', details: '' }) @icon('book')",
    )?;
    fs::write(
        theme.path().join("icons/book.svg"),
        r#"<svg viewBox="0 0 42 42"><path d="M1 1"/></svg>"#,
    )?;
    fs::write(theme.path().join("lang/en/common.json"), r#"{"save":"Keep"}"#)?;
    let engine = ViewEngine::new(root(), Some(theme.path()))?;
    assert_eq!(engine.compile_all()?, BASE_VIEW_COUNT + 1);
    let html = engine.render("errors.404", json!({}), &RenderRequestContext::default())?;
    assert!(html.contains("Keep"));
    assert!(html.contains("viewBox=\"0 0 42 42\""));
    assert!(html.contains("data-icon=\"book\""));
    Ok(())
}

fn edit_data(page: serde_json::Value, editor: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "page": page, "editor": editor, "is_draft": false, "is_draft_revision": false,
        "drafts_enabled": true, "image_types": [],
    })
}

#[test]
fn failed_login_renders_email_but_never_passwords() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;
    use std::fs;

    let theme = tempfile::tempdir()?;
    fs::create_dir(theme.path().join("views"))?;
    fs::write(
        theme.path().join("views/probe.blade.html"),
        "{{ old('email') }}|{{ old('password', 'filtered') }}|{{ old('PaSsWoRd_CoNfIrMaTiOn', 'filtered') }}|{{ old('CURRENT_PASSWORD', 'filtered') }} @include('form.password', {name: 'pin'})",
    )?;
    let request = RenderRequestContext {
        old_input: [
            ("email".into(), json!("saved@example.test")),
            ("password".into(), json!("submitted-password-marker")),
            ("PaSsWoRd_CoNfIrMaTiOn".into(), json!("confirmation-marker")),
            ("CURRENT_PASSWORD".into(), json!("current-password-marker")),
            ("pin".into(), json!("pin-marker")),
        ]
        .into_iter()
        .collect(),
        errors: [("default".into(), json!({"email": ["Invalid login"]}))]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let engine = ViewEngine::new(root(), Some(theme.path()))?;
    let html = engine.render(
        "auth.login",
        json!({"auth_method": "standard", "social_drivers": {}}),
        &request,
    )?;
    assert!(html.contains("Invalid login"));
    assert!(html.contains(r#"value="saved@example.test""#));
    assert!(html.contains(r#"type="password""#));
    assert!(!html.contains("submitted-password-marker"));

    let probe = engine.render("probe", json!({}), &request)?;
    assert!(
        probe.contains("saved@example.test|filtered|filtered|filtered"),
        "{probe}"
    );
    assert!(probe.contains(r#"type="password" id="pin""#));
    for secret in [
        "submitted-password-marker",
        "confirmation-marker",
        "current-password-marker",
        "pin-marker",
    ] {
        assert!(!probe.contains(secret), "{probe}");
    }
    Ok(())
}

#[test]
fn page_edit_action_cannot_leave_the_mount() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    for (app_url, mount) in [("/", ""), ("/kb", "/kb"), ("https://app.example.test/kb", "/kb")] {
        let request = RenderRequestContext {
            app_url: app_url.into(),
            ..Default::default()
        };
        for (path, expected) in [
            ("https://evil.test/post", "/"),
            ("//evil.test/post", "/"),
            ("..\\evil.test", "/"),
            ("javascript:alert(1)", "/"),
            ("/kb/%2e%2e/outside", "/"),
            ("/books/guide/page/start", "/books/guide/page/start"),
        ] {
            let html = engine.render(
                "pages.edit",
                edit_data(json!({"id": 5, "url": path, "name": "Welcome", "tags": []}), None),
                &request,
            )?;
            assert!(
                html.contains(&format!(
                    r#"<form action="{mount}{expected}" autocomplete="off" data-page-id="5" method="POST""#
                )),
                "{app_url} {path}"
            );
        }
    }
    Ok(())
}

#[test]
fn header_books_link_keeps_route_when_mount_is_books() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let request = RenderRequestContext {
        app_url: "http://localhost/books".into(),
        settings: [("app-public".into(), json!(true))].into_iter().collect(),
        ..Default::default()
    };
    let html = engine.render("layouts.parts.header-links", json!({}), &request)?;
    assert!(
        html.contains(r#"href="/books/books" data-shortcut="books_view""#),
        "{html}"
    );
    Ok(())
}

#[test]
fn projected_links_respect_root_and_subdirectory_mounts() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    for mount in ["/", "/kb"] {
        let base = mount.trim_end_matches('/');
        let request = RenderRequestContext {
            app_url: mount.into(),
            permissions: [("users-manage".into(), true)].into_iter().collect(),
            ..Default::default()
        };
        let row = engine.render(
            "settings.parts.table-user",
            json!({"user": {
                "edit_url": "/settings/users/7", "name": "Sam"
            }}),
            &request,
        )?;
        assert!(row.contains(&format!(r#"href="{base}/settings/users/7""#)));
        let features = engine.render(
            "settings.categories.features",
            json!({"category": "features", "version": "0.1.0", "guest_user": {
                "edit_url": "/settings/users/8"
            }}),
            &request,
        )?;
        assert!(features.contains(&format!(r#"href="{base}/settings/users/8""#)));
        let tag = engine.render(
            "entities.tag",
            json!({"tag": {
                "name": "team", "value": "engineering", "highlight_name": false, "highlight_value": false,
                "name_url": "/tags?name=team",
                "value_url": "/tags?name=team&value=engineering"
            }}),
            &request,
        )?;
        assert!(tag.contains(&format!(r#"href="{base}/tags?name=team""#)));
        assert!(tag.contains(&format!(r#"href="{base}/tags?name=team&amp;value=engineering""#)));
    }
    Ok(())
}

#[test]
fn asset_version_is_present_by_default_and_when_explicitly_empty() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let mut request = RenderRequestContext {
        csp_nonce: "nonce-123".into(),
        ..Default::default()
    };
    assert!(!request.asset_version.is_empty());
    for clear in [false, true] {
        if clear {
            request.asset_version.clear();
        }
        let html = engine.render("errors.404", json!({}), &request)?;
        assert!(html.contains(r#"href="/dist/styles.css?version=v26.09.3""#));
        assert!(html.contains(r#"src="/dist/app.js?version=v26.09.3" type="module" nonce="nonce-123""#));
    }
    Ok(())
}

#[test]
fn editors_offer_all_stock_choices_and_legacy_pages_render_tinymce() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let request = RenderRequestContext {
        app_url: "/kb".into(),
        csp_nonce: "nonce-123".into(),
        permissions: [("editor-change".into(), true)].into_iter().collect(),
        settings: [("app-editor".into(), json!("wysiwyg"))].into_iter().collect(),
        ..Default::default()
    };
    let html = engine.render(
        "settings.categories.customization",
        json!({"category": "customization", "version": "0.1.0"}),
        &request,
    )?;
    assert!(html.contains(r#"selected  value="wysiwyg""#), "{html}");
    assert!(html.contains(r#"value="markdown""#));
    assert!(html.contains(r#"value="wysiwyg2024""#), "{html}");

    let model = json!({"id": 5, "url": "/books/guide/page/start", "editor": "wysiwyg", "name": "Welcome", "tags": [], "markdown": "Welcome"});
    let legacy = engine.render("pages.edit", edit_data(model.clone(), None), &request)?;
    let projected_legacy =
        engine.render("pages.edit", edit_data(model.clone(), Some("wysiwyg")), &request)?;
    for html in [&legacy, &projected_legacy] {
        assert!(html.contains(r#"component="wysiwyg-editor-tinymce""#));
        assert!(html.contains(r#"name="editor" value="wysiwyg""#));
        assert!(html.contains("?editor=markdown-clean"));
        assert!(html.contains("/kb/libs/tinymce/tinymce.min.js"));
    }
    let markdown = engine.render("pages.edit", edit_data(model.clone(), Some("markdown")), &request)?;
    assert!(markdown.contains(r#"component="markdown-editor""#));
    assert!(markdown.contains("?editor=wysiwyg2024"));
    assert!(markdown.contains(r#"?editor=wysiwyg""#));
    assert!(!markdown.contains("/libs/tinymce"));
    let lexical = engine.render("pages.edit", edit_data(model, Some("wysiwyg2024")), &request)?;
    assert!(lexical.contains(r#"component="wysiwyg-editor""#));
    assert!(!lexical.contains("/libs/tinymce"));
    Ok(())
}

#[test]
fn unicode_theme_views_compile_and_render() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;
    use std::fs;

    let theme = tempfile::tempdir()?;
    let views = theme.path().join("views");
    fs::create_dir(&views)?;
    let template = views.join("café.blade.html");
    fs::write(&template, "<p>Café</p>")?;

    let engine = ViewEngine::new(root(), Some(theme.path()))?;
    let base_count = ViewEngine::new(root(), None)?.compile_all()?;
    assert_eq!(engine.compile_all()?, base_count + 1);
    let request = RenderRequestContext::default();
    assert_eq!(engine.render("café", json!({}), &request)?, "<p>Café</p>");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&template, views.join("café-lié.blade.html"))?;
        assert!(engine.render("café-lié", json!({}), &request).is_err());
        assert!(
            matches!(engine.compile_all(), Err(oxshelf_views::ViewError::Compile(msg)) if msg.contains("symlinks are not allowed"))
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn render_and_compile_reject_symlinked_templates_and_roots() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    let theme = tempfile::tempdir()?;
    let views = theme.path().join("views");
    fs::create_dir_all(views.join("errors"))?;
    let template = views.join("errors/404.blade.html");
    // A symlinked theme override must fail, not fall back to the real base template.
    let target = root().join("resources/views/errors/404.blade.html");
    let engine = ViewEngine::new(root(), Some(theme.path()))?;
    symlink(&target, &template)?;
    assert!(
        engine
            .render("errors.404", json!({}), &RenderRequestContext::default())
            .is_err()
    );
    let compile = engine.compile_all();
    assert!(
        matches!(compile, Err(oxshelf_views::ViewError::Compile(msg)) if msg.contains("symlinks are not allowed"))
    );

    fs::remove_file(template)?;
    fs::remove_dir_all(&views)?;
    symlink(root().join("resources/views"), &views)?;
    assert!(
        engine
            .render("errors.404", json!({}), &RenderRequestContext::default())
            .is_err()
    );
    assert!(engine.compile_all().is_err());
    assert!(ViewEngine::new(root(), Some(theme.path())).is_err());
    Ok(())
}

#[test]
fn empty_and_archived_only_comments_use_the_empty_active_state() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let request = RenderRequestContext {
        permissions: [("comment-create-all".into(), true)].into_iter().collect(),
        ..Default::default()
    };
    let branch = json!([
        {"comment": {"id": 8, "local_id": 1, "archived": true, "created_by": null, "created_at_absolute": "", "created_at_relative": "", "is_updated": false, "parent_id": null, "content_ref": null, "safe_html": "<p>Archived note</p>"}},
        null
    ]);
    for archived in [vec![], vec![branch]] {
        let has_archive = !archived.is_empty();
        let comments = json!({
            "enabled": true, "active": [], "active_thread_count": 0,
            "archived_thread_count": archived.len(), "archived": archived
        });
        let page = engine.render(
            "pages.show",
            json!({"page": {"id": 5, "type": "page", "name": "Welcome", "book": {"id": 3, "type": "book", "name": "Handbook", "url": "/books/guide"}, "has_chapter": false, "text": "Welcome", "html": "<p>Welcome</p>"}, "comment_tree": comments}),
            &request,
        )?;
        assert!(page.contains(r#"refs="page-comments@add-button-container""#));
        assert!(!page.contains(r#"refs="page-comments@addButtonContainer""#));
        assert_eq!(page.contains("Archived note"), has_archive);
        let toolbox = engine.render(
            "pages.parts.toolbox-comments",
            json!({"comments": comments}),
            &request,
        )?;
        assert!(toolbox.contains(r#"<p class="italic text-muted">No comments to display</p>"#));
        assert_eq!(toolbox.contains("Archived note"), has_archive);
    }
    Ok(())
}

#[test]
fn page_show_expands_the_current_chapter_in_book_navigation() -> Result<(), oxshelf_views::ViewError> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let request = RenderRequestContext {
        app_url: "/kb".into(),
        ..Default::default()
    };
    let book = json!({"id": 3, "type": "book", "name": "Handbook", "url": "/books/guide"});
    let chapter =
        json!({"id": 4, "type": "chapter", "name": "Getting started", "url": "/books/guide/chapter/start"});
    let page = json!({"id": 5, "type": "page", "name": "Welcome", "url": "/books/guide/page/start",
        "chapter": chapter, "book": book, "has_chapter": true, "draft": false, "text": "Welcome", "html": "<p>Welcome</p>"});
    let current_chapter = json!({
        "id": 4, "type": "chapter", "name": "Getting started", "url": "/books/guide/chapter/start", "visible_pages": [page]
    });
    let other_chapter = json!({
        "id": 6, "type": "chapter", "name": "Next steps", "url": "/books/guide/chapter/next",
        "visible_pages": [{"id": 7, "type": "page", "name": "Next", "draft": false, "url": "/books/guide/page/next"}]
    });
    let html = engine.render(
        "pages.show",
        json!({
            "page": page, "comment_tree": {"enabled": false},
            "view_blocks": {"pages-show:left": [{
                "view": "entities.book-tree",
                "data": {"current": page, "book": book, "book_tree": [current_chapter, other_chapter]}
            }]}
        }),
        &request,
    )?;
    let toggles: Vec<_> = html.split(r#"refs="chapter-contents@toggle""#).skip(1).collect();
    assert_eq!(toggles.len(), 2);
    assert!(toggles[0].starts_with("\n            aria-expanded=\"true\""));
    assert!(toggles[1].starts_with("\n            aria-expanded=\"false\""));
    Ok(())
}

#[test]
fn oxblade_icons_blade_directive_and_component_render_on_oxblade_034()
-> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;
    use std::fs;

    let theme = tempfile::tempdir()?;
    let views = theme.path().join("views");
    fs::create_dir(&views)?;
    fs::write(
        views.join("icon-check.blade.html"),
        r#"@svg('book')|<x-icon name="book" class="custom-icon" />"#,
    )?;
    let engine = ViewEngine::new(root(), Some(theme.path()))?;
    let html = engine.render("icon-check", json!({}), &RenderRequestContext::default())?;
    let mut parts = html.split('|');
    let directive = parts.next().ok_or("missing @svg output")?;
    let component = parts.next().ok_or("missing <x-icon> output")?;
    assert!(directive.contains("<svg") && directive.contains("svg-icon"));
    assert!(component.contains("<svg") && component.contains("custom-icon"));
    Ok(())
}

#[test]
fn editor_help_uses_stock_shortcuts_and_mounted_license_links() -> Result<(), oxshelf_views::ViewError> {
    let engine = ViewEngine::new(root(), None)?;
    let request = oxshelf_views::RenderRequestContext {
        app_url: "/kb".into(),
        ..Default::default()
    };
    for (view, project, license) in [
        (
            "help.tinymce",
            "https://www.tiny.cloud/",
            "/kb/libs/tinymce/license.txt",
        ),
        ("help.wysiwyg", "https://lexical.dev/", "/kb/licenses"),
    ] {
        let html = engine.render(view, serde_json::json!({}), &request)?;
        assert!(html.contains(project), "{html}");
        assert!(html.contains(license), "{html}");
        assert!(html.contains("Shortcuts"), "{html}");
    }
    Ok(())
}

#[test]
fn editor_translations_use_english_phrases_and_current_request_catalog()
-> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::{Value, json};
    use std::fs;

    let theme = tempfile::tempdir()?;
    for (locale, phrase) in [("en", "Insert callout"), ("fr", "Insérer un encadré")] {
        let dir = theme.path().join("lang").join(locale);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("editor.json"),
            json!({"insert_callout":phrase}).to_string(),
        )?;
    }
    fs::create_dir_all(theme.path().join("lang/es_AR"))?;
    fs::write(
        theme.path().join("lang/es_AR/editor.json"),
        r#"{"save":"Guardar tema","general":null,"close":"","theme_only":"Only in the theme"}"#,
    )?;
    let engine = ViewEngine::new(root(), Some(theme.path()))?;
    let render_map = |locale: &str| -> Result<Value, Box<dyn std::error::Error>> {
        let request = RenderRequestContext {
            locale: locale.into(),
            csp_nonce: "local-nonce".into(),
            ..Default::default()
        };
        let html = engine.render("form.editor-translations", json!({}), &request)?;
        assert!(html.contains(r#"nonce="local-nonce""#));
        let (_, script) = html
            .split_once("window.editor_translations = ")
            .ok_or("missing editor map")?;
        let (encoded, _) = script.rsplit_once(';').ok_or("unterminated assignment")?;
        Ok(serde_json::from_str(encoded)?)
    };

    let de = render_map("de")?;
    assert_eq!(de["Save"], "Speichern");
    assert_eq!(de["None"], "Keine", "later duplicate English phrase wins");
    assert!(de.get("save").is_none());
    let es = render_map("es_AR")?;
    assert_eq!(es["Save"], "Guardar tema");
    assert_eq!(
        es["General"], "General",
        "fallback goes straight to English, not es"
    );
    assert_eq!(es["Close"], "");
    assert!(es.get("theme_only").is_none());
    assert_eq!(es["Insert callout"], "Insert callout");
    let fr = render_map("fr")?;
    assert_eq!(fr["Save"], "Sauvegarder");
    assert_eq!(fr["Insert callout"], "Insérer un encadré");
    let en = render_map("en")?;
    assert_eq!(en["Save"], "Save");
    assert_eq!(en["Insert callout"], "Insert callout");
    Ok(())
}

#[test]
fn renders_all_pinned_locales_and_editor_phrases() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_lang::{Catalogs, LocaleManager, Translator};
    use oxshelf_views::RenderRequestContext;
    use serde_json::{Value, json};
    use std::{collections::BTreeSet, fs};

    let lang = root().join("lang");
    let catalogs = Catalogs::load(&lang, None, "en")?;
    let engine = ViewEngine::new(root(), None)?;
    let directories: BTreeSet<_> = fs::read_dir(&lang)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            entry
                .file_type()
                .ok()?
                .is_dir()
                .then(|| entry.file_name().to_string_lossy().into_owned())
        })
        .collect();
    let pinned: BTreeSet<_> = LocaleManager::locale_map()
        .iter()
        .map(|(locale, _)| (*locale).to_owned())
        .collect();
    assert_eq!(directories, pinned);
    assert_eq!(pinned.len(), 53);
    let english: Value = serde_json::from_slice(&fs::read(lang.join("en/editor.json"))?)?;
    let english = english.as_object().ok_or("English editor must be a catalog")?;
    let mut rtl = BTreeSet::new();
    for &(locale, iso) in LocaleManager::locale_map() {
        // The pinned catalog calls this key "homepage", not "home".
        for key in ["common.homepage", "entities.books", "editor.save", "editor.undo"] {
            let translated = catalogs.translate(key, &[], Some(locale));
            assert_ne!(translated, key, "{locale}: {key}");
            assert!(!translated.is_empty(), "{locale}: {key}");
        }
        let req = RenderRequestContext {
            locale: locale.into(),
            ..Default::default()
        };
        let html = engine.render(
            "auth.login",
            json!({"auth_method":"standard","social_drivers":{}}),
            &req,
        )?;
        assert!(
            html.contains(&format!("lang=\"{}\"", iso.replace('_', "-"))),
            "{locale}"
        );
        if html.contains("dir=\"rtl\"") {
            rtl.insert(locale);
        } else {
            assert!(html.contains("dir=\"ltr\""), "{locale}");
        }
        let html = engine.render("form.editor-translations", json!({}), &req)?;
        let line = html
            .split_once("window.editor_translations = ")
            .ok_or("missing JS editor map")?
            .1;
        let actual: Value = serde_json::from_str(line.split_once(";\n").ok_or("missing JS terminator")?.0)?;
        let local: Value = serde_json::from_slice(&fs::read(lang.join(locale).join("editor.json"))?)?;
        let expected = english
            .iter()
            .filter_map(|(key, phrase)| {
                Some((
                    phrase.as_str()?.to_owned(),
                    local
                        .get(key)
                        .filter(|line| line.is_string())
                        .unwrap_or(phrase)
                        .clone(),
                ))
            })
            .collect::<serde_json::Map<_, _>>();
        assert_eq!(actual, Value::Object(expected), "{locale}");
    }
    assert_eq!(rtl, BTreeSet::from(["ar", "fa", "he"]));
    Ok(())
}

#[test]
fn theme_resource_collisions_and_adjacent_view_priority() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::{ThemeViews, resolve_theme_asset};
    use serde_json::json;
    use std::{fs, io::Read};

    let theme = tempfile::tempdir()?;
    let theme = theme.path();
    let paths = [theme.join("modules/a"), theme.join("modules/z")];
    let write = |path: &Path, text: &str| -> std::io::Result<()> {
        fs::create_dir_all(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
        fs::write(path, text)
    };
    for (index, module) in paths.iter().enumerate() {
        for name in ["module", "compat", "top"] {
            write(
                &module.join(format!("views/{name}.blade.html")),
                &format!("module-{index}"),
            )?;
        }
        for name in ["book", "page"] {
            write(
                &module.join(format!("icons/{name}.svg")),
                &format!(r#"<svg viewBox="0 0 1{index} 11"><path d="M1 1"/></svg>"#),
            )?;
        }
        for name in ["one.js", "two.js"] {
            write(&module.join(format!("public/{name}")), &format!("module-{index}"))?;
        }
    }
    write(&theme.join("views/compat.blade.html"), "compat")?;
    write(&theme.join("views/top.blade.html"), "compat-loser")?;
    write(&theme.join("top.blade.html"), "top")?;
    write(
        &theme.join("icons/book.svg"),
        r#"<svg viewBox="0 0 42 42"><path d="M1 1"/></svg>"#,
    )?;
    write(&theme.join("public/two.js"), "top")?;
    write(
        &theme.join("host.blade.html"),
        "@include('target', { foo: 'shared' }) @icon('book') @icon('page') @icon('chapter')",
    )?;
    write(&theme.join("target.blade.html"), "T{{ foo }}")?;
    for name in ["a", "b", "c", "d"] {
        write(
            &theme.join(format!("{name}.blade.html")),
            &format!("{name}{{{{ foo }}}}"),
        )?;
    }
    let mut adjacent = ThemeViews::default();
    adjacent.render_before("target", "b", 50)?;
    adjacent.render_before("target", "a", -1)?;
    adjacent.render_after("target", "d", 50)?;
    adjacent.render_after("target", "c", 30)?;
    let engine = ViewEngine::with_theme_views(root(), Some(theme), &paths, adjacent)?;
    for (name, expected) in [("module", "module-1"), ("compat", "compat"), ("top", "top")] {
        assert_eq!(engine.render(name, json!({}), &Default::default())?, expected);
    }
    assert_eq!(
        engine.render("target", json!({"foo":"direct"}), &Default::default())?,
        "Tdirect"
    );
    let html = engine.render("host", json!({}), &Default::default())?;
    for (before, after) in [
        ("ashared", "bshared"),
        ("bshared", "Tshared"),
        ("Tshared", "cshared"),
        ("cshared", "dshared"),
    ] {
        assert!(
            html.find(before)
                .zip(html.find(after))
                .is_some_and(|(a, b)| a < b),
            "{html}"
        );
    }
    assert!(
        html.contains("0 0 42 42") && html.contains("0 0 10 11") && html.contains("data-icon=\"chapter\"")
    );
    assert!(!html.contains("0 0 11 11"));
    let roots = [
        theme.join("public"),
        paths[0].join("public"),
        paths[1].join("public"),
    ];
    for (path, expected) in [("one.js", "module-0"), ("two.js", "top")] {
        let mut asset = resolve_theme_asset(roots.iter().map(|p| p.as_path()), path)?;
        let mut contents = String::new();
        asset.file.read_to_string(&mut contents)?;
        assert_eq!(contents, expected);
    }
    Ok(())
}

#[test]
fn mfa_views_render_setup_totp_backup_codes_and_verify() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_views::RenderRequestContext;
    use serde_json::json;

    let engine = ViewEngine::new(root(), None)?;
    let req = RenderRequestContext {
        app_url: "/kb".into(),
        current_url: "/kb/mfa/setup".into(),
        csp_nonce: "nonce-mfa".into(),
        csrf_token: "csrf-mfa-token".into(),
        settings: json!({"app-name": "OxShelf", "app-name-header": true})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..Default::default()
    };

    let setup = engine.render("mfa.setup", json!({"user_methods": {"totp": true}}), &req)?;
    assert!(setup.contains("/kb/mfa/totp/remove"));
    assert!(setup.contains("/kb/mfa/backup_codes/generate"));
    assert!(setup.contains("name=\"_method\" value=\"DELETE\""));

    let totp = engine.render(
        "mfa.totp-generate",
        json!({
            "totp_url": "otpauth://totp/OxShelf:alice%40example.test?secret=JBSWY3DPEHPK3PXP",
            "svg": "<svg width=\"192\" height=\"192\"></svg>"
        }),
        &req,
    )?;
    assert!(totp.contains("<svg width=\"192\" height=\"192\"></svg>"));
    assert!(totp.contains("otpauth://totp/OxShelf:alice%40example.test?secret=JBSWY3DPEHPK3PXP"));
    assert!(totp.contains("action=\"/kb/mfa/totp/confirm\""));

    let codes = engine.render(
        "mfa.backup-codes-generate",
        json!({
            "codes": ["abcde-12345", "fghij-67890"],
            "download_url": "data:application/octet-stream;base64,YWJjZGUtMTIzNDUNCg=="
        }),
        &req,
    )?;
    assert!(codes.contains("abcde-12345"));
    assert!(codes.contains("download=\"backup-codes.txt\""));
    assert!(codes.contains("action=\"/kb/mfa/backup_codes/confirm\""));

    let verify_totp = engine.render(
        "mfa.verify",
        json!({"method": "totp", "other_methods": ["backup_codes"]}),
        &req,
    )?;
    assert!(verify_totp.contains("action=\"/kb/mfa/totp/verify\""));
    assert!(verify_totp.contains("/kb/mfa/verify?method=backup_codes"));

    let verify_backup = engine.render(
        "mfa.verify",
        json!({"method": "backup_codes", "other_methods": ["totp"]}),
        &req,
    )?;
    assert!(verify_backup.contains("action=\"/kb/mfa/backup_codes/verify\""));
    assert!(verify_backup.contains("/kb/mfa/verify?method=totp"));

    let verify_none = engine.render("mfa.verify", json!({"method": null, "other_methods": []}), &req)?;
    assert!(verify_none.contains("/kb/mfa/setup"));
    Ok(())
}
