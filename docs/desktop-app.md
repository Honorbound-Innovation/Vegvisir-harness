# Vegvisir Desktop App

Vegvisir Desktop is the graphical shell track for Vegvisir. Its purpose is to make the full harness usable outside the terminal without losing the features, safety boundaries, and operational evidence that make Vegvisir useful.

The desktop app must not become a separate assistant runtime. It is a client for the existing Vegvisir harness.

## Architecture Decision

The desktop shell uses the existing `vegvisir app-server` JSONL bridge as its control boundary.

```text
Vegvisir Desktop UI
      │
      ▼
Tauri command layer
      │ spawn/stdin/stdout JSONL
      ▼
vegvisir app-server
      │
      ├── provider adapters
      ├── workspace-scoped tools
      ├── CMS-v2 / ECM context
      ├── HBSE secret boundary
      ├── approvals and policy
      ├── skills / LSL / USRL
      ├── Skiller helpers
      ├── Solarium integration surface
      ├── MCP clients
      ├── subagents
      └── verification / eval / trace surfaces
```

The GUI owns presentation and user interaction. The harness remains authoritative for providers, memory, secrets, tools, approvals, policy, MCP, skill execution, and workspace mutations.

## Source layout

Desktop source lives in

```text
components/desktop/
```

It contains:

```text
components/desktop/
├── package.json                 # Tauri/Vite/TypeScript scripts
├── tsconfig.json                # TypeScript config
├── vite.config.ts               # Vite dev server config
├── index.html                   # frontend entry
├── postcss.config.js            # Tailwind/PostCSS pipeline
├── tailwind.config.js           # Vegvisir desktop theme tokens
├── src/
│   ├── main.ts                  # desktop UI and bridge client
│   └── styles.css               # Tailwind entrypoint and shared component classes
└── src-tauri/
    ├── Cargo.toml               # Tauri backend crate
    ├── build.rs
    ├── tauri.conf.json
    └── src/main.rs              # spawns and controls `vegvisir app-server`
```


## Desktop navigation

Focus opens Chat by default. The sidebar groups all 18 panels under Workspace, Agent, Operations and Settings. Select the folder in the toolbar to browse the workspace. The sidebar toggle gives the transcript the full window width.

The three shortcuts in an empty conversation insert editable text at the cursor. Press Enter to send and Shift+Enter to add a line. The active model opens Providers. The status bar links to the work log and pending approvals.

Select Canvas to return to the movable, resizable modules, saved workspace layouts and layout tabs. Select Focus to work in one panel again. The chosen view persists between launches. Both views share drafts, failed sends, approvals and bridge state.

The packaged app includes its fonts, SVG illustration and icons locally. Build the debug harness from the repository root with `cargo build --locked -p vegvisir-rust`. Then run the following in `components/desktop` to exercise the production web bundle against the demo app-server through a test IPC transport.

```sh
npm ci
npm run check
npm run web:build
npx playwright install chromium
npm test
```

Set `CHROMIUM_PATH` to use an existing Chromium installation. Set `VEGVISIR_UI_SCREENSHOT` to write a preview PNG.

## Runtime Behavior

The Tauri backend exposes commands to the frontend:

- `bridge_start` — spawn `vegvisir app-server --workspace <path>` with optional provider/model/agent and startup dangerous-bypass flag.
- `bridge_send` — send one JSON request to the app-server stdin.
- `bridge_poll` — collect stdout/stderr JSONL events from the app-server and report fast bridge exits.
- `bridge_status` — report whether the bridge process is still running and clear dead child state.
- `bridge_stop` — request app-server shutdown, wait briefly for a graceful exit, and only then kill the child if needed. Returns whether the stop was graceful or forced.
- `bridge_restart` — stop the current app-server with the same graceful-first policy, then spawn a fresh bridge with the current settings.

The frontend auto-starts the bridge on launch by default. Users can disable auto-start in Settings. It also exposes top-bar and error-card restart actions so a dead or misconfigured bridge can be restarted without closing the desktop app.

The frontend then uses the bridge methods documented in [overlay integration](overlay-integration.md), including:

- `initialize`
- `session.status`
- `session.messages`
- `session.list`
- `session.load`
- `turn.send`
- `command.run`
- `tools.list`
- `providers.list`
- `models.list`
- `provider.select`
- `model.select`
- `effort.status` / `effort.set`
- `fast.status` / `fast.set`
- `agents.list`
- `agent.select`
- `commands.list` / `commands.suggest` / `commands.describe`
- `command.invoke`
- `runtime.status`
- `toolLimit.status` / `toolLimit.set`
- `openai.compat.info`
- `approvals.list`
- `approvals.approveOnce`
- `approvals.approveSession`
- `approvals.deny`
- `diff.current`
- `memory.status`
- `system.prompt`
- `shutdown`

## Feature Parity Contract

The desktop app must preserve these Vegvisir feature areas.

| Feature area | Desktop requirement | Authority |
| --- | --- | --- |
| Chat/session turns | Send user turns, stream assistant deltas, display transcript, run slash commands from the same input box, cancel or stop work when bridge support exists. | Vegvisir app-server |
| Workspace/session selection | Select/switch project workspace, list saved sessions, load prior sessions, and restore workspace-scoped session/memory. | Vegvisir app-server |
| Providers/models | List and select configured providers/models without exposing plaintext secrets. | Vegvisir provider layer / HBSE |
| Agents | List/select persistent custom agents and show active agent context. | Vegvisir agent/profile system |
| Tools | Show tool inventory, risky state, command allow-list surfaces, and tool-call progress. | Vegvisir tool registry/policy |
| Approvals | Show pending risky actions and support approve once, approve session, edit, deny. | Vegvisir approval queue |
| Memory/context | Show CMS-v2 memory status and active context behavior. | CMS-v2 / ECM |
| HBSE | Present onboarding/status only; never read or display plaintext secrets. | HBSE |
| Skiller | Provide GUI entry points for compile/validate/route/load/eval/Forge via bridge commands or future structured methods. | Vegvisir + Skiller |
| Solarium | Provide GUI entry points for browser evidence workflows through Vegvisir/Solarium integration, not ad-hoc browser automation. | Vegvisir + Solarium |
| MCP | List/configure MCP tools via Vegvisir surfaces, with HBSE-backed auth where needed. | Vegvisir MCP layer |
| Subagents | Show subagent board/status/final answers and make delegation visible in the work log. | Vegvisir subagent supervisor |
| Diff/review | Display current diff, staged diff, file-specific diff, and review summaries. | Vegvisir/git tooling |
| Verification/evals | Run and display `verify`, `eval`, test, build, and render-check output. | Vegvisir commands/tools |
| Transcript/export | Export Markdown transcript and preserve evidence trail. | Vegvisir session/export methods |
| System prompt | Inspect and optionally edit prompt through bridge methods. | Vegvisir config/session path |
| Security policy | Respect approvals, workspace scope, dangerous-bypass startup-only behavior, and preserve-user-work rules. | Vegvisir policy layer |

## Desktop panels

The workbench includes these panels.

- **Chat** — transcript, assistant streaming buffer, and one composer that sends natural-language turns or slash commands typed with `/`.
- **Sessions** — saved-session loader for the active workspace using structured `session.list` and `session.load` bridge methods.
- **Explorer** — browse directories and select the project workspace.
- **Work log** — raw bridge events for tool/progress/debug visibility.
- **Approvals** — pending approval queue and approve/deny actions.
- **Tools** — tool inventory and risky marker display.
- **Providers** — provider/model/agent data plus structured selection controls.
- **Capabilities** — `bridge.capabilities` parity map for native bridge methods, command-backed bridge methods, and registered slash commands.
- **Commands** — discover and invoke the full registered Vegvisir slash-command surface.
- **Runtime** — policy, approval, fast mode, effort, and tool-round controls exposed through bridge methods.
- **OpenAI bridge** — metadata for the local OpenAI-compatible Vegvisir HTTP bridge, with HBSE/secret boundaries intact.
- **Diff** — current diff view.
- **Memory** — CMS/ECM workbench for status, recent memories, recall/context/search/export entry points.
- **Skills** — Skiller/LSL workbench for status, compile, route, load, eval, Forge, patch, curate, detect, trace, promote, and archive entry points.
- **Integrations** — MCP, HBSE, agent, and subagent entry points without exposing plaintext secrets.
- **Evidence** — verify/eval/trace/work/runs entry points for readiness and operational evidence.
- **System** — effective system prompt view.
- **Settings** — app-server binary, workspace, provider, model, agent, and startup dangerous-bypass flag.

This is intentionally broad because the desktop shell must be feature-preserving from the beginning.


### Parameterized Command-Backed Methods

The desktop workbench includes a shared parameter form for command-backed bridge methods. It can send common `CommandBackedParams` fields to the app-server:

- `raw` for exact slash-command arguments;
- `query` for recall/context/search style methods;
- `id` / `name` / `path` / `value` / `target` / `scope` for run, agent, memory, skill, and configuration methods;
- `limit` for bounded list/search methods;
- `global` for methods that support global memory or broader scope.

This keeps advanced command families usable from the GUI while the bridge continues to own argument parsing and policy enforcement.

## What The Desktop App Must Not Do

The desktop app must not:

- call model providers directly;
- store provider or service credentials;
- read HBSE secrets;
- write directly to CMS-v2 databases;
- execute shell commands outside Vegvisir tool policy;
- mutate workspace files outside Vegvisir tool policy;
- implement its own approval bypass;
- silently enable dangerous bypass mode after startup;
- hide tool calls, subagent work, or verification failures.

If the GUI needs a capability that the bridge does not expose yet, add a bridge method. Do not fork the runtime in the GUI.

## Near-Term Implementation Plan

1. Stabilize the Tauri scaffold and build pipeline.
2. Add structured bridge events for tool calls, checkpoints, subagent updates, and verification progress.
3. Expand specialized structured methods for high-value commands that currently rely on `command.invoke`.
4. Add bridge methods for subagent board listing and detail inspection.
5. Add bridge methods for Skiller workflows beyond slash-command passthrough.
6. Add bridge methods for Solarium jobs and evidence artifacts.
7. Expand Markdown coverage for the desktop transcript.
8. Add transcript search/export and file/diff review panes.
9. Add a list of recent workspaces to the picker.
10. Package desktop releases after parity-critical bridge gaps are closed.

## Development Commands

On Linux, run `scripts/run-desktop.sh` from the repository root to build and start the current checkout. The script installs locked web dependencies if the Tauri CLI is missing, builds a debug executable with embedded web assets, and sets `VEGVISIR_BINARY` to the matching debug harness unless you already set it. Use `scripts/run-desktop.sh --build-only` to skip launch. The script honors `CARGO_TARGET_DIR` and leaves your installed version and saved profile in place. After updating the web dependency lockfile, run `npm --prefix components/desktop ci`.

From the main Vegvisir CLI, launch the desktop shell with:

```bash
vegvisir desktop
```

Launch resolution order:

1. `vegvisir desktop --binary <path>` for an explicit packaged executable/AppImage;
2. `VEGVISIR_DESKTOP_BINARY=<path> vegvisir desktop`;
3. installed `vegvisir-desktop` helpers on `PATH`;
4. packaged desktop binaries near the Vegvisir CLI executable or source checkout;
5. source checkout fallback: `components/desktop` is launched with `npm run dev`.

Use this during development to force the source checkout path:

```bash
vegvisir desktop --dev
```

From the desktop component directory, the lower-level development commands remain:

```bash
cd components/desktop
npm install
npm run check
npm run dev
npm run build
```

The desktop app auto-starts the bridge on launch and expects a `vegvisir` binary by default. Packaged GUI apps do not always inherit the interactive shell `PATH`, so the Tauri backend searches:

- the configured binary path in Settings, then `VEGVISIR_BINARY`, then the installer’s `VEGVISIR_DESKTOP_BRIDGE` value, using the first nonblank setting as the requested executable name or path;
- the inherited `PATH`;
- `$HOME/.local/bin/vegvisir`;
- `$HOME/bin/vegvisir`;
- `/usr/local/bin/vegvisir`;
- `/usr/bin/vegvisir`;
- `/bin/vegvisir`;
- directories near the desktop executable;
- resource-adjacent `resources/vegvisir`, `resources/bin/vegvisir`, `../Resources/vegvisir`, and `../Resources/bin/vegvisir` locations;
- `VEGVISIR_DESKTOP_RESOURCE_DIR` and `VEGVISIR_DESKTOP_RESOURCE_DIR/bin` for packager/testing overrides.

If the AppImage opens but cannot start the bridge, open **Settings** and set **Vegvisir binary** to an absolute path, for example:

```text
/home/malice/.local/bin/vegvisir
```

Bridge startup failures are shown in the UI instead of silently disappearing. Bridge exits clear the busy state and show a restart action; manual stop records whether shutdown was graceful or required a forced kill.

The Chat composer handles both normal turns and slash commands. Type a prompt normally to call `turn.send`; type `/tools`, `/sessions`, `/load <session-id>`, `/diff`, or another registered slash command to call `command.invoke`. Press `Enter` to send and `Shift+Enter` for a newline. The **Sessions** panel provides a button-driven loader for saved sessions in the active workspace.

## Verification

For scaffold changes, first ensure the native Tauri prerequisites are installed. Without them, `cargo check --manifest-path src-tauri/Cargo.toml` fails before checking Vegvisir code because crates such as `libdbus-sys` cannot find system `.pc` files.

```bash
cd components/desktop
npm run check
cargo check --manifest-path src-tauri/Cargo.toml
```

For full harness confidence:

```bash
cargo check --workspace
```

If bridge protocol behavior changes, update both this document and [overlay integration](overlay-integration.md).
