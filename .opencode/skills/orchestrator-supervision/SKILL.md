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
   (files, directory), the tool policy and how the worker should report back.
   Name workers by role (`reviewer`, `auth-tests`, `docs`).
   Give each worker its own worktree or directory when they might edit the same
   files.

3. **Keep the fan-out shallow.** Prefer two or three "lead" workers who own a
   slice of the work over eight workers you talk to directly: you then supervise
   a few agents, not a swarm, and your own context stays clean. A team is at most
   12 members — split larger jobs into waves with `spawn_team` / `spawn_worker`.

4. **Apply least privilege at spawn.** This is the only reliable time to set it:
   - `--mx-tools parent-only` for a worker that only reports back; spawning and
     `report_feedback` are refused, but it can still finish: `mx worker
     submit-result` and `mx feedback report` always work.
   - A child never gains tools its parent lacked, so a narrow parent protects
     the whole subtree.
   - Pick `--harness` deliberately: a cheaper/faster harness for admin and log
     triage, a stronger one for planning and hard implementation.

5. **Wait, do not poll.** Use `wait_workers` (or `mx worker wait`) with explicit
   names, or the `objective` / `parent` selectors for a whole wave. A scoped wait
   turns off the six-second idle rule on purpose: a quiet worker in a wave is
   usually thinking, not finished. Do not re-read `list_workers` in a loop.

6. **Supervise while they run.** `read_worker` shows the terminal;
   `read_worker` with `inbox: true` or `messages: true` reads the structured
   report and the messages you sent. Delivery is at-least-once, never
   exactly-once: the cursor is committed after delivery, so a line can arrive
   twice and a repeat is the same result, not a new one. Steer with
   `message_worker`, broadcast to a wave with `message_objective`, and reach a
   lead's children with `message_children` (`depth: 2` for grandchildren).
   Send a correction early — a worker ten minutes into the wrong task is more
   expensive than one interrupted after a minute.

7. **Collect, verify, synthesize.** A worker finishes by appending a result with
   `mx worker submit-result --ok|--fail --summary ... --files ...`, not merely by
   setting a status. Read the result through the inbox, spot-check the files it
   names, then report the outcome to the human in your own words. A `done` status
   with no result is a prompt to ask, not a reason to declare success.

8. **Escalate failures deliberately.** Retry a partial `spawn_team` failure for
   only the failed members. Restart a stuck worker with `mx worker restart`.
   When a harness or capability is broken — not merely slow — call
   `report_feedback`: it is always available, even under a restricted policy.

## Non-negotiables

- One concern, one outcome, one worker. Keep worker names role-based.
- Write the objective before spawning; treat it as read-only afterwards.
- Wait with `wait_workers`; never busy-poll the registry.
- Reports come from the inbox/messages, not from guessing at terminal text.
- Scope tools and directories at spawn; a child can only be narrowed further.
- Keep the human in the loop for merges and for anything a worker cannot verify.
- If something is broken or confusing, call `report_feedback` with the context.

## mx quick reference

| Need | Tool / command |
|---|---|
| Start one worker | `spawn_worker` / `mx worker spawn --name NAME --task "..."` |
| Start a wave | `spawn_team` / `mx worker spawn-team --file SPEC.json` (max 12) |
| Block until settled | `wait_workers` / `mx worker wait [NAME...]` |
| List with fresh status | `list_workers` / `mx worker list --json` |
| See terminal output | `read_worker` / `mx worker capture NAME` |
| Read structured result | `read_worker` with `inbox: true` / `mx worker inbox NAME` |
| Read delivered messages | `read_worker` with `messages: true` / `mx worker messages NAME` |
| Steer one worker | `message_worker` / `mx worker send NAME "..."` |
| Steer a wave | `message_objective` / `mx worker broadcast` |
| Reach a lead's children | `message_children` / `mx worker children --depth N` |
| Report from inside a worker | `mx worker submit-result --summary "..."` |
| Return to the orchestrator | `mx back` |

`mx worker spawn --help` and `mx worker --help` print the exact options; consult
them instead of reconstructing behavior from the source tree.

For the longer checklist — delegation quality, failure recovery and anti-patterns
— read `references/supervision-checklist.md` (relative to this skill directory).
