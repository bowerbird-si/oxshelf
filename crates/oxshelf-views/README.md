# oxshelf-views

Standalone OxBlade rendering for OxShelf's BookStack views. Keeps template
loading, request context, catalog translation, SVG icons and static file
resolution separate from controllers and database access.

Controllers supply JSON objects containing presentation fields, precomputed
entity URLs, and authorization results. Only sanitized or otherwise trusted
markup may be supplied for raw HTML fields. Themes are trusted deployment
files and may override views, icons and catalogs.

## Rendering contract

- Entity summaries use `type`, `id`, `name` and an application-relative `url`
  (such as `/books/guide`). Use projected fields such as `cover_url`,
  `description_plain`, `created_at_absolute` and `created_at_relative`
  instead of PHP model methods. Asset and action helpers add the request's
  mount path. The current URL, if supplied, already includes that path.
- Supply abilities by permission slug or by `ability:entity_type:id`. An
  ability that applies to any entity of a type uses `ability:any:entity_type`.
  Missing abilities are denied. These checks only control what the template
  shows. Route authorization belongs in the application.
- For configurable columns, pass `view_blocks` keyed by `location:position`,
  each with an ordered list of `{view, data}` objects. For example,
  `pages-show:right` can include `pages.parts.show-sidebar-section-actions`.
  Block names and data come from trusted controller or theme configuration.
  Pagination is a separate `<collection>_pagination` object with optional
  `previous` and `next` URLs and `links` of `{label, url?, active?}`.
- Raw content slots such as `page.html`, `page.rendered_html`, `diff`,
  `description_html` and `comment_html` expect sanitized HTML. Never place
  request input there directly. The request's theme hooks accept trusted
  administrator content, and flash/old input is rendered as escaped text.
- The production bundles are byte-identical to BookStack v26.09.3. Rebuild and
  compare them with `scripts/verify-assets.sh /path/to/bookstack-checkout`.
  Licenses for the upstream `/licenses` URL are in `../oxshelf/resources/licenses`.
  Serve that route in the application and use the bundled Lexical editor or
  Markdown. The application also ships the upstream legacy TinyMCE distribution.
