#!/bin/sh
# Verify the export stylesheet and root images against BookStack.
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

(
    cd "$reference"
    npm ci --no-audit --no-fund
    npm run production
)

cmp "$reference/public/dist/export-styles.css" "$assets/public/dist/export-styles.css"
for file in book_default_cover.png icon.ico icon.png icon-32.png icon-64.png icon-128.png icon-180.png loading.gif loading_error.png logo.png user_avatar.png; do
    cmp "$reference/public/$file" "$assets/public/$file"
done
cmp "$root/NOTICE" "$assets/NOTICE"
test -s "$assets/resources/licenses/editor-dist-js.txt"
test -s "$assets/LICENSES/OFL-1.1.txt"
echo "BookStack v26.09.3 export stylesheet, root images, and attribution notices match."
