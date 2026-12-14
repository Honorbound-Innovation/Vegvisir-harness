#!/usr/bin/env bash
# Build the native desktop and matching app-server from this checkout.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
target="$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")"
case "${1:-}" in
  --build-only|'') ;;
  *) echo "Usage: $0 [--build-only]" >&2; exit 2 ;;
esac
(
  cd "$root"
  CARGO_TARGET_DIR="$target" cargo build --locked -p vegvisir-rust --bin vegvisir-rust
  cd components/desktop
  if [[ ! -x node_modules/.bin/tauri ]]; then npm ci; fi
  CARGO_TARGET_DIR="$target/desktop" npm run build -- --debug --no-bundle
)
if [[ "${1:-}" == --build-only ]]; then exit 0; fi
export VEGVISIR_BINARY="${VEGVISIR_BINARY:-$target/debug/vegvisir-rust}"
exec "$target/desktop/debug/vegvisir-desktop"
