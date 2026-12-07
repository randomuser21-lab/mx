//! A `tmux attach` wipes the alternate screen on the way out. Coming back must
//! repaint the whole Browse frame, not just the rows that changed while we were
//! in the worker pane. The frame diff is blind to a screen it did not clear.

mod common;

use std::fmt::Write as _;
use common::{mx, scrub_worker_env, shell_quote, Project};
use std::fs;
use std::process::Command;

#[test]
fn returning_from_a_worker_repaints_every_row() {
    let p = Project::new("dashboard-repaint");
    let names = ["alpha", "beta", "gamma", "delta", "epsilon"];
    fs::write(
        p.dir.join("sessions"),
        {
            let mut sessions = String::new();
            for n in names {
                let _ = writeln!(sessions, "mx-{n}");
            }
            sessions
        },
    )
    .unwrap();

    let workers = p.dir.join(".mx/workers");
    fs::create_dir_all(&workers).unwrap();
    for (i, name) in names.iter().enumerate() {
        fs::write(
            workers.join(format!("{name}-{i:016x}.json")),
            format!(
                r#"{{"name":"{name}","harness":"omp","task":"task for {name}","dir":"{}","session":"mx-{name}","created":0,"updated":0,"status":"running","orchestrator":"","parent":"","depth":0,"socket":"","objective":""}}"#,
                p.dir.display()
            ),
        )
        .unwrap();
        // An unread badge on every worker: opening the selected one clears
        // exactly its badge, so the stale frame differs in one row only.
        let outbox = p.dir.join("sandbox").join(name);
        fs::create_dir_all(&outbox).unwrap();
        fs::write(
            outbox.join("OUTBOX.jsonl"),
            "{\"kind\":\"message\"}\n{\"kind\":\"message\"}\n",
        )
        .unwrap();
    }

    let typescript = p.dir.join("typescript");
    let script = format!(
        "(sleep 2; printf '\\r'; sleep 2; printf 'q'; sleep 1) | script -qec 'stty rows 24 cols 80; {}' {} >/dev/null 2>&1",
        shell_quote(&mx().display().to_string()),
        shell_quote(&typescript.display().to_string())
    );
    let mut command = Command::new("sh");
    command
        .args(["-c", &script])
        .current_dir(&p.dir)
        .env(
            "PATH",
            format!(
                "{}:{}",
                p.dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("HOME", p.dir.join("test-home"))
        .env("MX_STATE_MODE", "local")
        .env("MX_STATE_HOME", p.dir.join("state-home"));
    scrub_worker_env(&mut command);
    let status = command.status().unwrap();
    assert!(status.success(), "the dashboard must exit cleanly on q");

    let output = fs::read_to_string(&typescript).unwrap();
    // enter_screen, resize, screen-change, then the resume after attach.
    let clears: Vec<&str> = output.split("\x1b[2J\x1b[H\x1b[0m").collect();
    assert!(
        clears.len() >= 4,
        "expected the attach resume to clear the screen, got {} clears",
        clears.len() - 1
    );
    let after = clears.last().unwrap();
    assert!(
        after.contains("mx") && after.contains("WORKERS"),
        "header missing after resume: {after:?}"
    );
    for name in names {
        assert!(after.contains(name), "row for {name} missing: {after:?}");
    }
    assert!(
        after.contains("j/k"),
        "key bar missing after resume: {after:?}"
    );
    assert!(
        after.matches(";1H").count() >= 20,
        "a complete 24-row frame must be repainted, got {} rows: {after:?}",
        after.matches(";1H").count()
    );
}
