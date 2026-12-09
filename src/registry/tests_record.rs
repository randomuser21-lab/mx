use super::tests::sample;
use super::*;
use crate::util::TempRoot;
use std::path::PathBuf;

#[test]
fn nested_locks_are_reentrant_on_one_thread() {
    let root = TempRoot::new("reglock");
    std::fs::create_dir_all(&root).unwrap();
    let outer = lock(&root).unwrap();
    // `save` takes the lock itself; it must not deadlock under `outer`.
    let worker = Worker {
        name: "locked".into(),
        harness: "omp".into(),
        task: "".into(),
        dir: root.to_path_buf().into(),
        session: "mx-locked".into(),
        created: 1,
        updated: 1,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    save(&root, &worker).unwrap();
    drop(outer);
    // The outer guard still owns the file: a fresh acquisition in this
    // thread remains reentrant and must succeed immediately.
    let again = lock(&root).unwrap();
    drop(again);
}

/// A forgotten record must not survive under a second, non-canonical file
/// name. The content scan that removes such a copy used to be skipped for
/// any file visited before the canonical one (`direct_exists` was still
/// true), so a renamed copy could outlive `kill --forget` and the record
/// would reappear on the next listing.
#[test]
fn forget_removes_a_renamed_copy_alongside_the_canonical_record() {
    let root = TempRoot::new("regcopy");
    ensure_state(&root).unwrap();
    let worker = sample("copy target", 1);
    save(&root, &worker).unwrap();
    // A second file holding the same record under a non-canonical name.
    // Created after the canonical so a directory that returns entries in
    // creation order visits the copy first, the shape the bug needed.
    std::fs::write(
        workers_dir(&root).join("renamed-copy.json"),
        to_json(&worker),
    )
    .unwrap();

    remove(&root, "copy target").unwrap();

    assert!(
        find(&root, "copy target").unwrap().is_none(),
        "the record must be gone, not resurrected from a renamed copy"
    );
    assert!(list(&root).unwrap().is_empty());
    for entry in std::fs::read_dir(workers_dir(&root)).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        assert!(
            read_worker(&path)
                .map_or(true, |w| &*w.name != "copy target"),
            "a copy of the forgotten record survived at {}",
            path.display()
        );
    }
}

#[test]
fn a_status_channel_is_merged_without_touching_the_policy() {
    let root = TempRoot::new("status");
    ensure_state(&root).unwrap();
    let worker = Worker {
        name: "sandboxed".into(),
        harness: "claude".into(),
        task: "x".into(),
        dir: PathBuf::from("/tmp").into(),
        session: "mx-sandboxed".into(),
        created: 1,
        updated: 1,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        mx_tools: Some(vec!["message_parent".into()]),
        model: "".into(),
        objective: "".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    save(&root, &worker).unwrap();
    write_status_channel(&root, "sandboxed", "done").unwrap();
    let mut workers = list(&root).unwrap();
    merge_status_channels_into(&root, &mut workers, true);
    let merged = find(&root, "sandboxed").unwrap().unwrap();
    assert_eq!(merged.status, "done".into());
    // The channel carries a status only: the policy in the record is not
    // something the worker can rewrite.
    assert_eq!(merged.mx_tools, Some(vec!["message_parent".into()]));
    assert!(!status_channel(&root, "sandboxed").exists());
}

#[test]
fn merge_status_channels_into_applies_a_channel_once() {
    let root = TempRoot::new("statusmerge");
    ensure_state(&root).unwrap();
    let make = |name: &str| Worker {
        name: name.into(),
        harness: "claude".into(),
        task: "x".into(),
        dir: PathBuf::from("/tmp").into(),
        session: format!("mx-{name}").into(),
        created: 1,
        updated: 1,
        status: "waiting".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    save(&root, &make("alpha")).unwrap();
    save(&root, &make("beta")).unwrap();
    write_status_channel(&root, "alpha", "done").unwrap();
    let mut workers = list(&root).unwrap();
    assert_eq!(merge_status_channels_into(&root, &mut workers, true), 1);
    assert_eq!(find(&root, "alpha").unwrap().unwrap().status, "done".into());
    assert_eq!(
        find(&root, "beta").unwrap().unwrap().status,
        "waiting".into()
    );
    assert!(!status_channel(&root, "alpha").exists());
    // The channel was consumed: a second pass over a fresh listing is a
    // no-op, so a report is never applied twice.
    let mut again = list(&root).unwrap();
    assert_eq!(merge_status_channels_into(&root, &mut again, true), 0);
}

#[test]
fn saves_from_two_threads_do_not_lose_records() {
    let root = TempRoot::new("regthread");
    std::fs::create_dir_all(&root).unwrap();
    let make = |n: usize| Worker {
        name: format!("w{n}").into(),
        harness: "omp".into(),
        task: "".into(),
        dir: root.to_path_buf().into(),
        session: format!("mx-w{n}").into(),
        created: 1,
        updated: 1,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    std::thread::scope(|scope| {
        for t in 0..4 {
            let root = &root;
            scope.spawn(move || {
                for i in 0..10 {
                    save(root, &make(t * 10 + i)).unwrap();
                }
            });
        }
    });
    assert_eq!(list(&root).unwrap().len(), 40);
}

#[test]
fn update_rereads_under_lock_and_never_resurrects() {
    let root = TempRoot::new("regupdate");
    ensure_state(&root).unwrap();
    let make = |status: &str| Worker {
        name: "w".into(),
        harness: "omp".into(),
        task: "t".into(),
        dir: PathBuf::from("/tmp").into(),
        session: "mx-w".into(),
        created: 1,
        updated: 1,
        status: status.into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    // A stale snapshot (running) must not clobber a record a concurrent
    // writer already moved to a terminal state: the closure sees the live
    // status and declines.
    save(&root, &make("killed")).unwrap();
    let stale = make("running");
    let wrote = update(&root, &stale, |live| {
        if crate::worker::is_terminal_status(&live.status) {
            return false;
        }
        live.status = "error".into();
        true
    })
    .unwrap();
    assert!(wrote.is_none());
    assert_eq!(find(&root, "w").unwrap().unwrap().status, "killed".into());

    // A live, non-terminal record is mutated on the fresh copy and saved.
    save(&root, &make("running")).unwrap();
    let fresh = update(&root, &stale, |live| {
        live.status = "error".into();
        true
    })
    .unwrap()
    .unwrap();
    assert_eq!(fresh.status, "error".into());
    assert_eq!(find(&root, "w").unwrap().unwrap().status, "error".into());

    // A concurrent forget removes the record: update must not recreate it.
    remove(&root, "w").unwrap();
    let gone = update(&root, &stale, |live| {
        live.status = "error".into();
        true
    })
    .unwrap();
    assert!(gone.is_none());
    assert!(find(&root, "w").unwrap().is_none());

    // A respawn under the same name (different identity) is not ours to
    // write: update declines even though the name resolves.
    let mut respawned = make("running");
    respawned.created = 2;
    save(&root, &respawned).unwrap();
    let mismatched = update(&root, &stale, |live| {
        live.status = "error".into();
        true
    })
    .unwrap();
    assert!(mismatched.is_none());
    assert_eq!(find(&root, "w").unwrap().unwrap().status, "running".into());
}

#[test]
fn tree_order_puts_children_under_their_parent() {
    let make = |name: &str, parent: &str| Worker {
        name: name.into(),
        harness: "omp".into(),
        task: "".into(),
        dir: PathBuf::from("/tmp").into(),
        session: format!("mx-{name}").into(),
        created: 0,
        updated: 0,
        status: "running".into(),
        orchestrator: "main".into(),
        parent: parent.into(),
        depth: 0,
        socket: "".into(),
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    let agents = vec![
        make("lead", ""),
        make("other", ""),
        make("tests", "lead"),
        make("review", "tests"),
    ];
    let order = tree_order(&agents);
    let names: Vec<&str> = order.iter().map(|(i, _)| &*agents[*i].name).collect();
    assert_eq!(names, vec!["lead", "tests", "review", "other"]);
    assert_eq!(order[2].1, 2);
}
/// Text bytes a record owns outside the struct itself.
fn record_text(worker: &Worker) -> usize {
    let field = |text: &str| text.len();
    field(&worker.name)
        + field(&worker.harness)
        + field(&worker.task)
        + field(&worker.session)
        + field(&worker.status)
        + field(&worker.orchestrator)
        + field(&worker.parent)
        + field(&worker.socket)
        + field(&worker.objective)
        + worker.dir.as_os_str().len()
}

/// The dashboard holds two worker lists between refreshes, so the size of
/// a record is paid twice. Boxed fields keep each one near 272 bytes
/// instead of the 360 a `String`/`PathBuf` record cost: 176 kB less to
/// keep at 2000 workers, and no `String` capacity to grow in place.
///
/// Liveness is the exception: `health` (24, a `String` payload for the
/// reason) and `last_output_secs` (16, `Option<u64>`) are presentation-only
/// but still live in the record, so the budget moves to 320. The bounded
/// turn-retry adds two more runtime-only scalars, `turn_failures` (`u32`)
/// and `turn_retry_at` (`Option<u64>`), which push a record to 336; the
/// budget moves to 344 to hold them. Boxing the liveness fields would mean
/// `Option<Box<Health>>` plus a second "unknown" state at every call site;
/// 64 bytes per record is 128 kB at the 2000-worker ceiling, the same order
/// as the boxing above saved. The 1 MiB record read limit is untouched.
#[test]
fn a_record_stays_within_its_size_budget() {
    let worker = sample("alpha", 1);
    let struct_bytes = std::mem::size_of::<Worker>();
    let text_bytes = record_text(&worker);
    eprintln!(
        "record: {struct_bytes} bytes of struct, {text_bytes} bytes of text"
    );
    assert!(
        struct_bytes <= 344,
        "a record grew to {struct_bytes} bytes of struct"
    );
    assert!(text_bytes < 64, "record text grew to {text_bytes} bytes");
}

/// A minimal on-disk record for the RG-01/RG-02 tests, with a distinct
/// incarnation identity per caller so the process-local preservation table
/// cannot leak between tests running in parallel.
fn raw_record(name: &str, created: u64, extra: &str) -> String {
    format!(
        "{{\"name\":\"{name}\",\"harness\":\"claude\",\"task\":\"x\",\"dir\":\"/tmp\",\
         \"session\":\"mx-{name}\",\"created\":{created},\"updated\":{created},\
         \"status\":\"running\",\"orchestrator\":\"\",\"parent\":\"\",\"depth\":0,\
         \"socket\":\"\",\"mx_tools\":null,\"objective\":\"\",\"model\":\"\"{extra}}}"
    )
}

fn write_raw_record(root: &std::path::Path, name: &str, text: &str) -> PathBuf {
    let path = workers_dir(root).join(format!("{}.json", file_stem(name)));
    std::fs::write(&path, text).unwrap();
    path
}

/// RG-01 downgrade round-trip: a legacy (version-less) record carrying an
/// unknown, potentially restrictive field is read, mutated, rewritten and
/// re-read — the unknown field must survive the rewrite, and the rewrite
/// must gain `version: 1` exactly once.
#[test]
fn unknown_fields_survive_a_downgrade_rewrite() {
    let root = TempRoot::new("regunknown");
    ensure_state(&root).unwrap();
    // No `version` key: a legacy v0 record, tolerated on read.
    let raw = raw_record(
        "rg01downgrade",
        424_242,
        ",\"future_deny\":[\"spawn_worker\"],\
         \"future_nested\":{\"n\":3,\"ok\":true,\"z\":null}",
    );
    let path = write_raw_record(&root, "rg01downgrade", &raw);

    let mut worker = find(&root, "rg01downgrade").unwrap().unwrap();
    worker.status = "done".into();
    save(&root, &worker).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("\"version\"").count(), 1, "{text}");
    let parsed = Json::parse(&text).unwrap();
    let obj = parsed.as_object().unwrap();
    let field = |key: &str| obj.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    assert_eq!(field("version").and_then(Json::as_u64), Some(1), "{text}");
    assert_eq!(field("status").and_then(Json::as_str), Some("done"), "{text}");
    assert_eq!(
        field("future_deny").map(Json::to_json),
        Some("[\"spawn_worker\"]".to_string()),
        "{text}"
    );
    assert_eq!(
        field("future_nested").map(Json::to_json),
        Some("{\"n\":3,\"ok\":true,\"z\":null}".to_string()),
        "{text}"
    );
    // The presentation view keeps its own documented key set: neither the
    // schema version nor preserved fields leak into `--json` lines.
    let line = to_json_line(&worker);
    assert!(!line.contains("future_deny"), "{line}");
    assert!(!line.contains("\"version\""), "{line}");
}

/// RG-01 on a newer-version record: `version: 2` with an unknown field is
/// not refused — it is rewritten as version 1 with the field preserved, and
/// never with a duplicated `version` key.
#[test]
fn a_future_version_record_is_downgraded_without_losing_unknown_fields() {
    let root = TempRoot::new("regfuture");
    ensure_state(&root).unwrap();
    let raw = raw_record("rg01future", 424_243, ",\"future_field\":\"keep-me\"")
        .replacen("{\"name\"", "{\"version\":2,\"name\"", 1);
    let path = write_raw_record(&root, "rg01future", &raw);

    let worker = read_worker(&path).unwrap();
    let text = to_json(&worker);
    assert_eq!(text.matches("\"version\"").count(), 1, "{text}");
    let parsed = Json::parse(&text).unwrap();
    let obj = parsed.as_object().unwrap();
    let field = |key: &str| obj.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    assert_eq!(field("version").and_then(Json::as_u64), Some(1), "{text}");
    assert_eq!(
        field("future_field").and_then(Json::as_str),
        Some("keep-me"),
        "{text}"
    );
}

/// RG-01: a repeated known key is discarded by the parser's first-wins rule,
/// not preserved as an "unknown" pair with the known key's name.
#[test]
fn duplicate_known_keys_are_not_preserved_as_unknown_fields() {
    let root = TempRoot::new("regdupkey");
    ensure_state(&root).unwrap();
    let raw = raw_record("rg01dup", 424_244, ",\"name\":\"second\",\"future_field\":1,\"fut\\u0022ure\":true");
    let path = write_raw_record(&root, "rg01dup", &raw);

    let worker = read_worker(&path).unwrap();
    assert_eq!(&*worker.name, "rg01dup");
    let text = to_json(&worker);
    assert_eq!(text.matches("\"name\"").count(), 1, "{text}");
    assert!(text.contains("\"future_field\": 1"), "{text}");
    // A key carrying an escaped quote round-trips escaped, not raw.
    assert!(text.contains(r#""fut\"ure": true"#), "{text}");
    let parsed = Json::parse(&text).unwrap();
    assert!(
        parsed.as_object().unwrap().iter().any(|(k, _)| k == "fut\"ure"),
        "{text}"
    );
}

/// RG-02: a record path that is (or has been swapped for) a symlink is
/// refused by the `O_NOFOLLOW` open, whether it points at a real record or
/// at an unbounded source.
#[test]
fn a_symlinked_record_is_refused_without_following_it() {
    let root = TempRoot::new("reglink");
    ensure_state(&root).unwrap();
    let real = write_raw_record(
        &root,
        "rg02real",
        &raw_record("rg02real", 424_245, ""),
    );
    let link = workers_dir(&root).join("evil.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(read_worker(&link).is_err());

    let zero = workers_dir(&root).join("zero.json");
    std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
    assert!(read_worker(&zero).is_err());
}

/// RG-02: the size bound is enforced on the opened descriptor, and a
/// non-regular file is refused — neither can hang the refresh pass.
#[test]
fn an_oversized_or_non_regular_record_is_refused() {
    let root = TempRoot::new("regbig");
    ensure_state(&root).unwrap();
    let big = workers_dir(&root).join("big.json");
    std::fs::write(&big, vec![b'x'; (1 << 20) + 1]).unwrap();
    let err = read_worker(&big).unwrap_err();
    assert!(err.contains("too large"), "{err}");

    let dir = workers_dir(&root).join("adir.json");
    std::fs::create_dir(&dir).unwrap();
    assert!(read_worker(&dir).is_err());
}
