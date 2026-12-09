//! Static help pages for the two spawn subcommands: `mx worker spawn` and
//! `mx worker spawn-team`.

/// The page an agent reads before spawning. It must list every option the
/// parser accepts: the generic index here is what sent agents into mx's
/// source tree to find out whether a flag exists.
pub(crate) const WORKER_SPAWN_HELP: &str = r#"mx worker spawn — start a worker in its own tmux session

Usage:
  mx worker spawn --name NAME [--harness HARNESS] [--task TEXT] [-d DIR]
                  [--model NAME]
                  [--mx-tools all|parent-only|none|LIST]
                  [--objective NAME] [--open]
                  [--approve] [--approve-timeout SECS]

Options:
  --name, -n NAME      worker name, unique in this project (max 48 characters)
  --harness, -H NAME   configured harness name; defaults to
                       general.default_harness. Built-ins are claude, codex,
                       pi, omp, freepi, opencode and unharnessed;
                       "mx config" lists what is configured.
  --task, -t TEXT      the work to do; also accepted as the first free
                       argument. Empty opens the harness interactively.
  --dir, -d DIR        working directory (default: the project root)
  --model, -m NAME     pin the model this worker runs, e.g. sonnet or opus.
                       The flag is placed where the harness's model_args
                       template says, and kept on the record so a restart
                       relaunches the same model. "mx models HARNESS" lists
                       what a harness offers. A harness with no model_args
                       rejects the flag instead of dropping it.
  --mx-tools SPEC      which mx tools the worker may call: all, parent-only,
                       none, or a comma-separated list such as
                       message_parent,read_worker. `set_worker_status:self`
                       allows a worker to report only its own status, and
                       `navigate` allows `mx back` / `mx worker open`. A child
                       can only narrow its parent's policy, never widen it.
                       "none" still allows `mx worker submit-result`.
  --objective, -O NAME shared objective this worker belongs to. The slug goes
                       on the record and the text of
                       .mx/objectives/NAME.md is folded into the
                       brief, so a whole team starts from the same goal.
                       "mx objective --help" writes and lists them.
  --open               attach to the new session after starting it
  --approve            record the worker and stop: the harness starts only
                       after "mx worker approve NAME". The request is visible
                       in "mx worker list" as `pending`, and the inbox is not
                       consumed until it is approved.
  --no-approve         the opposite, for a project that sets
                       general.default_approve = true and wants one spawn
                       without a human.
  --approve-timeout S  deny the request if nobody answers within S seconds;
                       0 (the default) waits forever. The deadline is stored
                       on the record, so it survives a restart.

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name audit --mx-tools parent-only --task "Read the config"
  mx worker spawn --name api --objective de-risk-mx --task "Harden the spawn path"
  mx worker spawn --name migrate --approve --task "Run the migration"
  mx worker approve migrate    then, and only then, it starts
  mx worker deny migrate "not now"

Afterwards:
  mx worker list --json    machine-readable state
  mx worker capture auth   what its terminal shows now
  mx worker wait auth      block until it finishes
"#;

pub(crate) const WORKER_SPAWN_TEAM_HELP: &str = r#"mx worker spawn-team — start several workers from one spec

Usage:
  mx worker spawn-team --file SPEC.json [--open]
  mx worker spawn-team SPEC.json

The spec is the same object the MCP `spawn_team` tool accepts, so a team an
worker describes can be replayed by hand and a team written by hand can be
handed to a worker unchanged:

  {
    "objective": "de-risk-mx",
    "directory": "/path/to/tree",
    "mx_tools": "parent-only",
    "harness": "omp",
    "max_in_flight": 4,
    "memory_budget_mb": 15800,
    "stream_timeout_secs": 600,
    "workers": [
      {"name": "spawn-audit", "task": "Audit the spawn path", "harness": "omp", "model": "opus"},
      {"name": "protocol", "task": "Check the report channel", "mx_tools": "none"}
    ]
  }

Only "workers" is required; each member needs a "name" and a "task". A team
is at most 12 members: a larger spec is refused before anything starts. A
top-level "harness" is the default for every member that names none (a
member's own "harness" wins; with neither, general.default_harness). The
top-level budget keys are "max_in_flight", "memory_budget_mb" and
"stream_timeout_secs"; the --max-in-flight, --memory-budget and
--stream-timeout flags override the spec. A member may set its own
"mx_tools", which must be narrower than the team's, and its own "model" (pinned
on that member's harness command line, refused when the harness config has no
model_args). A member may also declare "memory_mb", the memory it expects to
use; the streaming budget reads it.

Streaming
---------
By default every member starts at once. --max-in-flight N (spec key
"max_in_flight") and --memory-budget MB (spec key "memory_budget_mb") turn
the batch into a stream: members start in spec order, at most N at a
time, and only while the memory the running members declare adds up to MB. As
a member finishes (or its session dies) the next one takes its place. A member
that declares no memory_mb is assumed to cost an even share of the budget, so
--memory-budget alone runs one member at a time unless members declare their
own footprint.

The call still returns once, with one report: it is synchronous from the
caller's point of view. The price is --stream-timeout SECS (default 3600): a
member that has not settled by then stops the stream, and the members that
never started are listed in "deferred" instead of blocking forever. A team that
was never fully started exits 1.

Budget values are positive integers. The CLI flags refuse a non-number
outright, and through MCP a non-null "max_in_flight"/"memory_budget_mb" that
is not a positive integer is rejected; in a spec file an absent, null, zero
or otherwise non-positive-integer budget field is treated as unset for that
field.

Every member is checked before the first tmux session starts, so a bad name, a
repeated name, two names that map to the same session, an unknown harness fails
the whole call and starts nothing. tmux sessions cannot be
rolled back, so a failure after that point leaves the earlier members running;
the report names exactly which ones.

The report is one JSON object on stdout:

  {"created":[{"name":…,"session":…,"harness":…}],
   "failed":[{"name":…,"error":…}],
   "warnings":[{"name":…,"warning":…}],
   "deferred":["name",…]}       only when a stream stopped early

Exit status is 0 only when the whole team started. It is 1 when none did,
when any member failed after preflight (even if the others started), or when
a stream stopped early and left members deferred.

Options:
  --file, -f PATH      path to the JSON spec
  --open               attach to the first created session
  --max-in-flight N    at most N members running at once
  --memory-budget MB   declared memory the running members may add up to
  --stream-timeout S   seconds to wait for a member to settle (default 3600)

Afterwards:
  mx worker list --objective de-risk-mx     the team and its statuses
  mx worker wait --objective de-risk-mx     block until the team is done
  mx objective show de-risk-mx              the goal they started from
"#;
