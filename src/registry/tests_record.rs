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
        incarnation: "".into(),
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
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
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
fn a_status_channel_merge_leaves_the_rest_of_the_record_alone() {
    let root = TempRoot::new("status");
    ensure_state(&root).unwrap();
    let worker = Worker {
        incarnation: "".into(),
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
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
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
    // The channel carries a status only: the worker's own task is not
    // something it can rewrite.
    assert_eq!(&*merged.task, "x");
    assert!(!status_channel(&root, "sandboxed").exists());
}

#[test]
fn merge_status_channels_into_applies_a_channel_once() {
    let root = TempRoot::new("statusmerge");
    ensure_state(&root).unwrap();
    let make = |name: &str| Worker {
        incarnation: "".into(),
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
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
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
        incarnation: "".into(),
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
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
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
        incarnation: "".into(),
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
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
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
        if crate::registry::is_terminal_status(&live.status) {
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

/// LC-04: the conditional primitives must never clobber a record a
/// concurrent respawn created in the lock-drop gap. A rollback holding
/// the *old* snapshot (`created` 1, session `mx-cond`) after the name
/// was respawned (`created` 2, session `mx-cond-v2`) may neither
/// overwrite the new record (`save_if_absent` / `save_if_identity`)
/// nor delete it (`remove_if_identity`); the same calls against the
/// live incarnation still work.
#[test]
fn conditional_writes_never_clobber_a_respawned_record() {
    let root = TempRoot::new("regcond");
    ensure_state(&root).unwrap();
    let old = sample("cond", 1);
    assert!(save_if_absent(&root, &old).unwrap());
    // A second writer into the occupied slot is declined, not forced.
    assert!(!save_if_absent(&root, &old).unwrap());

    // The concurrent respawn: same name, new incarnation, written by a
    // blind save the way `spawn` writes its fresh record.
    let mut respawned = sample("cond", 2);
    respawned.created = 2;
    respawned.session = "mx-cond-v2".into();
    respawned.task = "respawned task".into();
    save(&root, &respawned).unwrap();

    // The stale rollback snapshot can neither overwrite nor delete it.
    let mut stale = old.clone();
    stale.status = "error".into();
    assert!(!save_if_identity(&root, &old, &stale).unwrap());
    assert!(!save_if_absent(&root, &old).unwrap());
    assert!(!remove_if_identity(&root, &old).unwrap());
    let live = find(&root, "cond").unwrap().unwrap();
    assert_eq!(&*live.task, "respawned task");
    assert_eq!(live.created, 2);
    assert_eq!(&*live.status, "running");

    // Against the live incarnation the primitives do write and remove:
    // identity is session + incarnation token (these legacy fixtures
    // carry no token, so their created+session fallback applies), so a
    // status-only change to the same incarnation is still ours.
    let mut replacement = respawned.clone();
    replacement.status = "done".into();
    assert!(save_if_identity(&root, &respawned, &replacement).unwrap());
    assert_eq!(
        &*find(&root, "cond").unwrap().unwrap().status,
        "done"
    );
    assert!(remove_if_identity(&root, &respawned).unwrap());
    assert!(find(&root, "cond").unwrap().is_none());
    // And once gone, every conditional write stays a no-op.
    assert!(!remove_if_identity(&root, &respawned).unwrap());
    assert!(!save_if_identity(&root, &respawned, &replacement).unwrap());
}

/// P3-A (a)+(b): two records with the same name, the same `created`
/// second and the same deterministic session, but different incarnation
/// tokens, are DISTINCT incarnations -- and every conditional write
/// holding the stale snapshot is refused against the successor.
#[test]
fn same_second_successor_is_distinct_and_stale_writes_are_refused() {
    let root = TempRoot::new("reg-incarnation");
    ensure_state(&root).unwrap();
    let mut first = sample("phoenix", 1);
    first.created = 42;
    first.incarnation = "a".repeat(32).into_boxed_str();
    save(&root, &first).unwrap();

    // The same-second successor: identical name, created and session,
    // distinguished only by its token. Written by a blind `save`, the
    // way `spawn` writes its fresh record.
    let mut successor = first.clone();
    successor.incarnation = "b".repeat(32).into_boxed_str();
    successor.task = "second incarnation".into();
    save(&root, &successor).unwrap();

    assert!(!first.same_incarnation(&successor));
    assert_ne!(first.incarnation_key(), successor.incarnation_key());
    // `created` stays in the identity too: a record rewritten under a
    // new creation stamp is a respawn even when the token text matches
    // (the shape `wait`'s respawn reporting has always relied on).
    let mut recreated = first.clone();
    recreated.created = 43;
    assert!(!first.same_incarnation(&recreated));
    assert!(first.same_incarnation(&first.clone()));

    // (b) A stale `update` from the predecessor snapshot is refused and
    // leaves the successor untouched.
    let refused = update(&root, &first, |live| {
        live.status = "error".into();
        true
    })
    .unwrap();
    assert!(refused.is_none(), "stale update landed on the successor");
    let mut stale = first.clone();
    stale.status = "error".into();
    assert!(!save_if_identity(&root, &first, &stale).unwrap());
    assert!(!remove_if_identity(&root, &first).unwrap());
    let live = find(&root, "phoenix").unwrap().unwrap();
    assert_eq!(&*live.task, "second incarnation");
    assert_eq!(&*live.status, "running");

    // The successor's own snapshot still writes normally.
    let updated = update(&root, &successor, |live| {
        live.status = "done".into();
        true
    })
    .unwrap();
    assert!(updated.is_some());
    assert_eq!(
        &*find(&root, "phoenix").unwrap().unwrap().status,
        "done"
    );
}

/// P3-A legacy: a record with no token (the on-disk shape every record
/// had before the token) keeps the historical `(created, session)`
/// identity, so it stays matchable -- and a tokened record is never
/// mistaken for it.
#[test]
fn legacy_records_without_a_token_keep_the_created_session_identity() {
    let root = TempRoot::new("reg-incarnation-legacy");
    ensure_state(&root).unwrap();
    let mut legacy = sample("old", 1);
    legacy.created = 7;
    assert!(legacy.incarnation.is_empty());
    save(&root, &legacy).unwrap();
    let loaded = find(&root, "old").unwrap().unwrap();
    assert!(loaded.incarnation.is_empty(), "legacy shape round-trips");
    assert!(loaded.same_incarnation(&legacy));

    let mut other_created = loaded.clone();
    other_created.created = 8;
    assert!(!loaded.same_incarnation(&other_created));

    let mut tokened = loaded.clone();
    tokened.incarnation = "c".repeat(32).into_boxed_str();
    assert!(!loaded.same_incarnation(&tokened), "mixed legacy/tokened pair");

    // A legacy snapshot still updates its own record: never refused.
    let updated = update(&root, &loaded, |live| {
        live.status = "done".into();
        true
    })
    .unwrap();
    assert!(updated.is_some());
}

/// Minted tokens are 16 random bytes hex-encoded, and successive mints
/// differ (the same-second case the token exists for).
#[test]
fn minted_incarnation_tokens_are_32_hex_and_distinct() {
    let a = new_incarnation_token();
    let b = new_incarnation_token();
    assert_eq!(a.len(), 32);
    assert!(a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_ne!(a, b);
}

#[test]
fn tree_order_puts_children_under_their_parent() {
    let make = |name: &str, parent: &str| Worker {
        incarnation: "".into(),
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
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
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
         \"socket\":\"\",\"objective\":\"\",\"model\":\"\"{extra}}}"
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

// ---------------------------------------------------------------------------
// TST-02a (Phase 1): branches of the `record_io.rs` scanner not covered by
// the RG-01/RG-02 tests above. These pin the behaviour of this branch as it
// stands, including where today's semantics are only a fallback a later
// hardening (RG-05) may replace. Production code is untouched by this task.

/// A complete, valid raw record whose `(name, created, session)` is the
/// incarnation identity the RG-01 preservation table keys on. Every case
/// below gets its own identity so parallel tests cannot leak preserved
/// unknown fields into one another.
fn t02_record(name: &str, created: u64) -> String {
    format!(
        "{{\"name\":\"{name}\",\"harness\":\"claude\",\"task\":\"x\",\"dir\":\"/tmp\",\
         \"session\":\"mx-{name}\",\"created\":{created},\"updated\":{created},\
         \"status\":\"running\",\"orchestrator\":\"\",\"parent\":\"\",\"depth\":0,\
         \"socket\":\"\",\"objective\":\"\",\"model\":\"\"}}"
    )
}

/// Append raw `extra` pairs (starting with a comma) before the closing brace.
fn t02_with_extra(base: &str, extra: &str) -> String {
    let stripped = base.strip_suffix('}').expect("a record ends in }");
    format!("{stripped}{extra}}}")
}

fn t02_scan(root: &std::path::Path, file: &str, text: &str) -> Result<Worker, String> {
    let path = workers_dir(root).join(file);
    std::fs::write(&path, text).unwrap();
    read_worker(&path)
}

fn t02_replaced(text: &str, from: &str, to: &str) -> String {
    let replaced = text.replacen(from, to, 1);
    assert_ne!(replaced, text, "pattern {from:?} must occur in {text}");
    replaced
}

fn t02_nested_array(depth: usize, inner: &str) -> String {
    format!("{}{inner}{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
fn truncated_record_json_is_rejected() {
    let root = TempRoot::new("t02trunc");
    ensure_state(&root).unwrap();
    let base = t02_record("t02truncvalid", 730_001);
    // Contrast: the untruncated record parses.
    assert!(t02_scan(&root, "ok.json", &base).is_ok());

    let no_close = base.strip_suffix('}').unwrap();
    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("open", "{".to_string()),
        ("half", base[..base.len() / 2].to_string()),
        ("noclose", no_close.to_string()),
        ("comma-eof", format!("{no_close},")),
        (
            "string-eof",
            "{\"name\":\"t02unterminated".to_string(),
        ),
        ("escape-eof", "{\"name\":\"t02bad\\".to_string()),
        (
            "array-eof",
            "{\"name\":\"t02array\",\"session\":\"mx-t02array\",\
             \"model\":[\"list_workers\""
                .to_string(),
        ),
    ];
    for (label, text) in &cases {
        let file = format!("{label}.json");
        let err = t02_scan(&root, &file, text).unwrap_err();
        // Naming the file is what makes this an assertion instead of a
        // tautology: `read_worker` prefixes every error with the record path,
        // so a rejection that lost its context fails here.
        assert!(err.contains(&file), "{label}: the error must name the record: {err}");
    }
    let err = t02_scan(&root, "noclose2.json", no_close).unwrap_err();
    assert!(
        err.contains("input ended") || err.contains("expected `,`"),
        "{err}"
    );
}

#[test]
fn trailing_input_after_the_record_is_rejected_but_whitespace_is_not() {
    let root = TempRoot::new("t02trail");
    ensure_state(&root).unwrap();
    let base = t02_record("t02trailvalid", 730_002);

    for (label, suffix) in [
        ("garbage", " garbage"),
        ("second", "{}"),
        ("word", " x"),
    ] {
        let err = t02_scan(&root, &format!("{label}.json"), &format!("{base}{suffix}"))
            .unwrap_err();
        assert!(err.contains("unexpected trailing input"), "{label}: {err}");
    }

    let worker = t02_scan(&root, "ws.json", &format!(" \n{base}\n\t ")).unwrap();
    assert_eq!(&*worker.name, "t02trailvalid");
}

#[test]
fn a_record_missing_its_name_or_a_session_is_rejected() {
    let root = TempRoot::new("t02missing");
    ensure_state(&root).unwrap();
    let base = t02_record("t02present", 730_003);

    let err = t02_scan(
        &root,
        "noname.json",
        &t02_replaced(&base, "\"name\":\"t02present\",", ""),
    )
    .unwrap_err();
    assert!(err.contains("missing name"), "{err}");

    let err = t02_scan(
        &root,
        "nosession.json",
        &t02_replaced(&base, "\"session\":\"mx-t02present\",", ""),
    )
    .unwrap_err();
    assert!(err.contains("missing session"), "{err}");

    // `name` is checked first, so an empty object reports the name.
    let err = t02_scan(&root, "emptyobj.json", "{}").unwrap_err();
    assert!(err.contains("missing name"), "{err}");
    let err = t02_scan(&root, "onlysession.json", "{\"session\":\"mx-only\"}").unwrap_err();
    assert!(err.contains("missing name"), "{err}");
    let err = t02_scan(&root, "onlyname.json", "{\"name\":\"t02only\"}").unwrap_err();
    assert!(err.contains("missing session"), "{err}");

    // Present-but-empty is not missing: the checks are `Option` checks,
    // with no non-empty requirement today.
    let empty_named = t02_replaced(
        &t02_replaced(&base, "\"name\":\"t02present\"", "\"name\":\"\""),
        "\"session\":\"mx-t02present\"",
        "\"session\":\"\"",
    );
    let worker = t02_scan(&root, "emptyvalues.json", &empty_named).unwrap();
    assert_eq!(&*worker.name, "");
    assert_eq!(&*worker.session, "");
}

/// The current defaults of a bare record. This pins today's lax reading
/// (RG-05's target); it is not a claim that a record with almost every
/// field absent *should* load.
#[test]
fn a_record_with_only_a_name_and_a_session_gets_the_current_defaults() {
    let root = TempRoot::new("t02bare");
    ensure_state(&root).unwrap();
    let before = crate::util::now_secs();
    let worker = t02_scan(
        &root,
        "bare.json",
        "{\"name\":\"t02bare\",\"session\":\"mx-t02bare\"}",
    )
    .unwrap();
    let after = crate::util::now_secs();
    assert_eq!(&*worker.harness, "claude");
    assert_eq!(&*worker.task, "");
    assert_eq!(&*worker.dir, std::path::Path::new("."));
    assert_eq!(&*worker.status, "waiting");
    assert_eq!(&*worker.orchestrator, "");
    assert_eq!(&*worker.parent, "");
    assert_eq!(worker.depth, 0);
    assert_eq!(&*worker.socket, "");
    assert_eq!(&*worker.objective, "");
    assert_eq!(&*worker.model, "");
    assert!(
        worker.created >= before.saturating_sub(2) && worker.created <= after + 2,
        "created {} must be the scanner's now, inside {before}..={after}",
        worker.created
    );
    assert_eq!(worker.updated, worker.created);
}

/// Duplicated keys: the first occurrence wins (`read_worker_text` match
/// guards), later ones are skipped after validation, known or unknown.
#[test]
fn duplicate_keys_keep_the_first_occurrence() {
    let root = TempRoot::new("t02dup");
    ensure_state(&root).unwrap();

    // String and numeric known keys.
    let base = t02_record("t02dupfirst", 730_101);
    let text = t02_with_extra(
        &base,
        ",\"name\":\"second\",\"session\":\"mx-second\",\"status\":\"done\",\
         \"harness\":\"omp\",\"created\":999,\"depth\":9",
    );
    let worker = t02_scan(&root, "first.json", text.as_str()).unwrap();
    assert_eq!(&*worker.name, "t02dupfirst");
    assert_eq!(&*worker.session, "mx-t02dupfirst");
    assert_eq!(&*worker.status, "running");
    assert_eq!(&*worker.harness, "claude");
    assert_eq!(worker.created, 730_101);
    assert_eq!(worker.updated, 730_101);
    assert_eq!(worker.depth, 0);

    // A duplicated known key is discarded whatever its (valid JSON) shape:
    // numbers, objects and arrays are skipped, not type-checked.
    let base = t02_record("t02duptype", 730_102);
    let text = t02_with_extra(
        &base,
        ",\"name\":123,\"status\":{\"bogus\":true},\"created\":\"nope\",\
         \"model\":\"none\",\"session\":[1,2]",
    );
    let worker = t02_scan(&root, "wrongtype.json", text.as_str()).unwrap();
    assert_eq!(&*worker.name, "t02duptype");
    assert_eq!(&*worker.status, "running");
    assert_eq!(worker.created, 730_102);
    assert_eq!(&*worker.session, "mx-t02duptype");

    // An unknown key's first occurrence is the one preserved (RG-01).
    let base = t02_record("t02dupunknown", 730_105);
    let text = t02_with_extra(&base, ",\"future_x\":\"first\",\"future_x\":\"second\"");
    let worker = t02_scan(&root, "unknown.json", text.as_str()).unwrap();
    let written = to_json(&worker);
    assert_eq!(written.matches("\"future_x\"").count(), 1, "{written}");
    assert!(written.contains("\"future_x\": \"first\""), "{written}");
    assert!(!written.contains("second"), "{written}");

    // A repeated `version` is discarded; the rewrite emits exactly one.
    let base = t02_record("t02dupversion", 730_106);
    let text = t02_with_extra(&base, ",\"version\":2,\"version\":99");
    let worker = t02_scan(&root, "version.json", text.as_str()).unwrap();
    let written = to_json(&worker);
    assert_eq!(written.matches("\"version\"").count(), 1, "{written}");
    assert!(written.contains("\"version\": 1"), "{written}");

    // But a malformed duplicate is still validated-and-rejected while
    // being skipped.
    let base = t02_record("t02dupbad", 730_107);
    let text = t02_with_extra(&base, ",\"name\":tru");
    assert!(t02_scan(&root, "bad.json", text.as_str()).is_err());
}

/// Nesting past the scanner cap (64) is rejected on every path that walks
/// a value: capturing a first unknown field (`value_json`), and skipping
/// a duplicate unknown or duplicate known one (`skip_value`).
#[test]
fn values_nested_past_the_scanner_limit_are_rejected() {
    let root = TempRoot::new("t02deep");
    ensure_state(&root).unwrap();

    // Moderate nesting under an unknown key parses and is preserved raw.
    let moderate = t02_nested_array(40, "1");
    let base = t02_record("t02deepok", 730_201);
    let text = t02_with_extra(&base, &format!(",\"future_deep\":{moderate}"));
    let worker = t02_scan(&root, "moderate.json", text.as_str()).unwrap();
    let written = to_json(&worker);
    assert!(
        written.contains(&format!("\"future_deep\": {moderate}")),
        "{written}"
    );

    // Boundary, counting the scalar at the bottom: 64 arrays parse, 65 do not.
    let at_limit = t02_nested_array(64, "1");
    let base = t02_record("t02deep64", 730_202);
    let text = t02_with_extra(&base, &format!(",\"future_deep\":{at_limit}"));
    assert!(t02_scan(&root, "atlimit.json", text.as_str()).is_ok());

    let past_limit = t02_nested_array(65, "1");
    let base = t02_record("t02deep65", 730_203);
    let text = t02_with_extra(&base, &format!(",\"future_deep\":{past_limit}"));
    let err = t02_scan(&root, "pastlimit.json", text.as_str()).unwrap_err();
    assert!(err.contains("nesting too deep"), "{err}");

    // Far past the cap, as arrays and as objects.
    let deep = t02_nested_array(80, "1");
    let base = t02_record("t02deep80", 730_204);
    let text = t02_with_extra(&base, &format!(",\"future_deep\":{deep}"));
    let err = t02_scan(&root, "deep80.json", text.as_str()).unwrap_err();
    assert!(err.contains("nesting too deep"), "{err}");

    let deep_obj = format!("{}1{}", "{\"a\":".repeat(80), "}".repeat(80));
    let base = t02_record("t02deepobj", 730_205);
    let text = t02_with_extra(&base, &format!(",\"future_deep\":{deep_obj}"));
    let err = t02_scan(&root, "deepobj.json", text.as_str()).unwrap_err();
    assert!(err.contains("nesting too deep"), "{err}");

    // The same cap on the skipping paths: a *duplicate* unknown key and a
    // duplicate known key are walked by `skip_value`, not captured.
    let base = t02_record("t02deepdupunknown", 730_206);
    let text = t02_with_extra(&base, &format!(",\"future_d\":1,\"future_d\":{deep}"));
    let err = t02_scan(&root, "dupunknown.json", text.as_str()).unwrap_err();
    assert!(err.contains("nesting too deep"), "{err}");

    let base = t02_record("t02deepdupknown", 730_207);
    let text = t02_with_extra(&base, &format!(",\"status\":{deep}"));
    let err = t02_scan(&root, "dupknown.json", text.as_str()).unwrap_err();
    assert!(err.contains("nesting too deep"), "{err}");
}

/// `created`/`updated`/`depth` go through `Scan::u64`, which yields `None`
/// for any valid JSON value that is not a `u64` (string, float, exponent,
/// negative, bool, null, array, object). The record then falls back
/// exactly as if the key were absent. This pins that current semantics;
/// RG-05 intends to revisit the silent `created` default.
#[test]
fn numeric_record_fields_with_wrong_types_fall_back_like_missing_values() {
    let root = TempRoot::new("t02num");
    ensure_state(&root).unwrap();
    let before = crate::util::now_secs();

    let bad_values = [
        "\"730999\"", "1.5", "1e3", "-7", "true", "null", "{\"x\":1}", "[1,2]",
    ];
    for (index, bad) in bad_values.iter().enumerate() {
        let created = 730_300 + index as u64;
        let name = format!("t02created{index}");
        let base = t02_record(&name, created);
        let text = t02_replaced(
            &base,
            &format!("\"created\":{created}"),
            &format!("\"created\":{bad}"),
        );
        let worker = t02_scan(&root, &format!("created{index}.json"), text.as_str()).unwrap();
        let after = crate::util::now_secs();
        assert!(
            worker.created >= before.saturating_sub(2) && worker.created <= after + 2,
            "created:{bad} must fall back to now, got {}",
            worker.created
        );
        assert_ne!(worker.created, 730_999, "a string created must not be parsed");
        assert_eq!(worker.updated, created, "a valid updated is untouched");
    }

    // The same fallback for `updated` lands on the (valid) `created`.
    for (index, bad) in bad_values.iter().enumerate() {
        let created = 730_350 + index as u64;
        let name = format!("t02updated{index}");
        let base = t02_record(&name, created);
        let text = t02_replaced(
            &base,
            &format!("\"updated\":{created}"),
            &format!("\"updated\":{bad}"),
        );
        let worker = t02_scan(&root, &format!("updated{index}.json"), text.as_str()).unwrap();
        assert_eq!(worker.created, created);
        assert_eq!(worker.updated, created, "updated:{bad} must fall back to created");
    }

    // And for `depth` it lands on 0.
    for (index, bad) in bad_values.iter().enumerate() {
        let name = format!("t02depth{index}");
        let base = t02_record(&name, 730_380 + index as u64);
        let text = t02_replaced(&base, "\"depth\":0", &format!("\"depth\":{bad}"));
        let worker = t02_scan(&root, &format!("depth{index}.json"), text.as_str()).unwrap();
        assert_eq!(worker.depth, 0, "depth:{bad} must fall back to 0");
    }

    // Contrast: a valid depth is kept, and `created: 0` is a real value,
    // not the missing-field fallback.
    let base = t02_record("t02depthok", 730_390);
    let worker = t02_scan(
        &root,
        "depthok.json",
        t02_replaced(&base, "\"depth\":0", "\"depth\":3").as_str(),
    )
    .unwrap();
    assert_eq!(worker.depth, 3);
    let worker = t02_scan(
        &root,
        "created0.json",
        t02_replaced(&base, "\"created\":730390", "\"created\":0").as_str(),
    )
    .unwrap();
    assert_eq!(worker.created, 0);

    // Because the fallback leaves the slot `None`, the duplicate guard
    // (`created.is_none()`) is still open: a later valid `created` fills
    // it. A valid first `created` keeps winning over a later bad one.
    let bad_first = t02_replaced(
        &t02_record("t02createddup", 730_391),
        "\"created\":730391",
        "\"created\":\"nope\"",
    );
    let text = t02_with_extra(&bad_first, ",\"created\":730392");
    let worker = t02_scan(&root, "createddup.json", text.as_str()).unwrap();
    assert_eq!(worker.created, 730_392);

    let base = t02_record("t02createddup2", 730_393);
    let text = t02_with_extra(&base, ",\"created\":\"nope\"");
    let worker = t02_scan(&root, "createddup2.json", text.as_str()).unwrap();
    assert_eq!(worker.created, 730_393);

    // An *invalid* JSON number is not a fallback: the scanner rejects it.
    let text = t02_replaced(&base, "\"created\":730393", "\"created\":01");
    let err = t02_scan(&root, "created01.json", text.as_str()).unwrap_err();
    assert!(err.contains("invalid number"), "{err}");
}

/// String fields are strict: anything but a JSON string is an error,
/// including a numeric `name` (the case that must never be coerced).
#[test]
fn string_record_fields_with_a_wrong_type_are_rejected() {
    let root = TempRoot::new("t02str");
    ensure_state(&root).unwrap();
    let name = "t02strvalid";
    let base = t02_record(name, 730_401);
    assert!(t02_scan(&root, "ok.json", &base).is_ok());

    let cases: Vec<(&str, String, String)> = vec![
        ("name-num", format!("\"name\":\"{name}\""), "\"name\":42".to_string()),
        ("name-null", format!("\"name\":\"{name}\""), "\"name\":null".to_string()),
        ("name-obj", format!("\"name\":\"{name}\""), "\"name\":{}".to_string()),
        ("harness-num", "\"harness\":\"claude\"".to_string(), "\"harness\":42".to_string()),
        ("task-bool", "\"task\":\"x\"".to_string(), "\"task\":true".to_string()),
        ("dir-num", "\"dir\":\"/tmp\"".to_string(), "\"dir\":42".to_string()),
        (
            "session-num",
            format!("\"session\":\"mx-{name}\""),
            "\"session\":42".to_string(),
        ),
        ("session-arr", format!("\"session\":\"mx-{name}\""), "\"session\":[]".to_string()),
        ("status-bool", "\"status\":\"running\"".to_string(), "\"status\":false".to_string()),
        (
            "orchestrator-num",
            "\"orchestrator\":\"\"".to_string(),
            "\"orchestrator\":42".to_string(),
        ),
        ("parent-obj", "\"parent\":\"\"".to_string(), "\"parent\":{\"x\":1}".to_string()),
        ("socket-num", "\"socket\":\"\"".to_string(), "\"socket\":42".to_string()),
        ("objective-arr", "\"objective\":\"\"".to_string(), "\"objective\":[1]".to_string()),
        ("model-num", "\"model\":\"\"".to_string(), "\"model\":42".to_string()),
    ];
    for (label, from, to) in &cases {
        let text = t02_replaced(&base, from, to);
        let err = t02_scan(&root, &format!("{label}.json"), text.as_str()).unwrap_err();
        assert!(err.contains("expected `\"`"), "{label}: {err}");
    }
}

/// RG-01 follow-up: `version` is tolerated in any shape (the reader asks
/// `Scan::u64` for it and discards the result) and is always rewritten as
/// a single `version: 1`, never preserved as an unknown field.
#[test]
fn a_version_field_of_any_shape_is_tolerated_and_rewritten_once_as_1() {
    let root = TempRoot::new("t02version");
    ensure_state(&root).unwrap();
    let shapes = ["2", "\"2\"", "2.5", "-1", "true", "null", "{\"future\":true}", "[2]"];
    for (index, shape) in shapes.iter().enumerate() {
        let name = format!("t02version{index}");
        let base = t02_record(&name, 730_701 + index as u64);
        let text = format!("{{\"version\":{shape},{}", &base[1..]);
        let worker = t02_scan(&root, &format!("version{index}.json"), text.as_str()).unwrap();
        assert_eq!(&*worker.name, name.as_str());
        let written = to_json(&worker);
        assert_eq!(written.matches("\"version\"").count(), 1, "{written}");
        assert!(written.contains("\"version\": 1"), "{written}");
    }

    // Absent (legacy v0) tolerated too, upgraded on rewrite.
    let base = t02_record("t02versionabsent", 730_720);
    let worker = t02_scan(&root, "absent.json", base.as_str()).unwrap();
    let written = to_json(&worker);
    assert_eq!(written.matches("\"version\"").count(), 1, "{written}");
}

// ---------------------------------------------------------------------------
// RG-04/RG-05/RG-06 (Phases 4): deterministic order, real-path writes,
// required identity fields, periodic temp sweep.

// ---- RG-04: deterministic (created, name, session) order ----

#[test]
fn tree_order_is_deterministic_for_a_shuffled_listing() {
    let make = |name: &str, created: u64, parent: &str| {
        let mut w = sample(name, 1);
        w.created = created;
        w.parent = parent.into();
        w
    };
    // Roots by (created,name,session): mid(1) < a-root(2) < b-root(2);
    // a-root's children by created: kid-a(3) < kid-z(5); kid-z's child last.
    let shuffled = vec![
        make("kid-z", 5, "a-root"),
        make("b-root", 2, ""),
        make("grandkid", 9, "kid-z"),
        make("mid", 1, ""),
        make("kid-a", 3, "a-root"),
        make("a-root", 2, ""),
    ];
    let order = tree_order(&shuffled);
    let names: Vec<&str> = order.iter().map(|(i, _)| &*shuffled[*i].name).collect();
    assert_eq!(
        names,
        vec!["mid", "a-root", "kid-a", "kid-z", "grandkid", "b-root"]
    );
    // The same records in a different input order yield the same names.
    let mut reversed = shuffled.clone();
    reversed.reverse();
    let again: Vec<&str> = tree_order(&reversed)
        .iter()
        .map(|(i, _)| &*reversed[*i].name)
        .collect();
    assert_eq!(again, names);
}

/// RG-04: a renamed/legacy record is rewritten at its real path. Saving
/// it must not fork a canonical copy beside the legacy file (the listing
/// would then carry both and resurrect the stale one).
#[test]
fn save_rewrites_a_renamed_record_at_its_real_path() {
    let root = TempRoot::new("rg04realpath");
    ensure_state(&root).unwrap();
    let dir = workers_dir(&root);
    let legacy = dir.join("old-copy.json");
    std::fs::write(&legacy, to_json(&sample("alpha", 1))).unwrap();

    let mut loaded = find(&root, "alpha").unwrap().unwrap();
    loaded.status = "done".into();
    loaded.task = "changed".into();
    save(&root, &loaded).unwrap();

    let canonical = dir.join(format!("{}.json", file_stem("alpha")));
    assert!(!canonical.exists(), "no canonical fork was created");
    let reread = read_worker(&legacy).unwrap();
    assert_eq!(&*reread.status, "done");
    assert_eq!(&*reread.task, "changed");
    assert_eq!(list(&root).unwrap().len(), 1, "one record, not a fork pair");
}

/// RG-04, second save: the directory index that resolves a record's real path
/// must never be created empty. It used to be, with a stamp taken after the
/// write, so the *second* save in a process trusted an index holding one name
/// and answered "no file" for every other one — writing the canonical path for
/// a record that lives under a legacy file and forking exactly the pair this
/// test's neighbour forbids.
#[test]
fn a_second_save_still_finds_a_legacy_record_instead_of_forking_it() {
    let root = TempRoot::new("rg04second");
    ensure_state(&root).unwrap();
    let dir = workers_dir(&root);
    let other = dir.join("alpha-other.json");
    std::fs::write(&other, to_json(&sample("alpha", 1))).unwrap();

    // First save: a canonical record, which builds no index of its own.
    save(&root, &sample("fresh", 1)).unwrap();
    // Second save: alpha's record is under a non-canonical file name.
    let mut loaded = find(&root, "alpha").unwrap().unwrap();
    loaded.status = "done".into();
    save(&root, &loaded).unwrap();

    let canonical = dir.join(format!("{}.json", file_stem("alpha")));
    assert!(!canonical.exists(), "the second save forked a canonical copy");
    assert_eq!(
        list(&root).unwrap().iter().filter(|w| &*w.name == "alpha").count(),
        1,
        "one record for `alpha`, not a fork pair"
    );
}

/// A status outside the vocabulary is read verbatim (SPEC-01: the listing
/// reports what the record says, it never invents a status) and *named*: no
/// transition accepts it as a `from`, so the refusal has to point at the value
/// rather than at the transition, and the log has to say the record is stuck.
#[test]
fn an_unknown_status_is_read_verbatim_and_named_not_invented_away() {
    let root = TempRoot::new("unknownstatus");
    ensure_state(&root).unwrap();
    let text =
        to_json(&sample("odd", 1)).replace("\"status\": \"running\"", "\"status\": \"wedged\"");
    assert!(text.contains("wedged"), "the fixture must carry the odd status: {text}");
    let path = workers_dir(&root).join("odd.json");
    std::fs::write(&path, &text).unwrap();

    let worker = read_record(&path).unwrap();
    assert_eq!(&*worker.status, "wedged", "the record says what it says");
    assert!(!KNOWN_STATUSES.contains(&&*worker.status));
    // No status write can move it, which is why the operator has to be told
    // which value is at fault (`worker::kill::kill_refusal` and the once-per
    // (path, value) warning in `record_io`).
    assert!(!can_transition(&worker.status, "killed", TransitionVia::Kill));
    assert!(!can_transition(&worker.status, "running", TransitionVia::Direct));
}

// ---- RG-05: identity fields required outside the legacy form ----

#[test]
fn a_versioned_record_missing_an_identity_field_is_refused() {
    let root = TempRoot::new("rg05identity");
    ensure_state(&root).unwrap();
    let base = t02_record("rg05v1", 740_001)
        .replacen("{\"name\"", "{\"version\":1,\"name\"", 1);
    assert!(t02_scan(&root, "rg05ok.json", &base).is_ok(), "complete v1 parses");

    let cases: Vec<(&str, String, &str)> = vec![
        ("created", t02_replaced(&base, "\"created\":740001,", ""), "missing created"),
        ("updated", t02_replaced(&base, "\"updated\":740001,", ""), "missing updated"),
        ("harness", t02_replaced(&base, "\"harness\":\"claude\",", ""), "missing harness"),
        ("status", t02_replaced(&base, "\"status\":\"running\",", ""), "missing status"),
        // A wrong-typed numeric identity field reads as missing on a v1
        // record and refuses the same way, instead of defaulting created.
        (
            "created-type",
            t02_replaced(&base, "\"created\":740001", "\"created\":\"nope\""),
            "missing created",
        ),
    ];
    for (label, text, needle) in &cases {
        let err = t02_scan(&root, &format!("{label}.json"), text).unwrap_err();
        assert!(err.contains(needle), "{label}: expected {needle:?}, got {err}");
    }

    // The version-less legacy form keeps the historical defaults (the
    // warning is the RG-05 change there, asserted by the bare-record
    // behaviour pinned in TST-02a, which still parses).
    let legacy = t02_replaced(&t02_record("rg05legacy", 740_002), "\"created\":740002,", "");
    let worker = t02_scan(&root, "rg05legacy.json", &legacy).unwrap();
    // The default is the file's own mtime, not the clock: a clock read made the
    // same unchanged record parse to a different identity on every pass (and
    // left the preserved-unknown-fields table growing forever). Pinned here so
    // it cannot silently go back to `now`.
    let mtime = std::fs::metadata(workers_dir(&root).join("rg05legacy.json"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        worker.created.abs_diff(mtime) <= 1,
        "legacy `created` must default to the file mtime {mtime}, got {}",
        worker.created
    );
    // And it is stable across parses of the same bytes (the identity used by
    // `Worker::incarnation_key`, which keys the preserved-fields table).
    assert_eq!(
        worker.created,
        t02_scan(&root, "rg05legacy.json", &legacy).unwrap().created
    );
}

// ---- RG-06: periodic orphan sweep, workers/ and legacy agents/ ----

#[test]
fn the_temp_sweep_repeats_and_covers_the_legacy_agents_dir() {
    let root = TempRoot::new("rg06sweep");
    reset_temp_sweep_for_test();
    ensure_state(&root).unwrap();
    let backdate = |path: &std::path::Path| {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
    };
    let stale_workers = workers_dir(&root).join("alpha.tmp.4242.abcdef");
    std::fs::write(&stale_workers, "orphan").unwrap();
    backdate(&stale_workers);
    let agents = legacy_agents_dir(&root);
    std::fs::create_dir_all(&agents).unwrap();
    let stale_agents = agents.join("beta.tmp.4242.abcdef");
    std::fs::write(&stale_agents, "orphan").unwrap();
    backdate(&stale_agents);
    let fresh = workers_dir(&root).join("gamma.tmp.4242.abcdef");
    std::fs::write(&fresh, "live writer").unwrap();

    // Without the interval elapsing a second ensure_state sweeps nothing;
    // with the clock reset (interval elapsed) both stale orphans go, in
    // workers/ and in the legacy agents/ directory alike, and the fresh
    // temp of a live writer survives.
    ensure_state(&root).unwrap();
    assert!(stale_workers.exists(), "no sweep before the interval elapses");
    reset_temp_sweep_for_test();
    ensure_state(&root).unwrap();
    assert!(!stale_workers.exists(), "stale workers/ temp swept");
    assert!(!stale_agents.exists(), "stale agents/ temp swept");
    assert!(fresh.exists(), "a fresh temp is never swept");
}
