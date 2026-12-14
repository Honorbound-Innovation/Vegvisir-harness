#!/usr/bin/env bash
# Exercise terminal decoding, wrapping and actual cursor placement without a live provider.
set -euo pipefail
command -v tmux >/dev/null || { echo "Install tmux to run the TUI checks." >&2; exit 1; }
root="$(cd "$(dirname "$0")/.." && pwd)"
bin="$(realpath "${1:-${CARGO_TARGET_DIR:-$root/target}/debug}")"
for name in vegvisir-rust vegvisir-agent-admin; do
    [[ -x "$bin/$name" ]] || { echo "Missing executable $bin/$name" >&2; exit 1; }
done

scratch="$(realpath "$(mktemp -d)")"
mux() { tmux -f /dev/null -S "$scratch/test.sock" "$@"; }
cleanup() {
    mux kill-server 2>/dev/null || true
    rm -rf -- "$scratch"
}
trap cleanup EXIT
unset TMUX
export HOME="$scratch" XDG_DATA_HOME="$scratch/data" XDG_CONFIG_HOME="$scratch/config"
export VEGVISIR_HOME="$scratch/data/vegvisir" LC_ALL=C.UTF-8
cd "$scratch"

expect_text() {
    local screen i
    for i in {1..100}; do
        screen="$(mux capture-pane -p)"
        [[ "$screen" == *"$1"* ]] && return 0
        sleep .05
    done
    printf 'Expected %s on screen\n%s\n' "$1" "$screen" >&2
    exit 1
}

mux new-session -d -x 110 -y 32 -s chat "$bin/vegvisir-rust" --provider demo --model demo-local
expect_text 'Ask anything'
mux send-keys -l 'helloXYZ'
expect_text '│ helloXYZ '
# DEL, BS and CSI-u Backspace, followed by a literal h.
mux send-keys -H 7f 08 1b 5b 38 75
expect_text '│ hello '
mux send-keys -l ' human world'
expect_text '│ hello human world '
mux send-keys C-Left C-w
expect_text '│ hello world '
mux send-keys C-p
expect_text ' command palette '
mux send-keys Escape
expect_text '│ hello world '
mux send-keys -l 'BIG '
expect_text '│ hello BIG world '
mux send-keys -l 'XX'
mux send-keys Left DC BSpace C-Right
mux send-keys -l '👩‍💻'
mux send-keys BSpace
mux send-keys -l '!'
expect_text '│ hello BIG world! '

mux resize-window -x 40 -y 24
mux set-buffer -- "PASTE$(printf '%01300d' 0)FINISH"
mux paste-buffer -p
expect_text '[Pasted 1311 characters]'
mux send-keys Home
expect_text 'hello BIG world!PASTE'
mux send-keys Down
mux send-keys -l 'targetRow'
expect_text '│ targetRow'
mux send-keys End
expect_text '[Pasted 1311 characters]'
echo 'Chat editing passed'

"$bin/vegvisir-agent-admin" create aaatest --prompt "START$(printf '%01000d' 0)ENDING" >/dev/null
mux new-window -n registry "$bin/vegvisir-agent-admin" tui
mux resize-window -x 70 -y 27
expect_text 'aaatest'
mux send-keys I
expect_text 'Edit system prompt'
expect_text 'ENDING'
mux send-keys Home
expect_text 'START'
mux send-keys Down
mux send-keys -l 'anchor'
expect_text '│anchor'
mux send-keys Up
mux send-keys -l 'TEST'
expect_text 'START0TEST'
mux send-keys C-s
expect_text 'system prompt saved for aaatest'
"$bin/vegvisir-agent-admin" show aaatest --json | python3 -c '
import json, sys
prompt = json.load(sys.stdin)["system_prompt"]
# The 90% overlay has two borders on each side.
width = 70 * 90 // 100 - 4
original = "START" + "0" * 1000 + "ENDING"
expected = original[:6] + "TEST" + original[6:width] + "anchor" + original[width:]
if prompt != expected:
    sys.exit("Saved prompt does not match the displayed cursor positions")
'
echo 'Agent prompt editing passed'
