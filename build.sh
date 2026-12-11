#!/usr/bin/env bash
# Build the page into dist/, with gzip copies the server sends to browsers that accept them.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"
trunk build --release
find dist -type f \( -name '*.wasm' -o -name '*.js' -o -name '*.css' -o -name '*.html' \) -print0 |
  while IFS= read -r -d '' f; do gzip -9 -k -f "$f"; done
du -sh dist
