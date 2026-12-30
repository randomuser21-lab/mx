# Changelog

## Unreleased

No version has been tagged yet.

### Check this when you update

- **A config written by an older `mx init` keeps its old defaults.** It wrote
  every setting in full, so it hides later changes: Codex without its approval and
  sandbox options, for one. Run `mx init` in a new project to see the current file,
  all in comments, and delete from yours the lines you did not choose.
- **OpenCode:** the same old file can hold `--session ses_{session}`. mx now
  ignores exactly that pair and chooses the session itself. A worker spawned before
  the update continues the session it had, and `--fresh` leaves it.
- `<root>/.mx/config.toml` is not read any more. `mx doctor` reports one.
- A `[harnesses.codex-fast]` table (a name built on a built-in's) without a
  `command` cannot be started any more: it inherits nothing. The rest of the config
  still loads, with a warning, and `mx doctor` shows that harness as broken.
- mx adds its session flags for Claude Code, OpenCode and Pi only when the harness's
  `command` is `claude`, `opencode` or `pi` itself. Behind a wrapper of another name, a
  restart gives the task again.
- `mx worker spawn`, `approve` and `spawn-team` exit 1 when a worker started but
  its task never reached it. `prune` and `inbox --all` exit 1 when one worker
  could not be handled.
- **Pi:** mx now keeps the conversation of each worker in its own state directory,
  so `pi --resume` does not list it and `mx worker kill --forget` deletes it. This
  needs Pi 0.30.0 or later.
- mx compiles on Linux only.

### Workers

- `mx worker restart` and `mx restore` resume the conversation when the harness
  can. `--fresh` starts over. This was tested with fake harnesses, not yet with
  the real ones.
- `mx worker send` reopens a worker that is done, error or paused, before it types
  the message, so a quick answer counts. If the message does not arrive, the worker
  gets its status back. `mx worker broadcast` never reopens one.
- A launch cut before the task was typed (free-pi, Freebuff) is remembered: the
  next restart types it, unless you sent the worker something else.
- A worker may close its own descendants and nobody else, `--force` or not.
  `prune` and `restart` run by a worker follow the same rule.
- `mx worker wait --pending` waits for the workers not finished yet.
- `mx worker wait` does not take a worker that is being killed for a finished one.
- A worker being launched is not taken for a stopped one, and two restores do not
  start every worker twice. `mx restore` names a worker that is still starting.
- A failed relaunch keeps the previous record.
- A Codex worker can report its result: it may write to the `status/` folder of
  the project state, and nothing else there.
- Results say which run they belong to. A refused one is kept, and exits 1.
- The event log rotates at 4 MiB. `mx worker watch` refuses an unknown name.
- The finish hook runs each time a worker finishes, not once in its life. A failed
  restart or message does not run it again, nor does a worker that seems to exit
  and come back.
- `mx worker prune` leaves a failed worker alone when mx only read the error on
  its screen and its session still runs.
- `mx worker submit-result` says so when the worker's folder was moved or deleted,
  and does not create it again.
- Words on a worker's screen no longer mark it as failed by themselves.
- Reused names do not adopt the children of the previous worker.
- `mx worker spawn-team` checks every member before it starts one, reserves their
  names, records and launches them 8 at a time and returns after the last launch. A finished member
  frees its memory budget when its process ends; `--close-done` closes its session.
  A budget that is not a whole number is refused.

### Dashboard

- `q` asks twice while an action is running, and closing a worker that has
  descendants needs a `y`.
- `NO_COLOR` is honoured.
- A palette for light terminals: `general.theme` is `auto`, `dark` or `light`.
  `auto`, the default, reads `COLORFGBG` and stays dark without it.
- Alt keys (over a slow link too), broken pastes and wide symbols are read and drawn correctly.

### Commands

- `mx init` numbers its backups, writes its file as comments, and exits 1 when the
  global config is the broken one.
- `mx install` refuses a damaged block instead of deleting text, and follows a
  symlink.
- `mx models` falls back to the static list, and stops a command after 30 seconds.
- `mx objective write` accepts `--`, and warns above 2000 characters.
- `mx back` and `mx worker open` work from another tmux server.
- An external `mx-<verb>` receives the project and the socket.
- `mx --root DIR` reaches the workers of a deleted project folder.
- Error messages say what to do next. `mx config --help` lists every key and
  variable.
- `mx worker list | head` ends quietly.

### Security and files

- `~/.mx` is private to its owner (0700).
- Symlinks planted by a worker are refused on every architecture mx supports.
- Temporary files left by a crash are cleaned up, whatever the file is called.
- Launches of any size, in a directory of any name, reach tmux unchanged.

### Project

- `LICENSE` (MIT) and this file were added. The old audit reports moved to
  `docs/archive/`.
