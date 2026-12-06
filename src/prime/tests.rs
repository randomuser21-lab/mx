use std::collections::HashSet;
use std::path::PathBuf;

use crate::registry::Worker;
use crate::util::parse_rfc3339_secs;

use super::roster::{parse_catalog, parse_sessions};
use super::snapshot::SessionRow;
use super::*;
use crate::worker::Health;

fn row_json(id: &str, file: &str, cwd: &str, created: &str) -> String {
    format!(
        r#"{{"sessionId":"{id}","sessionFile":"{file}","activeSessionId":"active-{id}","cwd":"{cwd}","lifecycle":"live","activity":"idle","isStreaming":false,"attachedClients":0,"created":"{created}","workerPid":42,"firstMessage":"hello"}}"#
    )
}

fn worker(dir: &str, created: u64) -> Worker {
    Worker {
        name: "p".into(),
        harness: "prime".into(),
        task: "".into(),
        dir: PathBuf::from(dir).into(),
        session: "mx-p".into(),
        created,
        updated: created,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        prime_session_file: None,
        prime_session_id: None,
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}

#[test]
fn roster_parse_errors_are_single_line() {
    // The roster JSON comes from a subprocess and the parser names the
    // offending character verbatim, so a newline in that text would forge
    // an extra line in whatever surface prints the snapshot warning.
    let err = parse_sessions("{\"sessions\": \"\\u0\n\n\nx\"}").unwrap_err();
    assert!(!err.contains('\n'), "parse error kept a newline: {err:?}");
    assert!(!err.contains('\x1b'), "parse error kept an escape: {err:?}");
    assert!(err.contains("invalid unicode escape"), "{err:?}");
    let err = parse_catalog("{\"sessions\": \"\\u0\x1b]0;owned\x07\"}").unwrap_err();
    assert!(!err.contains('\n'), "parse error kept a newline: {err:?}");
    assert!(!err.contains('\x1b'), "parse error kept an escape: {err:?}");
    assert!(!err.contains('\x07'), "parse error kept a bell: {err:?}");
}

#[test]
fn parses_complete_rows_and_optional_fields() {
    let text = format!(
        r#"{{"sessions":[{},{{"sessionId":"s2","sessionFile":"/tmp/s2.jsonl"}},{{"sessionId":"missing-file"}}]}}"#,
        row_json(
            "s1",
            "/tmp/s1.jsonl",
            "/project",
            "2026-11-12T20:58:32.810Z"
        )
    );
    let rows = parse_sessions(&text).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].active_session_id.as_deref(), Some("active-s1"));
    assert_eq!(rows[0].created.as_deref(), Some("2026-11-12T20:58:32.810Z"));
    assert_eq!(rows[1].activity, "idle");
    assert!(rows[1].active_session_id.is_none());
    assert!(rows[1].created.is_none());
}

#[test]
fn rejects_invalid_json_and_missing_envelope() {
    assert!(parse_sessions("not json").is_err());
    assert!(parse_sessions(r#"{"other":[]}"#).is_err());
    assert!(parse_sessions(r#"{"sessions":{}}"#).is_err());
    assert!(parse_sessions("[]").unwrap().is_empty());
}

#[test]
fn converts_non_utc_offsets_in_timestamps() {
    let utc = parse_rfc3339_secs("2026-11-12T20:58:32.810Z").unwrap();
    // Same instant, written with an offset. The fraction sits before the
    // offset in RFC 3339, so stripping it first used to drop the offset.
    assert_eq!(
        parse_rfc3339_secs("2026-11-12T22:58:32.810+02:00").unwrap(),
        utc
    );
    assert_eq!(
        parse_rfc3339_secs("2026-11-12T15:58:32.810-05:00").unwrap(),
        utc
    );
    assert_eq!(
        parse_rfc3339_secs("2026-11-12T22:58:32+02:00").unwrap(),
        utc
    );
    // A malformed offset body is rejected rather than read as UTC.
    assert!(parse_rfc3339_secs("2026-11-12T20:58:32+xx").is_none());
    // Garbage with the right digit count must not be reinterpreted:
    // collecting digits from anywhere read `+aa11` as +11:00.
    assert!(parse_rfc3339_secs("2026-11-12T20:58:32+aa11").is_none());
    assert!(parse_rfc3339_secs("2026-11-12T20:58:32+02:0x").is_none());
    assert!(parse_rfc3339_secs("2026-11-12T20:58:32+02:00junk").is_none());
    assert!(parse_rfc3339_secs("2026-11-12T20:58:32+0260").is_none());
    // The three accepted shapes agree.
    let no_colon = parse_rfc3339_secs("2026-11-12T22:58:32+0200").unwrap();
    assert_eq!(no_colon, utc);
}

#[test]
fn resolves_durable_identity_but_not_an_active_id() {
    let text = format!(
        r#"{{"sessions":[{}]}}"#,
        row_json(
            "s1",
            "/tmp/s1.jsonl",
            "/project",
            "2026-11-12T20:58:32.810Z"
        )
    );
    let rows = parse_sessions(&text).unwrap();
    let snapshot = Snapshot::new(rows, None, true);
    let mut w = worker("/project", 1);
    w.prime_session_id = Some("s1".into());
    w.prime_session_file = Some(PathBuf::from("/tmp/s1.jsonl").into());
    assert_eq!(snapshot.active_session_id(&w), Some("active-s1"));
    w.prime_session_id = Some("active-s1".into());
    w.prime_session_file = None;
    assert!(snapshot.row_for(&w).is_none());
}

#[test]
fn discovery_is_ambiguous_rather_than_guessing() {
    let created = "2026-11-12T20:58:32.000Z";
    let text = format!(
        r#"{{"sessions":[{},{}]}}"#,
        row_json("s1", "/tmp/s1.jsonl", "/project", created),
        row_json("s2", "/tmp/s2.jsonl", "/project", created)
    );
    let rows = parse_sessions(&text).unwrap();
    let snapshot = Snapshot::new(rows, None, true);
    let w = worker("/project", parse_rfc3339_secs(created).unwrap());
    assert_eq!(
        snapshot.discover(&w, w.updated, &HashSet::new()),
        Discovery::Ambiguous
    );
    let claimed: HashSet<String> = ["s1".to_string(), "/tmp/s1.jsonl".to_string()]
        .into_iter()
        .collect();
    assert_eq!(
        snapshot.discover(&w, w.updated, &claimed),
        Discovery::Found {
            session_id: "s2".into(),
            session_file: PathBuf::from("/tmp/s2.jsonl")
        }
    );
    let empty = Snapshot::default();
    assert_eq!(
        empty.discover(&w, w.updated, &HashSet::new()),
        Discovery::None
    );
}

#[test]
fn maps_daemon_activity_to_mx_statuses() {
    let live = |activity: &str, streaming: bool| SessionRow {
        session_id: "s".into(),
        session_file: PathBuf::from("/tmp/s"),
        active_session_id: Some("a".into()),
        lifecycle: "live".into(),
        activity: activity.into(),
        is_streaming: streaming,
        attached_clients: 0,
        created: None,
        resident: true,
        session_file_canon: PathBuf::from("/tmp/s"),
        cwd_canon: PathBuf::from("/p"),
    };
    assert_eq!(
        status_for_row(&live("working", false), false),
        PrimeStatus::Running
    );
    assert_eq!(
        status_for_row(&live("idle", true), false),
        PrimeStatus::Running
    );
    assert_eq!(
        status_for_row(&live("idle", false), false),
        PrimeStatus::Waiting
    );
    let mut archived = live("idle", false);
    archived.resident = false;
    archived.lifecycle = "archived".into();
    assert_eq!(status_for_row(&archived, true), PrimeStatus::Paused);
    let mut saved = live("idle", false);
    saved.resident = false;
    assert_eq!(status_for_row(&saved, false), PrimeStatus::Exited);
}
