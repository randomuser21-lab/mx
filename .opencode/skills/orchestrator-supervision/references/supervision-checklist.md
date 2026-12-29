# Orchestrator supervision checklist

The deeper companion to `SKILL.md`. Read it when planning a team, a wave or a
multilevel worker tree. The rules come from the orchestrator–worker pattern: a
lead holds the high-level plan and delegates independent slices to workers that
run in parallel and return summaries. The lead synthesizes; it does not inherit
every worker's context.

## Before the first spawn

- [ ] Is the outcome phrased as a verifiable result, not an activity? ("Make the
      auth tests pass and report the failing cases" beats "look at auth".)
- [ ] Could this be a built-in subagent instead? If the result is needed inline
      within this turn and needs no independent context, keep it inline.
- [ ] Does the task need one concern only? Split otherwise.
- [ ] Which files/directory may it touch? Give it a separate worktree if two
      workers might edit the same file.
- [ ] Which harness fits the difficulty? Reserve the strongest one for planning
      and hard implementation; use a cheaper one for triage and summaries.
- [ ] Which directory and harness does it need, and no more?
- [ ] If several workers share a goal, is the objective document written already?

## Delegation quality

- A brief names: outcome, scope, constraints, how to report, and what "done"
      means. It does not paste the whole repository into the task string.
- Prefer two or three lead workers over a flat fan-out of eight. Leads can spawn
      their own children (up to `general.max_depth`, default 4). mx restricts
      nothing: a worker may do what its harness allows, whoever spawned it.
- Start a wave with `mx worker spawn-team` when the members are known up front: validation
      is all-or-nothing before any session is created. A `failed` entry is safe to
      retry on its own.
- Broadcast with `mx worker broadcast` when every member must receive the same
      correction; the caller and its ancestors are never targets.

## While workers run

- `mx worker wait` with names or an `objective` / `parent` selector is the only
      blocking primitive. Run it as a background job (a shell `&` or your
      harness's background mode) so the agent loop stays free. It returns as
      soon as one selected worker is finished; read that result, then wait
      again with `--pending` for the rest. A scoped wait ignores the idle-settle rule because a
      silent worker in a wave is usually still thinking.
- Read results with `mx worker inbox`; the cursor is per reader
      and at-least-once, so a crash between delivery and commit replays a line
      instead of losing it. `mx worker messages` does the same for messages you sent.
- `mx worker send` is a live correction. It also reopens a worker that is `done`,
      `error` or `paused`: it reads `running` again and owes you a new result.
      `mx worker broadcast` reopens nobody. Send early rather than waiting for a
      full timeout.
- Check the dashboard tree (`mx worker list --json`) for unexpected depth or
      duplicate roles; kill a redundant worker with `mx worker kill NAME`.
- A worker that needs to stop and wait for a human reports `waiting` or a blocked
      result, not `done`.

## Collecting and reporting

- A result line (`mx worker submit-result`) carries `ok`, `status`, `summary`,
      `files` and `blocked`. A status alone is not a result.
- Verify the named files before relaying the claim. A worker's summary is a
      report, not proof.
- Synthesize a single answer for the human: what changed, what was verified, what
      is still blocked, and which workers produced it.
- Keep `mx back` for returning to the orchestrator session after inspecting a
      worker with `mx worker open`.
- Clean up after reading the result: `mx worker kill NAME --forget` closes the
      session and deletes the record; `mx worker prune --done --yes` does it
      for a batch. The orchestrator that spawned a worker owns this cleanup.

## Failure recovery

- `mx worker spawn-team` partial failure: retry only `failed` members; do not respawn the
      whole team.
- Stuck or wrong-direction worker: `mx worker send` first, `mx worker restart`
      second, `mx worker kill NAME` last.
- The harness's sandbox refused an operation: the worker reports it through
      `mx worker submit-result --fail`. The rights come from the harness and its
      `args` in the config, not from the parent: ask the human to change them.
- Broken harness, missing capability or confusing tool: run `mx feedback report`
      with the task, files, exact error and attempts.

## Anti-patterns

- Polling `mx worker list` in a loop instead of waiting.
- Running `mx worker wait` in the foreground, blocking the agent loop.
- Leaving finished workers alive: kill and forget them once their results are read.
- One worker with six unrelated responsibilities.
- A flat swarm of 20 workers when three leads would do.
- Rewriting the objective after the team has started.
- Trusting `done` without reading the result or checking the files.
- Running an entire feature inline "just this once" while workers idle.
- Watching for mistakes silently instead of messaging the worker immediately.
