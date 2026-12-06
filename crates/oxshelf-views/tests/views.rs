//! Integration tests against the pinned views and presentation data.
use oxshelf_views::ViewEngine;
use std::path::Path;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

#[test]
fn all_views_compile() -> Result<(), oxshelf_views::ViewError> {
    assert_eq!(ViewEngine::new(root(), None)?.compile_all()?, 286);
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
    assert_eq!(engine.compile_all()?, 287);
    let html = engine.render("errors.404", json!({}), &RenderRequestContext::default())?;
    assert!(html.contains("Keep"));
    assert!(html.contains("viewBox=\"0 0 42 42\""));
    assert!(html.contains("data-icon=\"book\""));
    Ok(())
}
