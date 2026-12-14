# Vegvisir Usage And Command Reference

Vegvisir is the main agent harness. It can run as an interactive terminal UI or as a headless CLI for scripted work and agent servers.

This document is intentionally comprehensive for the current CLI and TUI slash-command surface.

Installed command:

```bash
vegvisir
```

## Editing a terminal draft

Use **Ctrl+P** to open commands while writing. **Esc** restores your unsent draft at the original cursor position. Commands such as `/status` return you to the same draft. If a command fills in a follow-up such as `/model `, finish or dismiss it to restore your draft. Starting or loading another session discards the temporary draft.

Both the chat composer and agent system prompt editor support **Ctrl+Left** and **Ctrl+Right** for word navigation, **Ctrl+W** to erase the preceding word and **Delete** to erase the next character. Left, Right and Backspace treat combined characters and emoji as single units. Large pastes show a compact preview at the end of the draft. Move into the text to expand the editor around your cursor.

## Top-Level Help

```text
Usage: vegvisir-rust [OPTIONS] [COMMAND]

Commands:
  tui
  run
  remember
  recall
  context
  model-request
  eval
  verify
  desktop                Launch the Vegvisir Desktop app
  app-server
  open-ai-compat-server
  setup                  Run first-time setup or inspect setup status
  skiller                Run the integrated Skiller component. Use `vegvisir skiller -- <args>`
  help                   Print this message or the help of the given subcommand(s)

Options:
  -p, --prompt <PROMPT>
      --workspace <WORKSPACE>
      --max-steps <MAX_STEPS>                     Provider tool rounds or scripted steps (scripted default 4)
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --artifacts
      --artifact-dir <ARTIFACT_DIR>
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

## Startup Behavior

Running `vegvisir` with no subcommand starts the TUI. `vegvisir tui` is accepted as the explicit form.

```bash
vegvisir
vegvisir tui
```

## CLI Commands

#### tui

Purpose:

Starts the interactive terminal UI. This is the default behavior when running `vegvisir` with no subcommand, and it is the normal mode for conversational coding, workspace switching, approvals, slash commands, and live provider streaming.

Exact help:

```text
Usage: vegvisir-rust tui [OPTIONS]

Options:
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --artifacts
      --artifact-dir <ARTIFACT_DIR>
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir
```

```bash
vegvisir --workspace /path/to/project
```

```bash
vegvisir --provider openai-hbse --model gpt-5.5
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- TUI turns automatically write local run artifacts under `<workspace>/.vegvisir/runs/<run-id>/`.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### run

Purpose:

Runs one headless agent task from the command line. Use it for scripts, agent servers, CI-like checks, or remote sessions where the full TUI is unnecessary.

Exact help:

```text
Usage: vegvisir-rust run [OPTIONS] <GOAL>

Arguments:
  <GOAL>

Options:
      --workspace <WORKSPACE>                     [default: /mnt/storage/Projects/Vegvisir-harness]
      --max-steps <MAX_STEPS>                     Provider tool rounds or scripted steps (scripted default 4)
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --artifacts
      --artifact-dir <ARTIFACT_DIR>
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir --workspace /path/to/project run "Summarize this repository"
```

```bash
vegvisir --workspace /path/to/project --artifacts run "Summarize this repository"
```

```bash
vegvisir --workspace /path/to/project --artifact-dir ./audit-runs run "Summarize this repository"
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--artifacts` writes a run artifact bundle for the headless turn. The default location is `<workspace>/.vegvisir/runs/<run-id>/`.
- `--artifact-dir <path>` writes the run artifact bundle below that root as `<path>/<run-id>/` and also enables artifact writing.
- When an artifact-enabled scripted or provider headless run fails, Vegvisir finalizes `manifest.json` with `status: "failed"` and writes `failure.json` with the recoverable failure detail.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### remember

Purpose:

Stores a durable CMS-v2 memory in the active workspace/project scope. Use it to record project decisions, preferences, operational facts, and reusable context without starting the TUI.

Exact help:

```text
Usage: vegvisir-rust remember [OPTIONS] <TITLE> <CONTENT>

Arguments:
  <TITLE>
  <CONTENT>

Options:
      --memory-type <MEMORY_TYPE>                 [default: note]
      --workspace <WORKSPACE>                     [default: /mnt/storage/Projects/Vegvisir-harness]
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --artifacts
      --artifact-dir <ARTIFACT_DIR>
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir --workspace /path/to/project remember "Decision | Use HBSE for provider secrets"
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### recall

Purpose:

Retrieves relevant CMS-v2 memories for a query in the selected workspace/project scope. Use it to verify what Vegvisir can remember before sending a model request.

Exact help:

```text
Usage: vegvisir-rust recall [OPTIONS] <QUERY>

Arguments:
  <QUERY>

Options:
      --limit <LIMIT>                             [default: 8]
      --workspace <WORKSPACE>                     [default: /mnt/storage/Projects/Vegvisir-harness]
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir --workspace /path/to/project recall --limit 8 "provider setup"
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### context

Purpose:

Builds the ECM context packet for a message without necessarily sending it to a provider. Use it to debug memory retrieval, token budgeting, and project-scoped context assembly.

Exact help:

```text
Usage: vegvisir-rust context [OPTIONS] <MESSAGE>

Arguments:
  <MESSAGE>

Options:
      --workspace <WORKSPACE>                     [default: /mnt/storage/Projects/Vegvisir-harness]
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir --workspace /path/to/project context "What context matters?"
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### model-request

Purpose:

Builds the provider-facing model request envelope, including CMS-v2 context and cacheable prompt sections. Use it to inspect what would be sent to a model and diagnose token pressure or cache behavior.

Exact help:

```text
Usage: vegvisir-rust model-request [OPTIONS] <MESSAGE>

Arguments:
  <MESSAGE>

Options:
      --provider <PROVIDER>                       [default: local]
      --model <MODEL>                             [default: unspecified]
      --workspace <WORKSPACE>                     [default: /mnt/storage/Projects/Vegvisir-harness]
      --agent <AGENT>
      --json
      --scripted
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir --workspace /path/to/project model-request --provider openai-hbse --model gpt-5.5 "Summarize active work"
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### eval

Purpose:

Runs deterministic harness evaluation checks. Use it after changing memory, providers, tool policy, approvals, USRL contracts, MCP, or custom agent behavior.

Exact help:

```text
Usage: vegvisir-rust eval [OPTIONS] [SCOPE]

Arguments:
  [SCOPE]  [default: all]

Options:
      --file <FILE>
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --artifacts
      --artifact-dir <ARTIFACT_DIR>
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir eval all
```

```bash
vegvisir eval --file ./evals/security.json
```

```bash
vegvisir --workspace /path/to/project --artifacts eval golden
```

```bash
vegvisir --workspace /path/to/project --artifact-dir ./audit-runs eval all
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--artifacts` writes a run artifact bundle for the eval run. The default location is `<workspace>/.vegvisir/runs/<run-id>/`.
- `--artifact-dir <path>` writes the run artifact bundle below that root as `<path>/<run-id>/` and also enables artifact writing.
- Eval artifact bundles record the formatted eval output in `result.md`, per-case pass/fail checks in `verification.json`, and unavailable memory-write/approval evidence because eval execution is deterministic harness work rather than a provider turn.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.


#### verify

Purpose:

Runs production-readiness verification checks. Use it after installation, workspace changes, provider setup, MCP setup, or dangerous-bypass sessions to confirm the harness state.

Exact help:

```text
Usage: vegvisir-rust verify [OPTIONS] [SCOPE]

Arguments:
  [SCOPE]  [default: all]

Options:
      --workspace <WORKSPACE>                     [default: /mnt/storage/Projects/Vegvisir-harness]
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --dangerously-bypass-approvals-and-sandbox
  -h, --help                                      Print help
```

Examples:

```bash
vegvisir verify all --workspace /path/to/project
```

Notes:

- `--workspace` controls project scope for tools and memory.
- `--agent` applies a persistent custom agent profile.
- `--dangerously-bypass-approvals-and-sandbox` is startup-only and should be used only for explicitly trusted sessions.



#### desktop

Purpose:

Launches the Vegvisir Desktop app from the main Vegvisir CLI. It first honors an explicit packaged binary path, then `VEGVISIR_DESKTOP_BINARY`, then installed `vegvisir-desktop` helpers on `PATH` or source-adjacent desktop launchers, and finally falls back to launching the source checkout with `npm run dev` when `components/desktop` is available.

The standalone launcher is `vegvisir-desktop`. The sidebar and active view scroll independently. In Chat, scroll up to read earlier messages while a response streams. The input and Send button stay visible. Sending a message returns you to the latest reply.

Under **Settings → Appearance**, choose **Follow desktop**, **Dark** or **Light**. Appearance changes apply immediately and persist independently of the bridge settings. Follow desktop is the default. It reads the active Omarchy palette from `$XDG_STATE_HOME/omarchy/current/theme/colors.toml` or the corresponding config directory on older installations. Without a usable palette it follows the system light or dark preference.

Exact help:

```text
Usage: vegvisir desktop [OPTIONS]

Options:
      --binary <BINARY>
          Path to a packaged Vegvisir Desktop executable/AppImage
      --dev
          Force launching the source checkout with `npm run dev`
      --provider <PROVIDER>
      --model <MODEL>
      --agent <AGENT>
      --json
      --scripted
      --artifacts
      --artifact-dir <ARTIFACT_DIR>
      --dangerously-bypass-approvals-and-sandbox
  -h, --help
          Print help
```

Examples:

```bash
vegvisir desktop
```

```bash
vegvisir desktop --dev
```

```bash
vegvisir desktop --binary /path/to/vegvisir-desktop.AppImage
```

```bash
VEGVISIR_DESKTOP_BINARY=/path/to/vegvisir-desktop vegvisir desktop
```

Notes:

- Installed Vegvisir packages may also provide a `vegvisir-desktop` helper. `vegvisir desktop` discovers that helper on `PATH` or when it is next to the Vegvisir CLI binary.
- In a source checkout, `vegvisir desktop` falls back to `components/desktop` and runs `npm run dev`, which opens the Tauri desktop development app.
- The desktop app remains a client for `vegvisir app-server`; provider credentials, CMS-v2, HBSE, approvals, tools, and policy remain owned by the harness.


#### skiller

Purpose:

Runs the integrated Skiller component through Vegvisir. Skiller compiles technical sources, repositories, API specs, CLI specs, captured CLI help, and documentation into governed, source-grounded skill bundles. The integrated command keeps Skiller available from the Vegvisir binary without replacing Vegvisir's existing LSL skill system.

Usage pattern:

```text
vegvisir skiller -- <skiller-args>
```

Examples:

```bash
vegvisir skiller -- --help
vegvisir skiller -- compile ./docs --out ./dist/docs-skills --name docs-skills --domain kubernetes-operations
vegvisir skiller -- validate ./dist/docs-skills
vegvisir skiller -- forge-handoff ./dist/docs-skills --out ./dist/vegvisir-handoff --pass skill-expansion
vegvisir skiller -- forge-validate ./dist/docs-skills --request ./dist/vegvisir-handoff/forge-request.yaml --response ./dist/vegvisir-handoff/forge-response-template.yaml --report ./dist/forge-validation-report.yaml
vegvisir skiller -- propose-agents ./dist/docs-skills --out ./dist/agents
vegvisir skiller -- verify-agent-proposals ./dist/agents
vegvisir skiller -- build-agent-pack ./dist/docs-skills --agent "Cluster Diagnostic Agent" --out ./dist/cluster-agent --report ./dist/cluster-agent-build-report.yaml
vegvisir skiller -- verify-agent-pack ./dist/cluster-agent
vegvisir skiller -- agent-builder-summary --proposals ./dist/agents --pack ./dist/cluster-agent --out ./dist/agent-builder-summary.yaml
vegvisir skiller -- agent-artifact-index ./dist --out ./dist/agent-artifacts.yaml
```

Common Skiller workflow groups:

```text
compile / validate / eval / readiness
forge / forge-handoff / forge-validate --report / forge-apply --report
corpus-manifest / corpus-diff / corpus-plan / corpus-status
propose-agents / verify-agent-proposals
build-agent-pack --report / verify-agent-pack
agent-builder-summary / agent-artifact-index
publish / registry-list / verify-manifest / registry-deprecate / registry-rollback
```

Notes:

- Use `--` after `skiller` so the remaining arguments are passed to Skiller.
- Skiller's preserved upstream `legacy/` prototype is not part of the integrated Rust workspace component.
- Skiller's Forge handoff path is designed for Vegvisir to provide the governed reasoning pass while retaining auditable request/response artifacts.
- Skiller is an integrated Vegvisir feature for governed skill compilation, Forge workflows, lifecycle reports, and Agent Builder handoff artifacts. It does not replace Vegvisir's current runtime, CMS/ECM memory, HBSE secret handling, approvals, traces, evals, app bridge, subagents, or existing LSL skill mechanisms.
- Generated Agent Builder artifacts include verification/report/index commands intended for GUI, desktop, and app-bridge consumers.


## Run Artifacts

Vegvisir writes auditable run artifact bundles for TUI turns and can write them for headless `run`, `eval`, and `verify` commands on demand. Bundles are local workspace/runtime evidence; do not commit them.

Default bundle location:

```text
<workspace>/.vegvisir/runs/<run-id>/
```

Headless opt-in flags:

```bash
vegvisir --workspace /path/to/project --artifacts run "Summarize this repository"
vegvisir --workspace /path/to/project --artifact-dir ./audit-runs run "Summarize this repository"
vegvisir --workspace /path/to/project --json --artifacts run "Summarize this repository"
vegvisir --workspace /path/to/project --artifacts eval golden
vegvisir --workspace /path/to/project --artifacts verify runtime
```

Current bundle files include:

```text
manifest.json            run id, session id, workspace, provider/model/agent, status, timestamps, artifact path registry
request.json             redacted prompt/request metadata
context.md               redacted CMS/ECM-prepared provider prompt context
context-sources.json     redacted prompt-cache block/capsule/source metadata for the prepared context
memory-used.json         redacted memory/source-id evidence derived from the prepared prompt envelope
memory-written.json      redacted completion memory writeback ids/status, when captured
approvals.json           redacted pending approval evidence, or no_approvals/unavailable status
subagents.json           redacted subagent board snapshot, or no_subagents/unavailable status
verification.json        redacted verification/test evidence, or no_verification/unavailable status
result.md                redacted final response, when available
provider-events.jsonl    redacted provider/runtime stream events
tool-events.jsonl        redacted tool start/end events derived from observed runtime events
file-changes.json        redacted git status evidence captured at bundle finalization
diff.patch               redacted tracked staged/unstaged git diff evidence captured at bundle finalization
failure.json             failure detail for failed/recoverable runs
```

Provider/TUI/headless `run` bundles include `context.md`, `context-sources.json`, and `memory-used.json`; deterministic `eval` and `verify` bundles may omit prepared-prompt context files because they do not send a provider prompt.

`memory-used.json` records the memory IDs, block/capsule IDs, prompt cache key, and token counts that came from the CMS/ECM prepared prompt envelope; it avoids storing full memory bodies beyond the already-redacted context artifact. `memory-written.json` records completion writeback status and memory IDs from successful headless runs and TUI turns, or an unavailable/no-write status when writeback cannot be captured. `approvals.json` records the pending approval queue snapshot for the run, using redacted/summarized arguments such as command arrays, file paths, and content length rather than raw file content. `verification.json` records observed verification/test tool events when available, otherwise it records `no_verification` for completed runs with no captured checks or `unavailable` for runs that ended before verification evidence could be captured. `subagents.json` records the current durable subagent board snapshot at bundle finalization, including task status, bounded scope/budget, captured final answer/error, observability, and file-change summaries when available.

Artifact writers redact secret-like JSON keys and common token-shaped text before data is persisted. Treat artifacts as operational evidence, not as a secret store.

TUI artifact inspection commands:

```text
/runs [list|show <id>|open <id>|diff <id>|result <id>|context <id>|memory-used <id>|memory-written <id>|approvals <id>|subagents <id>|verification <id>|failure <id>|export <id>|replay-plan <id>]
/context last
/memory used-this-turn
/memory writes-this-session
/memory why <memory-id>
```

`/runs open <id>` prints the local artifact directory instead of launching an external program. `/runs export <id>` reports the portable bundle path; archive creation is left to the operator. `/runs replay-plan <id>` prints an evidence-backed manual replay checklist rather than automatically re-executing prior tool calls.

## TUI Slash Commands

Run `/help` inside the TUI to print the live command reference. The current tree is:

```text
/new [name]
/sessions
/load <session-id>
/workspace [path]
/projects [list|use <path-or-alias>|name <alias> [path]|forget <alias>]
/reset
/clear
/redraw
/cancel
/history
/save
/retry
/undo
/title [name]
/branch [name]
/fork
/compress [topic]
/system [show|print|view|set|append|clear|default] [text]
/system-prompt
/agent [list|templates|create|design|create-template|clone|import|export|use|show|delete|mode|provider|model|prompt|describe|allow-tool|revoke-tool|enable-skill|disable-skill|bind-usrl|unbind-usrl|allow-mcp|revoke-mcp|clear] [id]
/attach [path|clear]
/help
/tools [status|allow-risky|deny-risky|require-approval|no-approval|commands|max-rounds]
/tools commands [list|add <cmd...>|remove <cmd...>|reset]
/tool-limit [show|<rounds>|unlimited|default]
/approvals [list|show <id>|explain <id>|approve <id>|session <id>|edit <id> <json-args>|deny <id>]
/runs [list|show <id>|open <id>|diff <id>|result <id>|context <id>|memory-used <id>|memory-written <id>|approvals <id>|subagents <id>|verification <id>|failure <id>|export <id>|replay-plan <id>]
/skills
/recall [--limit N] [--global] <query>
/memory [status|recent|used-this-turn|writes-this-session|why <memory-id>|import-chatgpt <path>] [--global] [--limit N]
/remember <title> | <content>
/context [last|show-last|<message>]
/model-request <message>
/models
/model [name|compare [model ...]]
/provider [name|compare [provider ...]|diagnose [provider]]
/providers
/auth [provider]
/verify [all|auth|mcp|agent|memory|runtime|evals]
/eval [all|memory|security|tools|injection|golden|file <path>]
/trace [--limit N] [--json]
/subagents [list|show <id-or-name>|cancel <id-or-name>]
/mcp [list|status|show|tools|reload|add-http|add-http-service|add-stdio|add-tool|remove-tool|remove|enable|disable]
/hbse [provider <id>|mcp <server> [url]|service <name>|service add|show|enable|disable|remove|services]
/config [status|user <id>|path]
/exit
```

## Session And Workspace Commands

Use these for project movement and conversation lifecycle:

```text
/new [title]
/sessions
/load <session-id>
/workspace [path]
/projects list
/projects name <alias> [path]
/projects use <alias-or-path>
/projects forget <alias>
/save
/retry
/undo
/branch [name]
/compress [topic]
```

Examples:

```text
/workspace ~/Secret_Project
/projects name vegvisir /mnt/storage/Projects/Vegvisir-harness
/projects use vegvisir
/new Test Secret Project
/history
```

`/workspace` changes the active workspace, retargets workspace-scoped tools, and moves CMS project recall to that workspace scope.

## System Prompt Commands

```text
/system show
/system print
/system view
/system set <text>
/system append <text>
/system clear
/system default
/system-prompt
```

Examples:

```text
/system-prompt
/system append Always prefer short verification commands before broad rewrites.
/system default
```

## Provider And Model Commands

```text
/providers
/provider [name|compare [provider ...]|diagnose [provider]]
/models
/model [name|compare [model ...]]
/effort [minimal|low|medium|high|xhigh|max|default]
/fast [on|off|status]
/auth [provider]
/config status
/config user <id>
/config path
```

Examples:

```text
/providers
/provider openai-hbse
/provider compare demo openai-hbse
/provider diagnose openai-hbse
/models
/model gpt-5.5
/model compare
/effort high
/fast on
/config status
```

Provider and model choices can be global defaults or agent-specific defaults depending on whether an agent profile is active. `/models` shows the effective reasoning level when the catalog defines one or a session override is active. Use `/effort` to show or set a workspace/session reasoning-effort override. Selectable values are `minimal`, `low`, `medium`, `high`, `xhigh`, and `max`; `/effort default` clears the override and returns to the model catalog default. Use `/fast on` or `/fast off` to toggle workspace/session fast mode for supported OpenAI and Anthropic catalog models; `/fast status` reports whether the active model supports it. Fast mode minimizes OpenAI reasoning effort and disables Anthropic extended thinking for `fast_capable` models. Model metadata can define provider-specific reasoning controls: `reasoning_level` as the portable setting, `reasoning_effort` for OpenAI-compatible chat payloads, `thinking_budget_tokens` for Anthropic thinking payloads, `thinking_budget` for Google Gemini thinking payloads, and `fast_capable` for `/fast`.

## Memory Commands

```text
/memory status
/memory recent [--global] [--limit N]
/memory used-this-turn
/memory writes-this-session
/memory why <memory-id>
/memory import-chatgpt <export-dir-or-conversations.json> [--messages-per-memory N] [--max-chars-per-memory N]
/remember [--global] <title> | <content>
/recall [--limit N] [--global] <query>
/context [last|show-last|<message>]
/model-request <message>
```

Examples:

```text
/memory status
/remember Build decision | Use cms-v2 as the memory system for Vegvisir.
/remember --global Preference | Default to streaming provider responses.
/recall --limit 5 provider secrets
/recall --global agent preferences
/memory used-this-turn
/memory why mem_...
/memory import-chatgpt ~/Downloads/chatgpt-export/conversations.json --messages-per-memory 8
```

CMS-v2 is scoped by user, project/workspace, session, and active agent. Vegvisir should recall only the context needed for the current turn instead of sending full history by default.

## Tools And Approvals

```text
/tools
/tools status
/tools inventory
/tools allow-risky
/tools deny-risky
/tools require-approval
/tools no-approval
/tools max-rounds <rounds|unlimited>
/tools commands list
/tools commands add <cmd...>
/tools commands remove <cmd...>
/tools commands reset
/tool-limit [show|<rounds>|unlimited|default]
/approvals
/approvals list
/approvals show <id>
/approvals explain <id>
/approvals approve <id>
/approvals session <id>
/approvals edit <id> <json-args>
/approvals deny <id>
```

Examples:

```text
/tools require-approval
/tools inventory
/tools commands list
/tools commands add jq
/tool-limit 24
/approvals
/approvals show 01HV...
/approvals edit 01HV... {"path":"./safe-target"}
/approvals approve 01HV...
```

`allow-risky` enables risky tools for the running session. `require-approval` keeps risky actions gated behind the approval queue. Non-allow-listed shell executables and network-like command requests can also enter the approval queue. `/tool-limit` controls the maximum number of model/tool-call rounds for the current session; the default is unlimited unless `VEGVISIR_MAX_TOOL_ROUNDS` is set. See [Command sandboxing and approvals](command-sandboxing-and-approvals.md) for the full policy model.

## Custom Agent Commands

```text
/agent list
/agent templates
/agent create-template <mode> <id> [display name]
/agent create <id> | <mode> | <display name> | <system prompt>
/agent design <id> | <mode> | <display name> | <system prompt> | tools=a,b skills=x,y mcp=server usrl=contract provider=openai-hbse model=gpt-5.5 use=true
/agent use <id>
/agent clone <source-id> <new-id> [display name]
/agent export <id> [path]
/agent import <path>
/agent show <id>
/agent mode <id> <mode>
/agent provider <id> <provider|->
/agent model <id> <model|->
/agent prompt <id> <system prompt>
/agent describe <id> <description>
/agent bind-usrl <id> <contract-id-or-skill-name>
/agent unbind-usrl <id> <contract-id-or-skill-name>
/agent allow-mcp <id> <server-id>
/agent revoke-mcp <id> <server-id>
/agent enable-skill <id> <skill-name>
/agent disable-skill <id> <skill-name>
/agent allow-tool <id> <tool-name>
/agent revoke-tool <id> <tool-name>
/agent clear
/agent delete <id>
```

Examples:

```text
/agent templates
/agent create-template coder project-coder Project Coder
/agent design agent-red | security | Agent Red | Offensive and defensive security auditor. | tools=read_file,list_files,run_command,run_tests,cms_recall skills=risk-check mcp=github usrl=security-audit provider=openai-hbse model=gpt-5.5 use=true
/agent show agent-red
/agent use agent-red
```

Agents persist globally under Vegvisir's data root and can have dedicated prompts, tools, skills, MCP servers, USRL contracts, provider defaults, model defaults, and CMS scopes.

## MCP Commands

```text
/mcp list
/mcp status
/mcp show <id>
/mcp tools
/mcp reload
/mcp add-http <id> <url> <secret_ref> [consumer] [purpose]
/mcp add-http-service <id> <url> <hbse-service-name>
/mcp add-stdio <id> <command> [args...]
/mcp add-tool <server-id> <tool-name> [description]
/mcp remove-tool <server-id> <tool-name>
/mcp remove <id>
/mcp enable <id>
/mcp disable <id>
```

Examples:

```text
/mcp add-http github https://mcp.example.test/rpc secret://vegvisir/mcp/github/default vegvisir.mcp.github mcp.tool.call
/mcp add-http-service github https://mcp.example.test/rpc github
/mcp add-stdio local-tools /usr/local/bin/local-mcp --stdio
/mcp tools
```

HTTP MCP credentials must be HBSE secret refs. STDIO MCP configuration should not contain plaintext credentials.

## HBSE Helper Commands

```text
/hbse status
/hbse provider <provider-id>
/hbse mcp <server> [url] [consumer] [purpose]
/hbse service <name> [consumer] [purpose]
/hbse service add <name> <secret_ref> [consumer] [purpose]
/hbse service show <name>
/hbse service enable <name>
/hbse service disable <name>
/hbse service remove <name>
/hbse services
```

Examples:

```text
/hbse provider openai
/hbse mcp github https://mcp.example.test/rpc
/hbse service add github secret://vegvisir/mcp/github/default vegvisir.mcp.github mcp.tool.call
/hbse services
```

These commands print or register HBSE setup references. Plaintext secrets still need to be entered into HBSE from a trusted terminal.

## Verification, Evals, And Traces

```text
/verify all
/verify auth
/verify mcp
/verify agent
/verify memory
/verify runtime
/verify evals
/eval all
/eval memory
/eval security
/eval tools
/eval injection
/eval golden
/eval file <path>
/trace --limit 10
/trace --json --limit 5
/subagents list
/subagents show <id-or-name>
/subagents cancel <id-or-name>
/subagents policy
```

Use these after changing providers, tools, memory, approval behavior, USRL contracts, MCP servers, subagent behavior, or agent definitions. See [New runtime features](new-runtime-features.md), [Command sandboxing and approvals](command-sandboxing-and-approvals.md), and [Subagent delegation](subagent-delegation.md) for deeper operational guidance.

## Input And Scrolling

The input editor supports multi-line expansion, left/right navigation, up/down navigation across input lines, and history recall from the start position. Mouse wheel scrolling controls the chat viewport.


## Skiller Forge Provider Status And Adapter Checks

Forge provider status is machine-readable:

```bash
vegvisir skiller -- forge-provider-status
vegvisir skiller -- forge-provider-status --provider vegvisir
```

The current `vegvisir` Forge provider is a structured-envelope adapter. When no live adapter is configured, it uses deterministic strict-envelope fallback behavior.

To configure a Vegvisir-managed live adapter:

```bash
export SKILLER_VEGVISIR_FORGE_ADAPTER=/path/to/vegvisir-forge-adapter
vegvisir skiller -- forge-adapter-preflight
vegvisir skiller -- forge-adapter-self-test
vegvisir skiller -- forge <bundle> --out <forged> --provider vegvisir
```

`forge-adapter-preflight` checks that the configured adapter path exists and is executable. `forge-adapter-self-test` sends a tiny synthetic `ForgeRequestEnvelope` to the adapter and validates that the returned `ForgeResponseEnvelope` obeys the strict schema before any real corpus is forged.


Skiller Forge live adapter hook: `SKILLER_VEGVISIR_FORGE_ADAPTER` may point to a Vegvisir-managed strict-envelope adapter. Adapter execution is bounded by `SKILLER_VEGVISIR_FORGE_ADAPTER_TIMEOUT_SECS` (default `120`, maximum `900`). Credentials must remain behind Vegvisir/HBSE and must not be passed in command arguments or request payloads.
