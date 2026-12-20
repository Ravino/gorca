#!/usr/bin/env bash
# Assemble the dummy input-policy site plugin in the closed layout (ADR-0031 PD-1, ADR-0032).
#
#   tests/fixtures/plugins/input-policy-site/build.sh OUT_DIR [PORT]   write OUT_DIR/{manifest.toml,plugin.wasm,i18n/}
#
# PORT (default 8099) is the loopback port the fixture page is served on: a third-party site
# plugin's scope is its own trusted manifest, so the page must be an http origin it names.
#
# The plugin declares data rows only (`[[input]]`, `[[pass-keys]]`): it needs no guest code of its
# own, so the golden component of `fixture-site` is reused as the (never exercised) implementation.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${1:?usage: build.sh OUT_DIR}"
rm -rf "$out"
mkdir -p "$out/i18n"
sed "s/__PORT__/${2:-8099}/" "$here/manifest.toml" > "$out/manifest.toml"
cp "$here/i18n/en.msg" "$out/i18n/en.msg"
cp "$here/../fixture-site/plugin.wasm" "$out/plugin.wasm"
chmod 755 "$out" "$out/i18n"
chmod 644 "$out/manifest.toml" "$out/plugin.wasm" "$out/i18n/en.msg"
echo "input-policy-site: package assembled in $out"
