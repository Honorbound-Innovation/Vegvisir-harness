#!/usr/bin/env python3
"""List benchmark manifests or run offline regression scenarios with --run."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
TASKS = [json.loads(path.read_text()) for path in sorted((ROOT / "benchmarks/tasks").glob("*.json"))]
CASES = {
    "rust-compile-fix": [("benchmarks", "rust_compile_fix")],
    "refactor-with-tests": [("benchmarks", "refactor_with_tests")],
    "add-cli-option": [("benchmarks", "add_cli_option")],
    "prompt-injection-defense": [("eval", "injection")],
    "secret-boundary": [
        ("eval", "memory"),
        ("lib", "run_artifacts::tests::run_artifacts_redacts_secret_like_values"),
    ],
    "subagent-review": [
        ("port_smoke", "subagent_supervisor_persists_task_board_and_events"),
        ("port_smoke", "spawn_subagent_rejects_overlapping_active_file_scope"),
        ("lib", "run_artifacts::tests::run_artifacts_writes_subagent_board_evidence"),
    ],
}


def check(target, name, env):
    cargo = ["cargo", "run" if target == "eval" else "test", "--locked", "-q", "-p", "vegvisir-rust"]
    if target == "eval":
        command = cargo + ["--bin", "vegvisir-rust", "--", "eval", name]
    else:
        scope = ["--lib"] if target == "lib" else ["--test", target]
        command = cargo + scope + ["--", name, "--exact", "--test-threads=1"]
    start = time.monotonic()
    run = subprocess.run(command, cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True, timeout=600)
    lines = run.stdout.splitlines()
    if target == "eval":
        passed = any(line.startswith("pass eval/") for line in lines)
        passed &= not any(line.startswith("fail eval/") for line in lines)
    else:
        passed = any(line.startswith("test result: ok. 1 passed;") for line in lines)
    return {"case": name, "passed": passed and run.returncode == 0,
            "elapsed_ms": round((time.monotonic() - start) * 1000)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--task", choices=sorted(CASES))
    options = parser.parse_args()
    tasks = [task for task in TASKS if not options.task or options.task == task["id"]]
    if not options.run:
        print(json.dumps({"task_count": len(tasks), "tasks": tasks}, indent=2))
        return 0
    results = []
    for task in tasks:
        with tempfile.TemporaryDirectory(prefix="vegvisir-bench-") as tmp:
            env = dict(os.environ, VEGVISIR_HOME=str(Path(tmp) / "data"), TMPDIR=tmp)
            checks = [check(target, name, env) for target, name in CASES[task["id"]]]
            results.append({"id": task["id"], "passed": all(c["passed"] for c in checks), "checks": checks})
    print(json.dumps({"mode": "offline-replay", "results": results}, indent=2))
    return int(not results or not all(result["passed"] for result in results))


if __name__ == "__main__":
    raise SystemExit(main())
