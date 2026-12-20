#!/usr/bin/env bash
# Build the fixture component and assemble the package in the closed layout.
#
#   tests/fixtures/plugins/fixture-site/build.sh OUT_DIR       write OUT_DIR/{manifest.toml,plugin.wasm,i18n/}
#   tests/fixtures/plugins/fixture-site/build.sh --check       rebuild and compare with the committed
#                                                              golden plugin.wasm (CI job)
#
# Needs `. ./env.sh` and the wasm32-wasip2 target. The golden component is committed beside the
# source so the gates need no wasm toolchain; --check proves it is the build of this source.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export CARGO_INCREMENTAL=0
tgt="${CARGO_TARGET_DIR:-/var/tmp/gorca-shared-target}/fixture-site-wasm"
(cd "$here" && CARGO_TARGET_DIR="$tgt" RUSTFLAGS="--remap-path-prefix=$here=/fixture" \
   cargo build --release --target wasm32-wasip2 --quiet)
built="$tgt/wasm32-wasip2/release/fixture_site.wasm"
if [ "${1:-}" = "--check" ]; then
  if cmp -s "$built" "$here/plugin.wasm"; then echo "fixture-site: golden component is current"; exit 0; fi
  echo "fixture-site: plugin.wasm differs from a fresh build (copy $built over it if intended)" >&2
  exit 1
fi
out="${1:?usage: build.sh OUT_DIR | --check}"
mkdir -p "$out/i18n"
cp "$built" "$out/plugin.wasm"
cp "$here/manifest.toml" "$out/manifest.toml"
cp "$here"/i18n/*.msg "$out/i18n/"
chmod -R u+rwX,go+rX,go-w "$out"
