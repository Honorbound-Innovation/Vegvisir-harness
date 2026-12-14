#!/usr/bin/env bash
# Keep test runs away from the operator's sessions, CMS ledger and SSO profile.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export PLAYWRIGHT_BROWSERS_PATH="${PLAYWRIGHT_BROWSERS_PATH:-${XDG_CACHE_HOME:-$HOME/.cache}/ms-playwright}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
CARGO_TARGET_DIR="$(realpath -m "$CARGO_TARGET_DIR")"
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch/home" TMPDIR="$scratch/tmp"
export XDG_DATA_HOME="$HOME/.local/share" XDG_CONFIG_HOME="$HOME/.config"
export VEGVISIR_HOME="$XDG_DATA_HOME/vegvisir"
mkdir -p "$VEGVISIR_HOME" "$TMPDIR"
# The CMS integration tests invoke the compiled USRL validator.
npm --prefix components/usrl run build
cargo fmt --all -- --check
cargo check --workspace --locked
test_args=(--test-threads=1)
# A hosted runner may install bwrap but forbid user namespace creation.
# Keep the policy, configuration and status tests, and report the exact
# integration coverage missing from such a runner. Other errors must fail.
if [[ "${GITHUB_ACTIONS:-}" == true ]] && command -v bwrap >/dev/null; then
  if ! bwrap --ro-bind / / -- /bin/true 2>"$scratch/bwrap.err"; then
    if ! grep -q 'setting up uid map: Permission denied' "$scratch/bwrap.err"; then
      cat "$scratch/bwrap.err" >&2
      exit 1
    fi
    for test_name in \
      run_command_reports_bubblewrap_sandbox_metadata_when_enabled \
      bubblewrap_unsets_secret_env_but_keeps_nonsecret_env \
      bubblewrap_network_disable_is_reported_and_enforced \
      bubblewrap_hidden_paths_env_hides_host_file \
      strict_bubblewrap_allows_workspace_write_and_hides_host_tmp
    do
      echo "::warning::Runner denied Bubblewrap user namespaces. Skipping $test_name"
      test_args+=(--skip "$test_name")
    done
  fi
fi
cargo test --workspace --locked --no-fail-fast -- "${test_args[@]}"
cargo test --manifest-path components/msp/Cargo.toml --locked --workspace -- --test-threads=1
cargo build --locked -p vegvisir-rust --bin vegvisir-rust
python3 benchmarks/runner.py --run
"$CARGO_TARGET_DIR/debug/vegvisir-rust" --workspace "$scratch" eval all | tee "$scratch/eval.log"
grep -q '^pass eval/' "$scratch/eval.log"
if grep -q '^fail eval/' "$scratch/eval.log"; then exit 1; fi
(
  cd components/usrl
  npm test
)
(
  cd components/solarium
  npm test
)
(
  cd components/desktop
  npm run check
  npm run web:build
  npm test
  CARGO_TARGET_DIR="$CARGO_TARGET_DIR/desktop" cargo test --manifest-path src-tauri/Cargo.toml --locked
)
