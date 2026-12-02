# HAPI Runner Panel

HAPI Runner Panel is a macOS menu-bar companion for an installed HAPI Runner.
Use it to view and stop local sessions, read recent Runner logs, and view
conversation previews from the connected Hub. Closing the window hides the
panel. Quitting the panel leaves Runner and its sessions running.

## Build

Requires macOS with Xcode command-line tools, Node.js 24 (or 22.12+), and Rust
1.92 or later. From `desktop/runner-panel`:

```sh
npm ci
npm run tauri build -- --no-sign -- --locked
codesign --force --sign - "src-tauri/target/release/bundle/macos/HAPI Runner.app"
```

Open `src-tauri/target/release/bundle/macos/HAPI Runner.app`. This local build
has an ad hoc signature for use on this Mac.

## Connect

The panel reads the existing HAPI home (`~/.hapi` by default, or `HAPI_HOME`).
It discovers the local Runner through `runner.state.json` and uses the control
server on loopback. For Hub authentication it uses the HAPI access token from
`CLI_API_TOKEN` or the existing HAPI settings. The Hub address comes from the
running Runner, then `HAPI_API_URL` or the existing settings. The panel
verifies Runner credential fingerprints before authenticating to an address
inferred from Runner state. Hub credentials stay in the Rust process.
Conversation previews and their last sync time are kept in memory.

For start and stop the panel runs the installed `hapi` CLI. It uses the HAPI
installation on PATH or in a standard location, including nvm. Set
`HAPI_RUNNER_PANEL_CLI` to an absolute path to select a particular binary.
When the panel has seen a running Runner, it retains that process's Hub
address and workspace-root options for a subsequent start in macOS application
settings. A supervisor with automatic restart can bring the Runner back
after a stop. Observe the actual state shown by the panel.

The panel requests summaries for the session IDs reported by Runner. Hub
builds that support the session ID filter return only those summaries. A
brief stream disconnect is repaired with the Hub's event cursor when the
Hub still holds the missed events.

The panel samples macOS physical memory footprint alongside the five-second
local Runner refresh while the window is visible. The top bar shows the
Runner process and the combined footprint of its process tree and managed
session trees. A session row includes the session process and its descendants.
Shared session runtimes are labeled, and the combined figure counts each PID
once. An approximate value indicates that some processes could not be read.

Hub errors affect chat sync separately from local controls. Some agents
need Hub coordination to finish a stop, and the panel shows the Runner's
actual result. Use **在 HAPI 中打开** for the full chat, sending and approvals.
