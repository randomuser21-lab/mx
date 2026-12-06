# Hardening log

A record of the correctness, security, performance and test work done in one
autonomous pass over the tree. Each entry is a real defect with a test that
fails before the fix and passes after. The module split (each file ≤ 500 lines)
and the clippy/doc refresh are noted at the end.

## Bugs fixed

### Security

- **Caller identity could be borrowed from a sibling.** `worker::caller_from_pane_or_tty`
  trusted `MX_TMUX_SOCKET` + `TMUX_PANE`: it asked the server for that pane's
  session and returned its record. A restricted worker could read `list-panes -a`,
  export a sibling's `%N` and inherit that sibling's `--mx-tools` policy. The pane
  is now matched by the caller's controlling tty; `MX_TMUX_SOCKET` only selects
  which server to ask. (`src/worker/identity.rs`)
- **Terminal injection through `mx master --list`.** The project header printed
  `group.root` (derived from a record's `dir`) without `display_safe`, so a worker
  could spawn a child with escape codes in `--directory` and have them run on the
  orchestrator's terminal. Both header fields are sanitized now.
  (`src/master.rs`)

### Correctness

- **Zombie on tmux timeout.** `tmux::drive` killed the child at the deadline but
  never `wait()`ed it, so every timed-out call left a zombie in the long-lived
  dashboard. Reap after kill. (`src/tmux/run.rs`)
- **Zombie on a failed buffer write.** `tmux::type_text` returned on a `write_all`
  error (EPIPE) without reaping the `load-buffer` child. Kill + wait before
  returning. (`src/tmux/send.rs`)
- **A record could resurrect after `kill --forget`.** `registry::remove` skipped
  the content scan of non-canonical files while the canonical file existed, so a
  renamed copy visited first survived the forget and reappeared. Every non-
  canonical file is content-checked now. (`src/registry/store.rs`)
- **A stale status channel was merged into a fresh record.** `spawn` did not clear
  `.mx/status/<stem>.status`, and the merge applies a channel not older than the
  record; a restart in the same second read `done` before the worker ran. The
  channel is consumed once the name is free. (`src/worker/spawn.rs`)
- **`spawn_team` started a wave past its settle deadline.** `if hit_timeout &&
  settled.is_empty()` let one more full wave (a real spawn per member) run after
  the budget. The deadline is a deadline: `if hit_timeout`. (`src/worker/team_spawn.rs`)
- **A renamed record never received its status.** The status merge rebuilt a
  canonical path that does not exist for a renamed/legacy record and dropped the
  report. It resolves the real path by content (`registry::record_paths`).
  (`src/registry/status.rs`, `src/registry/store.rs`)
- **The message drain could re-deliver after a failed requeue.** If publishing the
  requeue failed after some lines were delivered, the full claim was left for a
  later reclaim to re-deliver. The undelivered subset is published instead; loss
  is preferred to duplication. (`src/messages/drain/mod.rs`)
- **Single-quoted array element with a trailing backslash was rejected.**
  `bracket_depth` and `parse_array` treated `\` as an escape inside any quote;
  only double-quoted strings have escapes. (`src/config/parse.rs`, `src/config/value.rs`)
- **The Prime refresh thread could hang.** `run_child`'s success path joined the
  reader threads without a bound; a lingering helper holding the pipe open hung
  `list`/`status`/`wait`. Joins are bounded and bytes already read survive.
  (`src/prime/run_child.rs`)
- **`mx worker children` showed a stale status.** `cmd_children` passed `None` to
  `refresh_statuses`, skipping approval sweeping, Prime roster adoption and plugin
  status hooks. It threads the loaded config like `cmd_list`.
  (`src/commands/list.rs`)
- **Invalid plugin manifests were invisible.** A manifest that failed validation
  was only a boot warning; `mx plugins list` now shows it as an `invalid` row with
  the reason (JSON shape unchanged). (`src/plugin/`)

## Performance

- **Feed scan resolved `workers_dir` per worker.** `messages::log_path` canonicalized
  the project root (a syscall) and hashed it into fresh strings for every worker,
  every 2 s pass — 2000 times at 2000 workers, all for one directory. It is
  resolved once per pass and scratch buffers are refilled. A `cfg(test)` counter
  pins `workers_dir_calls() == 1` per pass. (`src/feed/counter.rs`)

## Tests

- De-flaked `lock::tests::reacquiring_a_full_lock_is_reentrant_not_a_self_deadlock`
  (no real clock; the reentrant path returns before any wait) and
  `idle_timeout_surfaces_a_stuck_worker_as_waiting` (explicit fake activity, no
  spawn→list latency assumption). Both 30/30 stable.
- Coverage added for `recover_after_failed_publish`, `record_paths`, the caller
  slow path, and array bracket/quote edges.

## Structure and hygiene

- Every source file is ≤ 500 lines: large modules became `module/mod.rs` +
  submodules with `pub use` re-exports, so `crate::module::X` paths are unchanged.
- `cargo clippy --all-targets` is clean (0 warnings).
- `docs/architecture.md` and `AGENTS.md` module maps refreshed to the final
  structure; `docs/library-review.md` records why the zero-dependency rule holds.

## Deferred (need a design decision)

- Plugin envelope v2 (`schema_version = 2`, PLG-21/23): a new per-hook response
  format and migration, deliberately out of scope for a minimal patch.
- The `replaces` manifest key (schema §6.1): semantics underspecified in the spec.
- Drain data loss on a double failure (requeue publish fails and the undelivered
  subset cannot be published): accepted, loss over duplication.
- A unit test mutates process-global env (guarded, restored before the assert); a
  latent race with a concurrent test that reads `PATH`, benign in practice.