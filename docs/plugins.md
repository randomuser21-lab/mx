# Plugins

Every capability mx can delegate is a plugin: a directory holding a
`plugin.toml` and the argv that runs it. The core keeps only what cannot be
delegated — the registry, the worker records, tmux, the dashboard loop.

This page describes what exists, then what is still open.

## Layout

```
.mx/plugins/<name>/plugin.toml      project tier
~/.mx/plugins/<name>/plugin.toml    global tier
```

Both tiers load, global first; a project plugin of the same name replaces the
global one with a warning. Loading never blocks the boot: a broken manifest
becomes a warning in `Registry::warnings`, and `Config::load` reports each one
through `log::warning`.

## Manifest

The schema is flat: keys at the top, hooks in their own sections.

```toml
schema_version = 1          # absent = 1; a newer value is refused
name = "panel-demo"         # must equal the directory name
kind = "panel"              # cli | panel | tool | harness | hook
description = "un panneau"
command = ["printf", "one\ntwo\n"]
requires = ["STATUS"]       # subset of STATUS, ARGV
enabled = true
engines = "0.2"             # MAJOR.MINOR; unsatisfied -> warning + skip
interval = 5                # panel only, 1..=3600

[hooks.status]              # argv arrays, one hook per section
status = ["sh", "-c", "exit 2"]
```

`name` is the directory name: a manifest that declares another is refused, and
the name must match `^[a-z0-9][a-z0-9-]{0,31}$`. A plugin named after a core
verb is refused at load, so the name can never shadow the dispatch.

`src/plugin.rs` owns the model (`Kind`, `Plugin`, `Hooks`, `Origin`,
`Registry`), the rules (`validate`) and the lookup order (`load`);
`src/config.rs` owns the TOML subset and `parse_plugin`.

## Kinds

| kind | what it does |
|---|---|
| `cli` | adds a top-level verb: `mx <name> [args…]` |
| `panel` | feeds a dashboard side column, refreshed every `interval` seconds |
| `tool` | may own a harness's MCP wiring and install recipe |
| `harness` | becomes a harness; replaces a built-in of the same name |
| `hook` | adds lifecycle hooks without adding a verb |

## Dispatch

`mx NAME` resolves in this order: a `cli` plugin (or a `hook` plugin with a
`command`), then the protected verbs, then `mx-NAME` on `PATH`, then the
`unknown command` error, which lists the configured plugins. The child inherits
stdin/stdout/stderr and its exit code is mx's.

`mx plugins list [--json] | validate <file> | show <name>` inspects the registry;
`mx config` reports the enabled plugin count.

## Hooks

One JSON line per message, `schema` always `1`.

```
{"schema":1,"hook":"spawn","ctx":{"worker":…,"parent":…,"root":…,"dir":…,"socket":…,"session":…,"resume":false,"fresh":false}}
{"ok":true,"args":["…"]}
{"ok":false,"error":"…"}
```

`spawn`, `status`, `doctor` and `mcp` all read this envelope; `install` has no
stdin contract and inherits stdio so its output reaches the user. A hook that
answers `ok:true` may omit `args` (= no addition). Every hook rejects an empty
argv at load.

| hook | contract |
|---|---|
| `spawn` | the answer's `args` are **appended** to the driver's argv; runs before the registry lock, never under it |
| `status` | exit code is the status: 0 running, 1 waiting, 2 done, 3 error; any other code warns once per plugin and keeps the usual source; terminal statuses are never re-classified |
| `doctor` | `plugin <name> ok|ko`, never fails `mx doctor` |
| `mcp` | replaces the per-worker MCP wiring; the `mcp` key picks the `claude`/`codex`/`none` base; `args` are appended to the base wiring and a refusal removes the base files |
| `install` | replaces the per-harness install; runs with `cwd` = project root, stdio inherited |

Every hook is bounded by a 5 s timeout and killed on expiry, so a wedged plugin
cannot stall a spawn, a status pass, or `mx doctor`.

## Panels

`PanelCache::refresh` runs each enabled panel no more often than its interval,
caps stdout at 64 lines / 8 KiB, drains stderr on its own thread, and reports a
failure as `error` instead of panicking. The dashboard refreshes before each
draw; `p` opens the panel screen, `P` pauses.

## Status

Tranches 0-5 of the migration are merged: contract and `mx plugins`, external
verbs, harness plugins, wiring recipes, panels, hooks. `cargo check` is clean
and the plugin suites (`plugins`, `plugins-harness`, `plugins-panels`,
`plugins-wiring`, `plugins-hooks`) pass. Two review passes closed the hook,
manifest, wiring, panel and CLI findings.

## Remaining

Still open after the review passes:

- A `spawn` hook runs before the request is fully validated.
- `spawn_team` renders a stale listing.
- A same-name harness plugin keeps the built-in's driver (spawn plan, status
  source, task delivery); only label, command, args and `enabled` are overlaid.
  A plugin cannot disable the default harness, because that would block boot.
  A new-name harness plugin cannot declare `resume_args`/`model_args`.
- `tests/team.rs` has two failures that predate the migration (record order
  `pending: two, one`); they are not plugin-related and were left alone.