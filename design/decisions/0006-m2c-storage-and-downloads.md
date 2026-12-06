# ADR 0006: Media disks and download response policy

- **Status:** Accepted for M2c
- **Reference:** BookStack v26.09.3

Local attachments stay under `storage/uploads/files` for all three local modes.
Local image disks are public, session-gated, or session- and entity-gated,
depending on the configured mode. The system logo stays on the public disk.
Use a reverse proxy that routes requests to OxShelf rather than exposing the
private storage directory as a static file root.

S3 storage uses the same keys as BookStack. A custom endpoint defaults to
path style. Set `STORAGE_S3_USE_PATH_STYLE_ENDPOINT=false` for a virtual-hosted
custom endpoint. Without an override, OxShelf proxies images from S3.
`STORAGE_URL` supplies the browser-facing image URL prefix
for the bucket or CDN. With a direct S3 image URL, configure the bucket or CDN
to expose only `uploads/images/`, while keeping `uploads/files/` private.
Attachments are always downloaded through OxShelf and do not use that URL
override.

Attachment MIME detection checks the first 8 KiB regardless of requested byte
offset. The detector uses known signatures and applies BookStack's allowlist.
Unlike PHP's fileinfo-based implementation, text is not promoted according
to its filename extension. Text, JSON and ambiguous data are always sent as
downloads, including when requested with `open=true`. Legacy external links
are revalidated before redirecting. Only absolute HTTP and HTTPS links are
supported, and the server never fetches a link.

Range requests are single-range GET requests. HEAD ignores Range and returns
the full representation's headers without a body. Invalid or unsupported
range syntax is ignored. A valid but unsatisfiable range returns 416.
Object storage reads use the original HEAD ETag as a precondition for both the
MIME prefix read and the actual download, so a change between operations does
not mix representations.

New raster uploads validate the file container and decode it with the
published `laravel-rust-image` package before storing the original and the
editor renditions. The original drawing PNG must retain its embedded draw.io
data. The current published library does not support AVIF encoding or
decoding. Existing AVIF originals can be served, but AVIF upload, replacement
and thumbnail rebuilding are unavailable until a published codec is available.
