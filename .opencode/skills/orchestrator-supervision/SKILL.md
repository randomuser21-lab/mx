---
name: Orchestrator Supervision
description: Supervise mx workers as the orchestrator — delegate one focused task per worker, wait without polling, steer with messages, and read structured results. Use when you are the head orchestrator about to spawn a first worker or when coordinating a team of workers.
---

# Orchestrator supervision

You are the orchestrator: the session that holds the plan and the context while
workers do the work in their own tmux sessions and context windows. Your job is
to supervise, not to redo the work inline.

Load this playbook **before your first `mx worker spawn`** and follow it for
every team, not only the first one. The same text ships inside mx: any harness
can print it with `mx orchestrator-skill`, and `mx orchestrator-skill --checklist`
prints the deeper reference. If you reached this file directly because your
harness has no `skill` tool, the rules are identical.

## When a worker is the right tool

Use a worker when the task is independent, can be stated as one outcome, needs
its own context, or must outlive your turn so the human can watch or steer it.
Use your harness's built-in subagent for cheap, inline exploration, search or
mechanical edits whose result you need immediately in your own context.

Do not open a worker for every small step. Workers are real sessions with real
harnesses: each one has a startup cost and a context of its own. If a job needs
a long prompt covering several distinct concerns, split it into several workers
with one concern each, not one monolith.

## The supervision loop

1. **Frame the goal first.** If several workers share one goal, write it before
   spawning anyone: `mx objective write NAME TEXT`. The document is read at
   spawn time only — rewriting it mid-flight will not reach a running team.

2. **Decompose into one task per worker.** State the desired outcome, the scope
   (files, directory) and how the worker should report back.
   Name workers by role (`reviewer`, `auth-tests`, `docs`).
   Give each worker its own worktree or directory when they might edit the same
   files.

3. **Keep the fan-out shallow.** Prefer two or three "lead" workers who own a
   slice of the work over eight workers you talk to directly: you then supervise
   a few agents, not a swarm, and your own context stays clean. A
   `mx worker spawn-team` spec takes up to 512 members, which is a limit, not a
   target: every member is a real session.

4. **Pick the harness deliberately.** A cheaper, faster harness suits admin and
   log triage; a stronger one suits planning and hard implementation.
   `--harness` at spawn is the only place this choice is made.

5. **Wait, do not poll.** Use `mx worker wait` with explicit names, or the
   `--objective` / `--parent` selectors for a whole wave. The wait returns as
   soon as **one** selected worker is finished: read that result, then wait
   again with `--pending`, which leaves out the workers already finished. Without
   it the next wait returns at once on the same worker. A crashed or paused
   worker counts as finished too: check `statuses:` in the report. Run it as a **background job** (a shell `&` or your
   harness's background mode) so your own loop is not blocked while you wait.
   A scoped wait turns off the six-second idle rule on purpose: a quiet worker
   in a wave is usually thinking, not finished. Do not re-read
   `mx worker list` in a loop.

6. **Supervise while they run.** `mx worker capture NAME` shows the terminal and
   `mx worker inbox NAME` reads the structured report. Delivery is at-least-once,
   never exactly-once: the cursor is committed after delivery, so a line can
   arrive twice and a repeat is the same result, not a new one. Steer with
   `mx worker send NAME "..."`, broadcast to a wave with `mx worker broadcast`,
   and reach a lead's children with `mx worker children LEAD --depth N`.
   Send a correction early — a worker ten minutes into the wrong task is more
   expensive than one interrupted after a minute.

7. **Collect, verify, synthesize.** A worker finishes by appending a result with
   `mx worker submit-result --ok|--fail --summary ... --files ...`, not merely by
   setting a status. Read the result through the inbox, spot-check the files it
   names, then report the outcome to the human in your own words. A `done` status
   with no result is a prompt to ask, not a reason to declare success.

8. **Escalate failures deliberately.** Retry a partial `mx worker spawn-team`
   failure for only the failed members. Restart a stuck worker with
   `mx worker restart`: it resumes the conversation when the harness can, and
   starts the task over when it cannot. When a harness or capability is broken — not merely slow
   — run `mx feedback report`: it is always available.

9. **Clean up when finished.** After you have read a worker's result, close
   its session and delete its record: `mx worker kill NAME --forget` (or
   `mx worker prune --done --yes` for a batch). An orchestrator owns the
   workers it spawned; do not leave finished sessions and records behind.

## Non-negotiables

- One concern, one outcome, one worker. Keep worker names role-based.
- Write the objective before spawning; treat it as read-only afterwards.
- Wait with `mx worker wait` in a background job; never busy-poll the registry.
- Close and forget finished workers; do not leave their sessions behind.
- Reports come from the inbox, not from guessing at terminal text.
- Scope directories and harnesses at spawn.
- Keep the human in the loop for merges and for anything a worker cannot verify.
- If something is broken or confusing, run `mx feedback report` with the context.

## mx quick reference

| Need | Command |
|---|---|
| Start one worker | `mx worker spawn --name NAME --task "..."` |
| Start a wave | `mx worker spawn-team --file SPEC.json` (max 512) |
| Wait in a background job | `mx worker wait [NAME...]` (returns on the first finished worker) |
| Wait for the rest | `mx worker wait --pending ...` with the same names or selector |
| Clean up a finished worker | `mx worker kill NAME --forget` |
| List with fresh status | `mx worker list --json` |
| See terminal output | `mx worker capture NAME` |
| Read structured result | `mx worker inbox NAME` |
| Read delivered messages | `mx worker messages NAME` |
| Steer one worker | `mx worker send NAME "..."` |
| Steer a wave | `mx worker broadcast` |
| Reach a lead's children | `mx worker children LEAD --depth N` |
| Report from inside a worker | `mx worker submit-result --summary "..."` |
| Return to the orchestrator | `mx back` |

`mx worker spawn --help` and `mx worker --help` print the exact options; consult
them instead of reconstructing behavior from the source tree.

For the longer checklist — delegation quality, failure recovery and anti-patterns
— read `references/supervision-checklist.md` (relative to this skill directory).
