#!/bin/sh
# Verify the production bundles, root images and TinyMCE tree against BookStack.
# Usage: scripts/verify-assets.sh /path/to/bookstack-checkout
# Or set BOOKSTACK_ROOT to the checkout.
# Requires Git, Node.js 22+ and npm. The upstream checkout is left untouched.
set -eu

if [ "$#" -gt 1 ] || [ -z "${1:-${BOOKSTACK_ROOT:-}}" ]; then
    echo "Usage: $0 /path/to/bookstack-checkout (or set BOOKSTACK_ROOT)" >&2
    exit 2
fi
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
upstream=$(CDPATH='' cd -- "${1:-$BOOKSTACK_ROOT}" && pwd)
assets="$root/crates/oxshelf"
commit=bf680915b6dbaf93eee5234ec72dc33bc5abafbf
reference=$(mktemp -d)
trap 'rm -rf "$reference"' EXIT
trap 'exit 1' HUP INT TERM
git -C "$upstream" archive --output="$reference/source.tar" "$commit"
tar -xf "$reference/source.tar" -C "$reference"
rm "$reference/source.tar"

# Compare against the git pin as well as the supplied checkout, so changes to
# the checkout cannot bless altered, newly added or omitted vendored files.
tinymce=public/libs/tinymce
for name in pinned checkout vendored; do
    case "$name" in
        pinned) tree="$reference/$tinymce" ;;
        checkout) tree="$upstream/$tinymce" ;;
        vendored) tree="$assets/$tinymce" ;;
    esac
    (
        test ! -L "$tree"
        cd "$tree"
        find . ! -name . -print > "$reference/$name.entries"
        LC_ALL=C sort "$reference/$name.entries" > "$reference/$name.paths"
        find . -type f -print > "$reference/$name.files"
        LC_ALL=C sort "$reference/$name.files" > "$reference/$name.regular"
    )
done
test "$(wc -l < "$reference/pinned.regular")" -eq 62
for name in checkout vendored; do
    diff -u "$reference/pinned.paths" "$reference/$name.paths"
    diff -u "$reference/pinned.regular" "$reference/$name.regular"
done
while IFS= read -r file; do
    cmp "$reference/$tinymce/$file" "$upstream/$tinymce/$file"
    cmp "$reference/$tinymce/$file" "$assets/$tinymce/$file"
done < "$reference/pinned.regular"

(
    cd "$reference"
    npm ci --no-audit --no-fund
    npm run production
)

# Sass and esbuild also build source maps. BookStack does not ship them in
# the pinned tree, so only verify the release files we actually distribute.
for file in app.js styles.css export-styles.css wysiwyg.js markdown.js code.js legacy-modes.js; do
    cmp "$reference/public/dist/$file" "$assets/public/dist/$file"
done
for file in book_default_cover.png icon.ico icon.png icon-32.png icon-64.png icon-128.png icon-180.png loading.gif loading_error.png logo.png user_avatar.png; do
    cmp "$reference/public/$file" "$assets/public/$file"
done
echo "BookStack v26.09.3 bundles, root images and all 62 TinyMCE files match byte for byte."
