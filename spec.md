# mx Plugin System — Specification

- **Status**: Draft v1 — for review
- **Date**: 2026-12-05
- **Scope**: `mx` plugin model (`src/plugin.rs`), manifest parsing (`src/config.rs::parse_plugin`),
  hook execution (`src/worker.rs`, `src/mcpconfig.rs`), plugin surfaces (`mx plugins …`,
  panels, harness override, MCP wiring)
- **Normative language**: the key words MUST, MUST NOT, SHOULD, SHOULD NOT, MAY are to be
  interpreted as described in RFC 2119.
- **Requirement tags**: `[EXISTS]` = current behavior, pinned by this spec as a contract;
  `[CHANGE]` = behavior change against the current tree; `[NEW]` = new capability.
  Every requirement carries an ID (`PLG-n`) referenced by the conformance tests in §11.

---

## 1. Summary

mx is a short-lived CLI; **tmux is the supervisor**; there is no mx daemon. A **plugin** is a
directory holding a `plugin.toml` manifest and the argv of an external process. The core keeps
only what cannot be delegated: the registry, worker records, tmux, the dashboard loop. Every
other capability — a CLI verb, a dashboard panel, a harness, MCP wiring, lifecycle callbacks —
is a plugin.

The design bet, held against every surveyed system (Nushell, VS Code, IntelliJ, Home Assistant,
LSP, Caddy, webpack, Zellij, Extism, go-plugin): **a manifest readable before any code runs,
one external process per invocation, no runtime, no daemon, zero third-party dependencies.**

## 2. Goals

- G1 — Zero third-party dependencies. `Cargo.toml` stays empty.
- G2 — A plugin can be written in any language that can read stdin and write stdout (`sh`,
  `python`, a compiled binary).
- G3 — Adding a plugin never recompiles mx and never requires an mx release.
- G4 — Fail-soft: one broken or wedged plugin never blocks the boot, a spawn, a status pass,
  or a dashboard tick.
- G5 — Strict at the boundary: a manifest is either unambiguously valid or refused with a
  reason; nothing is guessed.
- G6 — Bounded cost: every plugin invocation has a wall-clock and byte ceiling.
- G7 — The manifest is the single source of truth for what a plugin may do.

## 3. Non-goals

- N1 — In-process Rust plugins (linkme, inventory, typetag, async-trait, bevy_app, tower):
  rejected; see §13.
- N2 — WASM sandboxing (Extism, Zellij-style): rejected for now.
- N3 — Persistent plugin processes, plugin GC, reattach: rejected; one process per call.
- N4 — Request IDs, concurrent calls in one plugin process, streaming, bidirectional
  engine calls (LSP-style): rejected; one request line, one response line, one process.
- N5 — A plugin registry cache in a binary format (Nushell `msgpackz`): rejected; the
  manifest on disk is authoritative and human-readable.
- N6 — Runtime permission enforcement beyond what the process model already gives:
  `requires` is a declaration, not a sandbox.
- N7 — The dashboard UI itself becoming plugins (Zellij-style self-hosting): deferred, §15.

## 4. Terminology

| Term | Meaning |
|---|---|
| **core** | the `mx` binary: registry, records, tmux, dashboard |
| **plugin** | a directory `<tier>/<name>/` holding `plugin.toml` |
| **manifest** | the `plugin.toml` file; TOML, flat keys + `[hooks.*]` sections |
| **tier** | `global` (`~/.mx/plugins`) or `project` (`<root>/.mx/plugins`) |
| **origin** | where a plugin was found: `embedded`, `global`, `project` |
| **kind** | what the plugin is mounted as: `cli`, `panel`, `tool`, `harness`, `hook` |
| **hook** | a named extension point (`spawn`, `status`, `doctor`, `mcp`, `install`) |
| **call** | one process run of a hook: request line in, response line out |
| **registry** | the in-memory list of loaded plugins plus load warnings |

## 5. Architecture baseline

```text
argv
  -> resolve root (--root > MX_PROJECT > nearest .git/.mx)
  -> Config::load:
       compiled defaults < global config < project config
       then plugin::load(root)   [warnings logged, never fatal]
       then merge harness plugins into harnesses
  -> dispatch:
       cli plugin (or hook plugin with command)   <- first match wins
       protected core verbs                        <- never shadowed
       mx-NAME on PATH
       unknown-command error listing plugins
```

Lifecycle of one call: `spawn -> write request line -> close stdin -> read one response line
(≤64 KiB) -> kill at 5 s (kill + reap) -> interpret`. The spawn hook runs **before** the
registry lock is taken; no hook ever runs inside the spawn transaction.

## 6. Manifest schema (normative)

### 6.1 Keys

| Key | Type | Required | Default | Rules |
|---|---|---|---|---|
| `schema_version` | u32 | no | `1` | MUST be `≤ SCHEMA_VERSION` of this build; a greater value is refused, not clamped |
| `name` | string | no | directory name | if present, MUST equal the directory name |
| `kind` | string | **yes** | — | one of `cli`, `panel`, `tool`, `harness`, `hook`; exact, lowercase |
| `description` | string | no | `""` | one line; a panel without one displays the plugin name |
| `command` | argv array | **yes** | — | non-empty; `command[0]` non-blank; run as given, never via a shell |
| `requires` | string array | no | `[]` | subset of `STATUS`, `ARGV`; unknown capability = refused |
| `enabled` | bool | no | `true` | a disabled plugin is listed and shown, never run |
| `replaces` | string | no | — | one name; MUST NOT contain glob characters; MUST NOT be a protected verb |
| `engines` | string | no | — | `MAJOR.MINOR`; unsatisfied ⇒ warning + skip, not an error |
| `interval` | u64 | no | `1` | for `panel`: MUST be in `1..=3600`; unused otherwise |
| `mcp` | string | no | `none` | for `tool`/`harness` with an `mcp` hook: `claude`, `codex` or `none` |
| `[hooks.*]` | argv arrays | no | all absent | `status`, `install`, `doctor`, `spawn`, `mcp`; each an argv, never a shell string |

Additional rules:

- PLG-01 `[EXISTS]` The plugin name MUST match `^[a-z0-9][a-z0-9-]{0,31}$` and MUST equal the
  directory name.
- PLG-02 `[EXISTS]` A plugin whose name — or whose `replaces` target — is a protected core verb
  MUST be refused at load. The protected list is the verb set of `src/main.rs` dispatch
  (`PROTECTED_VERBS`, `src/plugin.rs`).
- PLG-03 `[EXISTS]` Unknown manifest keys MUST be ignored (forward compatibility), except that
  `schema_version` greater than this build's MUST be refused (PLG-04).
- PLG-04 `[EXISTS]` `schema_version > SCHEMA_VERSION` ⇒ the manifest is refused with a clear
  error; it is never read with newer defaults.
- PLG-05 `[CHANGE]` The `mcp` key MUST be validated at `validate()` time: a value other than
  `claude`, `codex` or `none` is a load error. (Today it is validated nowhere.)
- PLG-06 `[EXISTS]` A manifest that declares an `interval` outside `1..=3600` while
  `kind = "panel"` is refused.
- PLG-07 `[EXISTS]` A hook plugin (`kind = "hook"`) MAY declare a top-level `command`, which
  makes it dispatchable as `mx <name>` like a `cli` plugin.

### 6.2 Example

```toml
schema_version = 1
name = "panel-demo"          # must equal the directory name
kind = "panel"
description = "un panneau"
command = ["printf", "one\ntwo\n"]
requires = ["STATUS"]
enabled = true
interval = 5

[hooks.status]
status = ["sh", "-c", "exit 2"]
```

## 7. Discovery and load order

- PLG-08 `[EXISTS]` Tiers load in order: `global` (`~/.mx/plugins`) then `project`
  (`<root>/.mx/plugins`). Within a tier, directories are visited in alphabetical order, so the
  result never depends on the filesystem.
- PLG-09 `[EXISTS]` A project plugin with the same name as a global one **replaces** it, with a
  warning. A duplicate name **within one tier** is an error (the caller could not tell which
  would run).
- PLG-10 `[EXISTS]` Loading never blocks the boot: a missing tier, a missing `plugin.toml`, or a
  manifest failing validation is skipped and recorded as a warning in `Registry::warnings`,
  reported through `log::warning` by `Config::load`.
- PLG-11 `[CHANGE]` `mx plugins validate <file>` MUST work standalone: it parses and validates
  the given manifest without running `Config::load`, so a manifest that breaks the load can
  still be diagnosed. (Today it sits behind `Config::load` — the one case where it is needed.)
- PLG-12 `[CHANGE]` `mx plugins list` MUST surface a manifest that failed to load as a row with
  `status = "invalid"` and the reason, instead of only a warning line. A plugin the user wrote
  must never disappear silently.

## 8. Extension points

| Hook | When | Contract |
|---|---|---|
| `spawn` | after full request validation, before any state mutation | response `result.args` are **appended** to the driver's argv; runs before the registry lock, never under it |
| `status` | when a worker's status is read | **exit code is the status**: 0 running, 1 waiting, 2 done, 3 error; any other code warns once per plugin and keeps the usual source |
| `doctor` | `mx doctor` | output line `plugin <name> ok|ko`; never fails `mx doctor` |
| `mcp` | worker MCP wiring | replaces the per-worker wiring; the `mcp` key selects the `claude`/`codex` base |
| `install` | `mx install` | replaces the per-harness install; runs with cwd = project root |

- PLG-13 `[EXISTS]` `kind = "tool"` or `kind = "harness"` plus an `mcp` hook takes over the MCP
  wiring of a harness of the same name; the `mcp` key selects the base wiring that the hook's
  context extends.
- PLG-14 `[CHANGE]` The `spawn` hook MUST run (a) after the spawn request is fully validated and
  (b) exactly once per spawn attempt — a worker spawned with `--approve` runs the hook at
  approval time, not twice. (Today it runs before validation and twice under `--approve`.)
- PLG-15 `[CHANGE]` On `restart`, the spawn hook MUST run before the old session is killed, and
  the hook pass MUST NOT overwrite a terminal status (`done`, `killed`, `paused`, `error`,
  `denied`). (Today the kill happens first and a terminal status can be overwritten.)
- PLG-16 `[EXISTS]` A plugin `harness` is merged into `harnesses` at load and spawns like a
  built-in; a harness plugin replaces a `[harnesses.NAME]` entry of the same name, and the
  override warning MUST name the plugin, not "built-in" (see `docs/plugins.md` remaining list).

## 9. Hook protocol

### 9.1 Framing `[EXISTS]`

- PLG-17 One call = one child process. stdin gets exactly one request line; the core closes
  stdin after writing it (a hook reading to EOF must not hang); stdout is expected to carry one
  response line; stderr is not part of the protocol (captured for messages where noted, never
  interpreted).
- PLG-18 A response line larger than 64 KiB is truncated (`HOOK_MAX_LINE`).
- PLG-19 A call that has not completed within 5 s (`HOOK_TIMEOUT`) is killed and reaped; the
  call fails with a timeout error naming the plugin. A wedged plugin cannot stall a spawn, a
  status pass, `mx doctor`, or a dashboard tick.
- PLG-20 A panel is capped at 64 lines / 8 KiB of output, runs no more often than its
  `interval`, drains stderr on its own thread, and renders a failure as an `error` row — never
  a panic, never a fork on the paint thread.

### 9.2 Request (v1, unchanged)

```json
{"schema":1,"hook":"spawn","ctx":{"worker":"…","parent":"…","root":"…","dir":"…","socket":"…","session":"…","resume":false,"fresh":false}}
```

The `mcp` hook's request carries `{"harness","worker","parent","root","dir","socket"}`.
Unknown request fields MUST be ignored by plugins; unknown response fields MUST be ignored by
the core.

### 9.3 Responses

Two shapes exist today and both are pinned as v1:

- **v1-json** (spawn, and any hook the core reads as JSON): `{"ok":true,"args":[…]}` or
  `{"ok":false,"error":"…"}`. A missing `ok` is an error.
- **v1-raw** (`mcp`, `doctor`, `install`): stdout is human-readable output; the exit code
  decides success (`mcp`: non-zero ⇒ error carrying the last stderr/stdout line).

- PLG-21 `[NEW]` **v2 response envelope**, opted in per plugin by `schema_version = 2` in the
  manifest. One shape for every hook:

  ```json
  {"schema":2,"ok":true,"result":{…}} 
  {"schema":2,"ok":false,"error":{"code":"plugin.<name>.<reason>","msg":"…","help":"…"}}
  ```

  `result` is hook-defined (`spawn`: `{"args":[…]}`; `mcp`: `{"message":"…"}` shown as a
  warning; `doctor`: `{"output":"ok|ko"}`; `install`: `{"message":"…"}`). `status` keeps its
  exit-code contract (PLG-22); its v2 body, when present, is advisory.
- PLG-22 `[EXISTS]` For the `status` hook the exit code is authoritative in both v1 and v2;
  0/1/2/3 map to running/waiting/done/error, any other code warns once per plugin and keeps the
  usual status source.
- PLG-23 `[CHANGE]` The core MUST implement **one** hook runner for all hooks and all schema
  versions (replacing today's `worker::run_hook_line` + `mcpconfig::run_hook` pair). Version
  selection is by the manifest's `schema_version`; v1 behavior is preserved byte-for-byte for
  `schema_version = 1` manifests.
- PLG-24 `[EXISTS]` The child's environment is the caller's; the core adds no promise beyond
  cwd = project root (hooks) or cwd = root (panels). A plugin MUST NOT rely on tmux env or
  mx internals not present in the request.

## 10. Security and trust model

- PLG-25 `[EXISTS]` Installing a plugin is trusting its author: a plugin runs with the user's
  privileges as an arbitrary process. There is no sandbox; `requires` is a declaration for
  humans and tooling, not an enforcement boundary (N6).
- PLG-26 `[EXISTS]` A plugin can never shadow the core: protected verbs are refused as names
  and as `replaces` targets at load (PLG-02), and dispatch checks plugins **before** core verbs
  only for non-protected names.
- PLG-27 `[EXISTS]` Any plugin text that reaches the dashboard (panel lines, descriptions,
  names, paths) passes through `util::sanitize_terminal_text` / `display_safe`; a panel row can
  never carry a raw escape sequence.
- PLG-28 `[EXISTS]` Manifest paths and names are display-sanitized in every error and listing;
  no machine-specific absolute path is ever baked into tracked files.
- PLG-29 `[EXISTS]` The plugin model adds no network, no socket, no daemon. All IPC is
  stdio of a short-lived child.

## 11. Performance budget

- PLG-30 `[EXISTS]` Boot cost of plugins = directory walk + TOML parse. No plugin process runs
  at boot; `plugin::load` allocates nothing per hook.
- PLG-31 `[EXISTS]` A panel runs at most once per its `interval`, off the paint thread; an idle
  panel tick allocates nothing and forks nothing.
- PLG-32 `[EXISTS]` The dashboard never forks per frame; panel refresh happens in the refresh
  path, preview and captures stay on the helper thread (see `docs/architecture.md`).
- PLG-33 `[EXISTS]` One spawn makes at most one plugin call per declared hook, each ≤5 s and
  ≤64 KiB; the spawn prologue still lists the registry once.

## 12. Conformance tests

Each requirement maps to a test; the fake tmux `PATH` shim (`tests/common/mod.rs`) and its argv
log are the contract. Required cases (closing the gaps listed in `docs/plugins.md`):

| Case | Pins |
|---|---|
| manifest refused: name ≠ dir, bad slug, unknown kind, unknown capability, bad `mcp`, panel interval out of range, protected name/replaces, newer schema | PLG-01…06 |
| duplicate in tier = error; cross-tier override = warning + replace; engines unsatisfied = skip + warning | PLG-08…10 |
| `plugins validate` on a manifest that breaks `Config::load` | PLG-11 |
| `plugins list` shows an `invalid` row with the reason | PLG-12 |
| hook timeout ⇒ killed, reaped, error names plugin; `ok:false`; non-zero exit; hook under flock never happens | PLG-17…19, 14 |
| `mcp = "codex"` and `mcp = "claude"` wiring; invalid `mcp` refused at load | PLG-05, 13 |
| spawn hook once under `--approve`; restart: hook before kill, terminal status preserved | PLG-14, 15 |
| disabled plugin listed, never run; protected verb barrier in dispatch | PLG-02, 07 |
| v2 envelope accepted; v1 behavior unchanged for `schema_version = 1`; unknown fields ignored | PLG-21, 23 |
| panel caps (64 lines / 8 KiB / 5 s), failure row, no fork on paint thread | PLG-20, 31 |
| dashboard injection test still green with plugin text | PLG-27 |

## 13. Alternatives considered

| Option | Verdict | Why |
|---|---|---|
| linkme / inventory | rejected | registers Rust code at link time inside the mx binary: adding a plugin = recompiling mx (G3), no `sh`/`python` (G2), breaks zero-dep (G1) |
| typetag | rejected | serializes `Box<dyn Trait>` in-process; our instantiation is `Command::new(argv)` |
| async-trait | rejected | no async runtime in mx; hooks are sync processes |
| tower | rejected | our calls are heterogeneous verbs + isolated processes, not a uniform in-process pipeline; BoxError/generics buy nothing here |
| bevy_app | rejected | assembly is `Config::load` + `plugin::load` + a dispatch match; several crates, sync API, breaks every major release |
| Nushell protocol | partially adopted | adopted: versioned protocol, structured errors, "ignore unknown fields"; rejected: persistent plugin processes + GC (N3), msgpackz cache (N5), request IDs/streams (N4) |
| LSP | partially adopted | adopted: typed error objects, capability-style declarations, unknown-field tolerance; rejected: `Content-Length` framing, dynamic registration, bidirectional calls |
| VS Code contributions | partially adopted | adopted: manifest describes the surface before any code runs (kinds, description, hooks); rejected: extension host process, lazy activation machinery |
| IntelliJ extension points | partially adopted | adopted: hooks are declared extension points with a fixed contract; deferred: `order = before/after` (§15) |
| Home Assistant manifest | partially adopted | adopted: validate-before-load discipline, manifest read before code, visible `invalid` status; rejected: auto-installing requirements |
| Caddy / xcaddy | rejected | the link-time model taken to its conclusion: a custom binary per plugin set — everything G2/G3 forbid |
| webpack stages | deferred | hook *stages* avoid hand-ordering; only relevant if hook ordering becomes a real bug (§15) |
| Zellij / Extism (WASM) | rejected | runtime in every mx, cannot run arbitrary shell, contradicts G1/G2 |
| go-plugin | partially adopted | adopted: protocol versioning vocabulary; rejected: handshake daemon, reattach, TLS/checksum layer |

## 14. Migration

1. `[CHANGE]` Unify the hook runner behind `PLG-23` while keeping v1 wire behavior; delete
   `mcpconfig::run_hook`. No manifest change required.
2. `[CHANGE]` `PLG-05`, `PLG-11`, `PLG-12`, `PLG-14`, `PLG-15`, `PLG-16` are core-side fixes;
   no manifest change required.
3. `[NEW]` Ship `schema_version = 2` (PLG-21) as opt-in; document the v2 envelope in
   `docs/plugins.md`; v1 stays supported indefinitely.
4. Tests: extend the five plugin suites per §12 before any behavior change lands; update
   `docs/plugins.md` "Remaining" as each item closes.

Constraints carried from the repo rules: no global install during development; tests pin every
argv/JSON change; `cargo test --offline` green is the gate.

## 15. Open questions (deferred, not part of this spec's v1)

- **Handshake / features field** (Nushell `Hello`, LSP capabilities): a bilateral
  version+features exchange would let hooks negotiate. Deferred: today's unilateral `engines`
  plus strict `schema_version` covers the real cases; revisit if a hook ever needs to branch on
  core features.
- **`after = <plugin>` ordering** (IntelliJ `order`, HA `after_dependencies`): one optional key
  to order hook execution deterministically. Deferred until a concrete ordering bug needs it.
- **Discovery (`hooks.describe`)**: let a plugin declare its signature so `mx plugins validate`
  can check what it announces. Deferred: the manifest stays the source of truth for
  authorization; discovery would only add a consistency check.
- **Self-hosted panels** (Zellij-style): migrating dashboard columns to `panel` plugins.
  Deferred: the dashboard's zero-fork, diff-painted loop is a core invariant (PLG-32); panels
  are the escape hatch, not the rule.
- **Per-plugin config section**: a `[plugins.<name>]` table passed to hooks. Deferred: argv +
  env covers current plugins; add when a second plugin needs structured settings.

## 16. References

- mx: `docs/architecture.md`, `docs/plugins.md`, `docs/agent-tools.md`, `src/plugin.rs`,
  `src/config.rs` (`parse_plugin`, `Default for Config`), `src/worker.rs` (`run_hook_line`,
  `hook_request`), `src/mcpconfig.rs` (`setup_for`, `run_hook`)
- Surveyed systems: [Nushell plugin protocol](https://www.nushell.sh/contributor-book/plugin_protocol_reference.html)
  · [VS Code contribution points](https://code.visualstudio.com/api/references/contribution-points)
  · [IntelliJ plugin.xml](https://plugins.jetbrains.com/docs/intellij/plugin-configuration-file.html)
  · [Home Assistant integration manifest](https://developers.home-assistant.io/docs/creating_integration_manifest/)
  · [LSP 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#initialize)
  · [Caddy modules](https://caddyserver.com/docs/extending-caddy)
  · [webpack plugins](https://webpack.js.org/concepts/plugins/)
  · [Zellij plugins](https://zellij.dev/documentation/plugins.html)
  · [Extism](https://github.com/extism/extism)
  · [hashicorp/go-plugin](https://github.com/hashicorp/go-plugin)
  · [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119)
