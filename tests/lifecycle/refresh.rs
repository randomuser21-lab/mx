use crate::common::*;
use crate::helpers::{
    tst02_add_general_config, tst02_disk_status, tst02_listed_status, tst02_listed_statuses,
    tst02_set_disk_status,
};
use std::fs;

/// A wedged harness keeps its pane alive and its status `running`, so `wait`
/// blocked on it forever. The pane's last output is the only thing that tells
/// the two apart: past the threshold the `--json` line reads `stalled`, and a
/// tail that names a cause reads `error` without touching `status`.
#[test]
fn a_wedged_worker_is_stalled_in_list_json() {
    let p = Project::new("wedged");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "wedged", "--task", "x"]);
    assert!(ok, "{err}");
    let old = (epoch_secs() - 600).to_string();
    // MX_FAKE_CMD is what the fake tmux reports in the liveness snapshot's
    // command column; without it the column is always the default and the
    // "command not found" diagnosis below would quote the wrong binary.
    let (ok, json, err) = p.run_env(
        &["worker", "list", "--json"],
        &[
            ("MX_FAKE_ACTIVITY", &old),
            ("MX_FAKE_CMD", "definitely-not-installed-mx"),
        ],
    );
    assert!(ok, "{err}");
    assert!(json.contains("\"health\":\"stalled\""), "{json}");
    assert!(json.contains("\"last_output_secs\":"), "{json}");
    // Still running: liveness never rewrites the status.
    assert!(json.contains("\"status\":\"running\""), "{json}");

    // The same worker with tmux reporting a current stamp is healthy.
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"health\":\"ok\""), "{json}");

    // A quiet pane whose tail says the harness binary is missing is an error,
    // and the reason names the command the liveness snapshot reported.
    let (ok, out, err) = p.run_env(
        &["worker", "status", "wedged"],
        &[
            ("MX_FAKE_ACTIVITY", &old),
            ("MX_FAKE_CMD", "definitely-not-installed-mx"),
            (
                "MX_FAKE_PANE",
                "zsh:1: command not found: definitely-not-installed-mx",
            ),
        ],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("health error"), "{out}");
    assert!(out.contains("definitely-not-installed-mx"), "{out}");
}

/// `deepseek-v4.1-flash-1017` is the case that was reported three times: the
/// provider answers 404 on every request, the pane stays alive, and `list`
/// said `running` with nothing to explain it.
#[test]
fn a_404_tail_is_an_error_without_relabelling_the_worker() {
    let p = Project::new("wedged-404");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "p2-codex", "--task", "x"]);
    assert!(ok, "{err}");
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}} \
                url: http://127.0.0.1:10100/v1/responses";
    let (ok, json, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(ok, "{err}");
    assert!(json.contains("\"health\":\"error\""), "{json}");
    assert!(json.contains("\"status\":\"running\""), "{json}");
    assert!(json.contains("\"last_output_secs\":"), "{json}");

    // The JSON line carries the health word but not the reason; `worker
    // status` is the surface that prints it, and it must name the model the
    // provider rejected so the user knows what to fix.
    let (ok, out, err) = p.run_env(
        &["worker", "status", "p2-codex"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("health error"), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
}

/// A `running` worker whose pane has been quiet past
/// `general.idle_timeout_secs` is surfaced as `waiting` by `list`, without the
/// persisted status changing: the on-disk record still says `running`.
#[test]
fn idle_timeout_surfaces_a_stuck_worker_as_waiting() {
    let p = Project::new("idle");
    write_config(&p.dir);
    // Turn the idle check on with a 1 s threshold.
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", "[general]\nidle_timeout_secs = 1\n", 1);
    fs::write(state_dir(&p.dir).join("config.toml"), cfg).unwrap();
    let (ok, _, err) = p.run(&["spawn", "--name", "stuck", "--task", "x"]);
    assert!(ok, "{err}");

    // A worker whose pane just wrote is not idle, even with the check on. The
    // stamp is put slightly in the *future* rather than at "now": pinning it to
    // now still raced the 1 s threshold against the subprocess spawn under load
    // (observed once in a full-suite run), while a future stamp cannot age out
    // at all. mx reads "no activity since T" as a saturating subtraction, so a
    // clock a few seconds ahead is simply not idle.
    let fresh = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 30)
        .to_string();
    let (_, out, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_ACTIVITY", &fresh)],
    );
    assert!(out.contains("\"idle\":false"), "{out} {err}");

    // Re-run with the pane reporting activity from the distant past, so the
    // activity clock is well past the 1 s threshold.
    let old = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 10_000)
        .to_string();
    let (_, json, err) = p.run_env(&["worker", "list", "--json"], &[("MX_FAKE_ACTIVITY", &old)]);
    assert!(json.contains("\"idle\":true"), "{json} {err}");
    assert!(
        json.contains("\"status\":\"waiting\""),
        "derived waiting missing: {json}"
    );
    // The persisted record is untouched: still running on disk. The file name
    // is a slug plus a hash, so read the single record in the directory.
    let workers = state_dir(&p.dir).join("workers");
    let record = fs::read_to_string(
        fs::read_dir(&workers)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|path| path.extension().is_some_and(|e| e == "json"))
            .expect("a worker record"),
    )
    .unwrap();
    assert!(record.contains("\"status\": \"running\""), "{record}");
}

/// `maybe_retry_turn_failure` is the state machine that ends a provider-down
/// loop: a live worker whose pane keeps printing `turn failed` must, once its
/// retry budget is spent, be persisted as `status = "error"` and leave an
/// abandon line in `mx log`. A regression in the gate or the `registry::update`
/// save would leave the worker `running` forever — the exact bug this fixes.
///
/// `turn_retry_max = 0` disables the retry, so the first sighting is already
/// exhausted. `wait` drives the transition; `list` looks once and reads no busy
/// pane, so it changes nothing.
#[test]
fn a_turn_failure_loop_ends_in_error_status_and_a_log_line() {
    let p = Project::new("turn-retry");
    write_config(&p.dir);
    // Spend the whole retry budget on the first sighting.
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", "[general]\nturn_retry_max = 0\n", 1);
    fs::write(state_dir(&p.dir).join("config.toml"), cfg).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "wedged", "--task", "x"]);
    assert!(ok, "{err}");

    // The pane keeps printing the provider-down signature the harness retries.
    let failed = [("MX_FAKE_PANE", "turn failed: 503 all providers failed")];
    let captures = p.logged().matches("capture-pane").count();
    let (ok, json, err) = p.run_env(&["worker", "list", "--json"], &failed);
    assert!(ok, "{err}");
    assert!(json.contains("\"status\":\"running\""), "{json}");
    assert_eq!(p.logged().matches("capture-pane").count(), captures);
    let (ok, out, err) = p.run_env(&["worker", "wait", "wedged", "--timeout", "4"], &failed);
    assert!(ok, "{err}");
    assert!(out.contains("finished: wedged."), "{out}");
    assert!(
        out.contains("errors: wedged (provider turn failed"),
        "{out}"
    );
    assert_eq!(tst02_disk_status(&p, "wedged"), "error");

    // The abandon line reached the project log, naming the worker and the cause.
    let (ok, out, err) = p.run(&["log"]);
    assert!(ok, "{err}");
    assert!(out.contains("wedged turn failed"), "{out}");
    assert!(out.contains("giving up after"), "{out}");

    // A clean pane leaves a fresh worker running: the transition is the
    // failure, not the refresh pass.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "healthy", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let healthy = json.split("\"name\":\"healthy\"").nth(1).unwrap();
    assert!(healthy.contains("\"status\":\"running\""), "{healthy}");
}

/// TST-02b — a dead pane in the sweep reads `exited`, from both live
/// sources (`running`, `waiting`): SPEC-01 Refresh column, refresh.rs:121-124.
/// `MX_FAKE_PANE_DEAD` is honoured by the fake's `-a` sweep since TST-01
/// (`dead_val` on the `pane_current_command` branch), so the sweep sees both
/// sessions present but dead: the `!pane_live` arm, not absent-session.
#[test]
fn tst02_refresh_dead_pane_in_sweep_reads_exited() {
    let p = Project::new("tst02-refresh-deadpane");
    write_config(&p.dir);
    spawn_one(&p, "deadpane");
    spawn_one(&p, "deadwait");
    let (ok, _, err) = p.run(&["worker", "status", "deadwait", "waiting"]);
    assert!(ok, "{err}");
    // Precondition: both sessions exist, so the sweep sees them present
    // but dead — the `!pane_live` arm, not the absent-session arm. Written
    // as a fixture instead of read back from the legacy `sessions` file:
    // that file only exists when some earlier call in this process used
    // the default tmux server, which a no-tty runner never does.
    p.set_fake_sessions("mx-deadpane\nmx-deadwait\n");
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-deadpane"), "{sessions}");
    assert!(sessions.contains("mx-deadwait"), "{sessions}");

    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, json, err) = p.run_env(&["worker", "list", "--json"], &dead);
    assert!(ok, "{err}");
    assert_eq!(tst02_listed_status(&json, "deadpane"), "exited", "{json}");
    assert_eq!(tst02_listed_status(&json, "deadwait"), "exited", "{json}");
}

/// TST-02b — a persisted `exited` record whose pane is alive reads
/// `waiting` (refresh.rs:125-127, SPEC-01 Refresh `exited → waiting`).
/// `exited` is synthetic and never persisted by mx itself, so it is
/// hand-edited onto the disk record (`record_io` accepts any status string).
/// GREEN today.
#[test]
fn tst02_refresh_exited_record_with_live_pane_reads_waiting() {
    let p = Project::new("tst02-refresh-exited-live");
    write_config(&p.dir);
    spawn_one(&p, "revived");
    tst02_set_disk_status(&p, "revived", "exited");
    assert_eq!(tst02_disk_status(&p, "revived"), "exited");

    assert_eq!(
        tst02_listed_statuses(&p, &["revived"]),
        ["waiting".to_string()]
    );
    // Refresh mutates only the in-memory snapshot: the disk record still
    // carries the hand-edited `exited` after the pass.
    assert_eq!(tst02_disk_status(&p, "revived"), "exited");
}

/// TST-02b — every terminal status survives an absent session unchanged
/// under refresh: done/error/paused/denied/killed stay as persisted
/// (refresh.rs judges `exited` by `can_transition(Refresh)`; terminal
/// rows get the identity cell only). `restart.rs:240-248` restore skipping them is
/// already pinned elsewhere; the refresh cell was not. GREEN today.
/// A `running` control proves the pass ran: absent session ⇒ `exited`.
#[test]
fn tst02_refresh_terminal_statuses_survive_an_absent_session() {
    let p = Project::new("tst02-refresh-terminals");
    write_config(&p.dir);
    let cases = [
        ("gone-done", "done"),
        ("gone-error", "error"),
        ("gone-paused", "paused"),
        ("gone-denied", "denied"),
        ("gone-killed", "killed"),
        ("gone-running", "running"),
    ];
    for (name, status) in cases {
        write_record(
            &p.dir,
            &format!("{name}.json"),
            name,
            &format!("mx-{name}"),
            "claude",
            status,
            "x",
            "",
        );
    }
    // No session survives the reboot: the fake state file is empty, so
    // every record takes the absent-session arm of the sweep.
    fs::write(p.dir.join("sessions"), "").unwrap();

    let listed = tst02_listed_statuses(
        &p,
        &[
            "gone-done",
            "gone-error",
            "gone-paused",
            "gone-denied",
            "gone-killed",
            "gone-running",
        ],
    );
    assert_eq!(
        listed,
        [
            "done".to_string(),
            "error".to_string(),
            "paused".to_string(),
            "denied".to_string(),
            "killed".to_string(),
            "exited".to_string(),
        ]
    );
}

/// SPEC-01 §4 (Refresh) — synthesis to `exited` is judged by
/// `can_transition(Refresh)` in both pane arms (session absent and pane
/// present-but-dead): only `running|waiting` become `exited`; `pending`
/// (approve/deny/sweep only) and an unknown hand-edited status stay
/// intact. The `running` control proves each pass ran. RED before on
/// the unknown rows (the old `!is_terminal_status` guard turned any
/// non-terminal, unknown included, into `exited`); the `pending` rows
/// pin a cell the old explicit guard already happened to cover.
#[test]
fn spec01_refresh_absent_and_dead_pane_refuse_pending_and_unknown_exited() {
    let p = Project::new("spec01-refresh-exited");
    write_config(&p.dir);
    for (name, status) in [
        ("ref-pend", "pending"),
        ("ref-bogus", "bogus"),
        ("ref-run", "running"),
    ] {
        write_record(
            &p.dir,
            &format!("{name}.json"),
            name,
            &format!("mx-{name}"),
            "claude",
            status,
            "x",
            "",
        );
    }
    // Absent-session arm: no session survives on the legacy server.
    fs::write(p.dir.join("sessions"), "").unwrap();
    assert_eq!(
        tst02_listed_statuses(&p, &["ref-pend", "ref-bogus", "ref-run"]),
        [
            "pending".to_string(),
            "bogus".to_string(),
            "exited".to_string(),
        ]
    );

    // Dead-pane arm: sessions present in the sweep, every pane dead.
    p.set_fake_sessions("mx-ref-pend\nmx-ref-bogus\nmx-ref-run\n");
    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, json, err) = p.run_env(&["worker", "list", "--json"], &dead);
    assert!(ok, "{err}");
    assert_eq!(tst02_listed_status(&json, "ref-pend"), "pending", "{json}");
    assert_eq!(tst02_listed_status(&json, "ref-bogus"), "bogus", "{json}");
    assert_eq!(tst02_listed_status(&json, "ref-run"), "exited", "{json}");
    // Refresh synthesis is in-memory only: the refused rows are intact
    // on disk too.
    assert_eq!(tst02_disk_status(&p, "ref-pend"), "pending");
    assert_eq!(tst02_disk_status(&p, "ref-bogus"), "bogus");
}

/// SPEC-01 §4 (Refresh) — the bounded turn-failure write to `error` is
/// judged by `can_transition(Refresh)` on the record re-read under the
/// lock in `registry::update`, never on the snapshot: `pending` and an
/// unknown status keep their status intact on disk and in the listing,
/// while a `running` control still becomes `error`. The abandon log
/// lines are preserved for the refused writes too (only the status
/// write is refused). RED before (the old `!is_terminal_status` guard
/// admitted both `pending -> error` and unknown -> `error`); the
/// running control is the pre-existing turn-failure behaviour, pinned
/// again here as the legitimate cell. The pending/unknown records sit
/// on a live fake session (hand-edited status), the only way the
/// diagnose write is reachable at all - a real `pending` has no pane.
#[test]
fn spec01_refresh_turn_failure_refuses_pending_and_unknown_error() {
    let p = Project::new("spec01-refresh-turnerror");
    write_config(&p.dir);
    tst02_add_general_config(&p, "turn_retry_max = 0");
    spawn_one(&p, "pendturn");
    spawn_one(&p, "bogusturn");
    spawn_one(&p, "runturn");
    tst02_set_disk_status(&p, "pendturn", "pending");
    tst02_set_disk_status(&p, "bogusturn", "bogus");

    let failed = [("MX_FAKE_PANE", "turn failed: 503 all providers failed")];
    let wait = ["worker", "wait", "--parent", "", "--timeout", "4"];
    let (ok, out, err) = p.run_env(&wait, &failed);
    assert!(ok, "{err}");
    assert!(out.contains("pendturn=pending"), "{out}");
    assert!(out.contains("bogusturn=bogus"), "{out}");
    assert!(out.contains("runturn (error)=error"), "{out}");
    assert_eq!(tst02_disk_status(&p, "pendturn"), "pending");
    assert_eq!(tst02_disk_status(&p, "bogusturn"), "bogus");
    assert_eq!(tst02_disk_status(&p, "runturn"), "error");

    let (ok, out, err) = p.run(&["log"]);
    assert!(ok, "{err}");
    assert!(out.contains("pendturn turn failed"), "{out}");
    assert!(out.contains("bogusturn turn failed"), "{out}");
    assert!(out.contains("runturn turn failed"), "{out}");
}
