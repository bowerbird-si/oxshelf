#!/bin/sh
# Verify the seven checked-in production bundles and root images against BookStack.
# Usage: scripts/verify-assets.sh /path/to/bookstack-checkout
# Requires Git, Node.js 22+ and npm. The upstream checkout is left untouched.
set -eu

if [ "$#" -ne 1 ]; then
    echo "Usage: $0 /path/to/bookstack-checkout" >&2
    exit 2
fi
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
upstream=$(CDPATH='' cd -- "$1" && pwd)
commit=bf680915b6dbaf93eee5234ec72dc33bc5abafbf
reference=$(mktemp -d)
trap 'rm -rf "$reference"' EXIT
trap 'exit 1' HUP INT TERM
git -C "$upstream" archive --output="$reference/source.tar" "$commit"
tar -xf "$reference/source.tar" -C "$reference"
rm "$reference/source.tar"

(
    cd "$reference"
    npm ci --no-audit --no-fund
    npm run production
)

# Sass and esbuild also build source maps. BookStack does not ship them in
# the pinned tree, so only verify the release files we actually distribute.
for file in app.js styles.css export-styles.css wysiwyg.js markdown.js code.js legacy-modes.js; do
    cmp "$reference/public/dist/$file" "$root/public/dist/$file"
done
for file in book_default_cover.png icon.ico icon.png icon-32.png icon-64.png icon-128.png icon-180.png loading.gif loading_error.png logo.png user_avatar.png; do
    cmp "$reference/public/$file" "$root/public/$file"
done
echo "BookStack v26.09.3 bundles and root images match byte for byte."
