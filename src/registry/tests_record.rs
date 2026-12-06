use super::*;
use super::tests::sample;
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
            prime_session_file: None,
            prime_session_id: None,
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
    /// any file visited before the canonical one (direct_exists was still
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
                    .map(|w| &*w.name != "copy target")
                    .unwrap_or(true),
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
            prime_session_file: None,
            prime_session_id: None,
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
            prime_session_file: None,
            prime_session_id: None,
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
            prime_session_file: None,
            prime_session_id: None,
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
            prime_session_file: None,
            prime_session_id: None,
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
            prime_session_file: None,
            prime_session_id: None,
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
            + worker
                .prime_session_file
                .as_ref()
                .map(|path| path.as_os_str().len())
                .unwrap_or(0)
            + worker
                .prime_session_id
                .as_ref()
                .map(|id| id.len())
                .unwrap_or(0)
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
            "record: {} bytes of struct, {} bytes of text",
            struct_bytes, text_bytes
        );
        assert!(
            struct_bytes <= 344,
            "a record grew to {} bytes of struct",
            struct_bytes
        );
        assert!(text_bytes < 64, "record text grew to {} bytes", text_bytes);
    }
