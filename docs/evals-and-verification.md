# Evals and Verification

Vegvisir's deterministic evals cover memory isolation, secret rejection, approvals, tool bounds, prompt-injection defenses, golden command cases, artifacts, context, subagents, policy explanations, providers, and autonomy levels.

Commands:

- `/eval all`
- `/eval artifacts`
- `/eval context`
- `/eval subagents`
- `/eval approvals`
- `/eval providers`
- `/eval autonomy`
- `/eval cancellation` exercises Ctrl+C while a local demo response is pending.
- `/verify all`

## Offline regression scenarios

`python3 benchmarks/runner.py` lists the original manifests. Add `--run` to run all six scenarios or `--run --task rust-compile-fix` to select one. The JSON report lists checks and elapsed milliseconds, including any compilation time. A missing or failing test causes a nonzero exit.

Three fixed coding replays use the harness to read and write Rust fixtures. An independent test compiles the fixtures and verifies their behavior and run evidence. The remaining scenarios check injection handling, secret rejection and redaction, and subagent board, conflict and artifact behavior. These deterministic checks measure harness regressions. They do not measure a live model’s ability to invent patches or rate the quality of a review.
