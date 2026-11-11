# Review — worker lifecycle

## Verdict
The normal spawn → kill → restore paths and subtree deletion hold. Three transitions are unsafe: a failed spawn can leave a live untracked session, `restart` can rewrite `parent` into a cycle that makes `kill` close the wrong side of the tree, and a failed `restart` kills the old session before validating its replacement.

## State machine

| from | event | guard | result |
|---|---|---|---|
| absent | spawn | free name/slug/session, valid dir+harness, depth ≤ max | session + `running` record |
| absent | spawn fails after `new-session` | only save failure kills it (worker.rs:243-246) | **live orphan, no record** |
| running | restart | record exists; old session killed first (:250-256) | same name/session, new parent from `MX_AGENT` |
| running | kill / kill --forget | descendants by parent link (:348-363) | subtree closed; records `killed` / removed |
| not done/killed | restore | session absent (:317-323) | respawned `running`; stored `depth` order |
| done | `status running` | none (:389-403) | revived; next `restore` relaunches it |
| any live | harness exits | list inference only | shown `exited`; record unchanged |

## Findings (ranked by severity)

### [S4] Oversized spawn leaks a live, untracked session and burns the name
- `src/tmux.rs:129-141` · `new_session` creates the session, then `respawn-pane`'s `self.run(...)?` returns `Err` on a transport failure (E2BIG, e.g. a 300 KB task) before the `!status.success()` branch that kills the session. `spawn` fails at `src/worker.rs:203-204` and writes no record.
- Repro: `mx --root /tmp/orph init`, then MCP `spawn_worker` with a 300000-char task. Output: `cannot create tmux session: ... Argument list too long`; `tmux -L orph-probe ls` still shows `mx-orphan1`; `.multiplexeur/workers/` is empty.
- Impact: the harness is invisible to `mx worker list`, and a retry fails with “tmux session ... already exists but is not tracked” (worker.rs:110-114). The name stays poisoned until manual `tmux kill-session`; the error blames tmux, not task size.
- Fix: kill the session on `Err` from that call, and reject oversized tasks before `new-session` (the MCP path has no size check, src/mcp.rs:117-134).

### [S4] `restart` reparents to the caller's `MX_AGENT`, creating cycles
- `src/worker.rs:141-146` · `Some(old.parent)` is filtered out when the parent is empty, so `spawn` falls back to `env::var("MX_AGENT")`. Restarting a root from inside its child rewrites `root.parent=child`.
- Repro: spawn `root`; spawn `child` with `MX_AGENT=root`; `MX_AGENT=child mx ... worker restart root`. Records now hold `root.parent=child` and `child.parent=root`; `mx ... worker kill child` also kills `mx-root` (confirmed). Spawning under `child` then hits `max_depth` because `depth_of` counts the cycle.
- Impact: `kill` closes the parent when asked for a leaf, and the dashboard draws the parent under its own child. `depth_of` silently stops at 64 hops (:36-45); `descendants` stops at 1000 (:372-377) and pulls the target's ancestor into the subtree.
- Fix: preserve an empty parent explicitly instead of consulting `MX_AGENT`; reject a parent that is the worker or one of its descendants.

### [S4] `restart` kills the live session before validating the replacement
- `src/worker.rs:250-256` kills `old.session`, then `respawn_record` validates dir and harness (:269-280) and only re-saves the old record on failure (:297-302).
- Repro: spawn `w -d DIR`; move `DIR`; `mx worker restart w`. Error: “working directory no longer exists”; `mx-w` is gone and only the record remains. A removed harness does the same.
- Impact: a failed restart destroys a running worker. The record survives, the process does not, and restart cannot succeed until the directory/harness is restored.
- Fix: resolve dir/harness and check session conflicts first; or start a temporary session and swap it in only after `new_session` succeeds.

### [S4] `done` is not terminal and can be resurrected into a restorable worker
- `src/worker.rs:389-403` accepts every status from every state. `src/mcp.rs:260-264` exposes `set_worker_status` with no session or terminal check; `mx status NAME running` does the same (main.rs:639-655).
- Repro: spawn `a`; `worker status a done`; `worker status a running`; delete the tmux session; `mx restore` relaunches `a`. Restore skips only the recorded status (worker.rs:321-323), not the fact that the worker finished.
- Impact: completed workers silently return after a reboot; a `killed` record can be made `running` without a session. README's skip rule holds only until status changes.
- Fix: track a terminal flag, or reject `done`/`killed` → `running` outside an explicit restart.

### [S4] 16-bit slug suffix collides for distinct 48-character names
- `src/worker.rs:55-63` truncates to 36 chars and appends `(fnv1a(name) >> 16) as u16`: 1/65536 per pair sharing the prefix (birthday ≈ n²/131072; ~50% at 300 names).
- Pair: `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa000000000000` and `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa000000000001` both yield `mx-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-1ee1`. The second spawn is rejected by the duplicate guard (worker.rs:101-109), not silently mapped.
- Impact: a valid distinct name cannot be created; the message blames the chosen name. Fix: append at least 32 hash bits (the registry already uses 64 in `file_stem`).

## README claims vs code

| claim | code | holds? |
|---|---|---|
| quit `mx`: session runs, record stays | dashboard quit kills no session | yes |
| close terminal: session runs, record stays | detached session, attach is non-owning | yes |
| reboot: session gone, record stays | JSON state is independent; list shows `exited` | yes |
| restore recreates missing sessions | skips live, `done`, `killed` (worker.rs:317-323) | yes |
| parents restored first, tree in order | stored `depth` (:315), not live links | partially |
| killed keeps record; `--forget` removes it | worker.rs:355-362 | yes |
| restore_on_start recreates after reboot | main.rs:833-847 | yes |

## Questions answered

1. **Restore ordering:** sorts the stored `depth`, not recomputed links (worker.rs:314-315). A child of a `done` parent is restored alone; `tree_order` renders it at the root (registry.rs:277-283). Ordering also breaks for stale/cyclic depth values.
2. **Kill vs forget:** both close the whole `descendants` subtree, deepest first, then mark `killed` or remove each record (worker.rs:348-363); no normal orphan. Exception: a corrupt record at a non-derived filename is hidden by `list`, so descendants misses it and `kill NAME --forget` exits 0 having removed nothing (observed `x.json` and `mx-x` both remained). `mx worker list` never shows unmanaged sessions (main.rs:447-487).
3. **Restart:** preserves `created`, `task`, `orchestrator`, non-empty `parent`; resets status to `running`/`waiting` (worker.rs:229, 236-241); slug/session are unchanged. It kills the old session first (:253-255), so a surviving `remain-on-exit` shell is removed; a failing `kill-session` aborts before touching the record.
4. **Spawn idempotency:** neither case is idempotent, and neither is documented. Existing name + gone session → “already exists” (worker.rs:98-100); untracked tmux session → “already exists but is not tracked” (:110-114). There is no adopt/reuse path. The test named `spawn_is_idempotent...` actually asserts both fail (tests/integration.rs:193-204).
5. **Slug collision:** 16 bits; pair and probability above. The duplicate guard turns it into a rejected spawn rather than a silent session collision.
6. **Statuses:** `running|waiting|done|error|paused|killed` are legal (worker.rs:390); `done` is not terminal. MCP message/status paths write `running` (mcp.rs:210, 224, 248, 260-264), which `restore` then treats as resumable. `mx status done` derives the name from `MX_AGENT` (main.rs:641-646); if that name has no record, it fails with “does not exist” and does not fall back to the session name.
7. **Cycles/self-parent:** direct self-parent is blocked (worker.rs:146), but the 2-cycle is reachable through restart. `depth_of` caps silently at 64; `descendants` caps at 1000 and can include an ancestor; `tree_order` terminates via `seen`. No infinite loop, but `kill` cascades the wrong way.
   **Confirmed end to end by the orchestrator** (tmux 3.8, clean env so `MX_AGENT` is the only
   variable under test): after spawning `root` (parent `''`, depth 0) and `kid` (parent `root`,
   depth 1), `MX_AGENT=kid mx worker restart root` rewrote `root.parent = 'kid'`, `depth 2`;
   `mx worker kill kid` then closed **both** sessions (`no server running` afterwards). The
   self-parent guard does not cover the 2-cycle, and the damage is exactly as described: an
   explicit kill of a leaf takes its former parent with it.
   Traps to avoid when reproducing: wrapping the call in `env -u MX_AGENT` removes the very
   variable under test and makes the cycle look unreproducible; and a plain `mx worker restart`
   run from a shell that inherited `MX_AGENT` silently reparents every worker it touches.
8. **README table:** all three survival rows hold; “parents first” is only as good as the stored `depth`; restore's `done`/`killed` skip is defeated by status resurrection.
