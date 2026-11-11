# Slice 5 — Registry persistence & hand-rolled JSON

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file. You MAY compile throwaway probes outside the repo (e.g. `/tmp/jsonprobe`) if you want to prove a parser bug; do not add files to the repo.

## Mission
Audit the on-disk state (`.multiplexeur/workers/*.json`), its atomicity and concurrency story, and the custom JSON parser/serializer. Multiple `mx` processes — the dashboard plus every worker's CLI calls plus MCP servers — mutate this directory concurrently, so a non-atomic write is user-visible data loss.

## Read first
- `src/registry.rs:1-70` — `Worker`, `workers_dir`, `legacy_agents_dir`, `ensure_state`, `RegistryLock`, `lock`
- `src/registry.rs:71-141` — `list`, `find` (including any dir fallback)
- `src/registry.rs:141-226` — `save`, `remove`, `file_stem`, `read_worker`
- `src/registry.rs:226-306` — `to_json`, `tree_order`, `json_string`
- `src/registry.rs:307-end` — `Json` enum, `JsonParser`, number/escape handling and its tests
- `src/util.rs:431-474` — `ensure_dir`, `atomic_write`, `fnv1a`
- `src/main.rs:399-425` — `cmd_init` backup path (uses `fs::copy`)
- Concurrent writers: `src/mcp.rs:200-275`, `src/worker.rs:65-260`, `src/main.rs:793-822` (`refresh_statuses`)

## Questions to answer with evidence (file:line)
1. Does `save` actually use temp-file + rename (`atomic_write`), or a direct `write`? Quote the code. If atomic, is the temp name unique per process (two writers, same pid-independent name)?
2. The comment near `src/registry.rs:52` claims something about locking — is `RegistryLock` acquired by every mutating path, or is it decorative? Grep all `lock(` call sites and list them. What happens on a stale lock file (process killed while holding it)?
3. `list`: what does it do with a corrupt/half-written JSON file — skip, error the whole listing, or panic? Is one bad file able to break `mx` entirely?
4. `json_string`: are control chars < 0x20, `"`, `\`, DEL (0x7f), and non-BMP chars escaped correctly? Round-trip a string with a newline, a tab, an emoji, and a lone `\u{7f}` through `to_json` → `Json::parse`.
5. `JsonParser`: how are numbers represented (`Number(u64)`)? What happens on `-1`, `1.5`, `1e9`, `18446744073709551616`? Can deep nesting blow the stack? Are unescaped control characters inside strings accepted? Is trailing garbage after the top-level value rejected?
6. `tree_order`: on a cycle or a missing parent, does it terminate? Show the loop guard.
7. `find`: is it a linear scan, and is it affected by legacy `agents/` dir presence? Can two files with different stems both match one name (`file_stem` sanitisation)?
8. `remove`: does it remove children, and does it handle a file whose stem was renamed (test `forget_removes_a_record_whose_filename_was_renamed` implies the mapping is not name→file)?

## Definition of a real finding
Durable corruption (torn write, lost record), a round-trip that changes data, a parser panic/accept that should reject, or a listing that fails because of one bad file. Include the failing input verbatim.

## Output
Write `reviews/05-registry-json.md`, max 110 lines:

```
# Review — registry & JSON
## Verdict
## Findings (ranked by severity)
### [S5] Title
- file:line · failing input · observed vs expected · impact · fix
## Concurrency map
| mutator | lock? | write mechanism |
## Questions answered
```

End with `mx worker status done` from your shell. Do not modify any other file.
