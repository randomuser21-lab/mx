use super::*;
use crate::util::TempRoot;
use std::path::PathBuf;

    #[test]
    fn json_round_trip() {
        let worker = Worker {
            name: "review \"auth\"".into(),
            harness: "claude".into(),
            task: "line1\nline2\t$x".into(),
            dir: PathBuf::from("/tmp/a b").into(),
            session: "mx-review".into(),
            created: 1,
            updated: 2,
            status: "running".into(),
            orchestrator: "main".into(),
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
        let text = to_json(&worker);
        let parsed = Json::parse(&text).unwrap();
        let obj = parsed.as_object().unwrap();
        let field = |key: &str| obj.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        assert_eq!(field("name").and_then(Json::as_str), Some(&*worker.name));
        assert_eq!(field("task").and_then(Json::as_str), Some(&*worker.task));
        assert_eq!(field("updated").and_then(Json::as_u64), Some(2));
        assert!(matches!(field("prime_session_file"), Some(Json::Null)));
        assert!(matches!(field("prime_session_id"), Some(Json::Null)));
        let line = to_json_line(&worker);
        assert!(line.contains("\"prime_session_file\":null"), "{}", line);
        assert!(line.contains("\"prime_session_id\":null"), "{}", line);
    }

    /// The record is what `respawn_record` compares to detect a concurrent
    /// edit, so presentation-only liveness must not change a single byte of
    /// it — including across a write, read and second write.
    #[test]
    fn a_write_read_write_round_trip_is_byte_identical() {
        let root = TempRoot::new("regroundtrip");
        ensure_state(&root).unwrap();
        let mut worker = sample("round trip", 7);
        worker.health = crate::worker::Health::Stalled;
        worker.last_output_secs = Some(320);
        save(&root, &worker).unwrap();
        let loaded = find(&root, "round trip").unwrap().unwrap();
        let text = to_json(&loaded);
        save(&root, &loaded).unwrap();
        let again = find(&root, "round trip").unwrap().unwrap();
        assert_eq!(to_json(&again), text);
        assert!(!text.contains("health"), "{text}");
        assert!(!text.contains("last_output_secs"), "{text}");
    }

    /// `list --json` is the only place a wedged harness becomes visible: the
    /// record still says `running`, so the health word and the age of the last
    /// output are appended to the presentation line.
    #[test]
    fn liveness_is_presentation_only() {
        let mut worker = sample("wedged", 1);
        assert!(
            to_json_line(&worker).contains("\"health\":\"unknown\""),
            "{}",
            to_json_line(&worker)
        );
        worker.health = crate::worker::Health::Stalled;
        worker.last_output_secs = Some(320);
        let line = to_json_line(&worker);
        assert!(line.contains("\"health\":\"stalled\""), "{line}");
        assert!(line.contains("\"last_output_secs\":320"), "{line}");
        assert!(!to_json(&worker).contains("health"), "{}", to_json(&worker));
    }

    #[test]
    fn old_records_without_prime_fields_still_load() {
        let root = TempRoot::new("regprime-old");
        ensure_state(&root).unwrap();
        let path = workers_dir(&root).join("legacy.json");
        std::fs::write(
            &path,
            r#"{"name":"legacy","harness":"claude","task":"old","dir":"/tmp","session":"mx-legacy","created":1,"updated":1,"status":"waiting","orchestrator":"main","parent":"","depth":0,"socket":""}"#,
        )
        .unwrap();
        let worker = read_worker(&path).unwrap();
        assert_eq!(worker.name, "legacy".into());
        assert!(worker.prime_session_file.is_none());
        assert!(worker.prime_session_id.is_none());
        // Saving an old record writes explicit nulls so a later read has the
        // same shape as a new record.
        save(&root, &worker).unwrap();
        let saved = find(&root, "legacy").unwrap().unwrap();
        let saved_path = workers_dir(&root).join(format!("{}.json", file_stem(&saved.name)));
        let text = std::fs::read_to_string(&saved_path).unwrap();
        assert!(text.contains("\"prime_session_file\": null"), "{text}");
        assert!(text.contains("\"prime_session_id\": null"), "{text}");
    }

    #[test]
    fn prime_identity_survives_a_json_round_trip() {
        let root = TempRoot::new("regprime-id");
        ensure_state(&root).unwrap();
        let worker = Worker {
            name: "prime".into(),
            harness: "prime".into(),
            task: "keep it".into(),
            dir: PathBuf::from("/tmp").into(),
            session: "mx-prime".into(),
            created: 3,
            updated: 4,
            status: "waiting".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: Some(PathBuf::from("/tmp/sessions/a b.jsonl").into()),
            prime_session_id: Some("01a1d1a4-bf7b-76ac-beb0-05463bc29971".into()),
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
        let loaded = find(&root, "prime").unwrap().unwrap();
        assert_eq!(loaded.prime_session_file, worker.prime_session_file);
        assert_eq!(loaded.prime_session_id, worker.prime_session_id);
        let line = to_json_line(&loaded);
        assert!(line.contains("\"prime_session_id\":\"01a1d1a4-bf7b-76ac-beb0-05463bc29971\""));
        assert!(line.contains("/tmp/sessions/a b.jsonl"));
    }

    #[test]
    fn parses_unicode_escapes_and_nested_values() {
        let value = Json::parse(
            r#"{"name":"caf\u00e9 \ud83d\ude80","numbers":[1,2],"nested":{"ok":true},"none":null}"#,
        )
        .unwrap();
        let obj = value.as_object().unwrap();
        let name = obj
            .iter()
            .find(|(k, _)| k == "name")
            .unwrap()
            .1
            .as_str()
            .unwrap();
        assert_eq!(name, "café 🚀");
        assert!(Json::parse("{\"a\":").is_err());
        assert!(Json::parse("{} trailing").is_err());
    }

    #[test]
    fn fractional_ids_keep_their_exact_text() {
        let value =
            Json::parse("{\"jsonrpc\":\"2.0\",\"id\":1.5,\"method\":\"tools/list\"}").unwrap();
        let obj = value.as_object().unwrap();
        let id = obj.iter().find(|(k, _)| k == "id").unwrap();
        assert!(matches!(id.1, Json::Number(ref n) if n == "1.5"));
        // The id must round-trip as a number, not become null or a string.
        assert_eq!(id.1.to_json(), "1.5");
    }

    #[test]
    fn exponents_and_negative_numbers_parse() {
        for raw in ["-2", "0", "2.0", "1e3", "-1.5e-4"] {
            let value = Json::parse(raw).unwrap();
            assert_eq!(value.to_json(), raw);
        }
        assert!(Json::parse("01").is_err());
        assert!(Json::parse("1.").is_err());
        assert!(Json::parse("-").is_err());
    }

    #[test]
    fn nesting_limit_is_still_enforced() {
        let deep = "[".repeat(80) + &"]".repeat(80);
        assert!(Json::parse(&deep).is_err());
        let ok = "[".repeat(40) + &"]".repeat(40);
        assert!(Json::parse(&ok).is_ok());
    }

    /// `record_paths` maps each record's name to its real on-disk path, reading
    /// `workers/` first and then the legacy `agents/` directory, content-matching
    /// a renamed file and skipping anything that is not a readable `.json`
    /// record. The status merge depends on this to find a legacy record whose
    /// file name is not `file_stem(name)`.
    #[test]
    fn record_paths_resolves_renamed_and_legacy_records() {
        let root = TempRoot::new("record-paths");
        ensure_state(&root).unwrap();
        let canonical = sample("alpha", 1);
        save(&root, &canonical).unwrap();
        let canonical_path = workers_dir(&root).join(format!("{}.json", file_stem(&canonical.name)));

        // A legacy record under agents/ whose file name is not the canonical stem.
        let legacy_dir = legacy_agents_dir(&root);
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy = sample("beta", 2);
        let legacy_path = legacy_dir.join("old-copy.json");
        std::fs::write(&legacy_path, to_json(&legacy)).unwrap();

        // Noise that must be ignored: a non-json file and an unreadable json file.
        std::fs::write(workers_dir(&root).join("notes.txt"), "ignore me").unwrap();
        std::fs::write(workers_dir(&root).join("broken.json"), "{not json").unwrap();

        let paths = super::store::record_paths(&root).unwrap();
        let by_name = |name: &str| {
            paths
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, p)| p.clone())
        };
        assert_eq!(by_name("alpha").as_deref(), Some(canonical_path.as_path()));
        assert_eq!(
            by_name("beta").as_deref(),
            Some(legacy_path.as_path()),
            "a renamed legacy record resolves to its real path"
        );
        assert!(!paths.iter().any(|(_, p)| p.ends_with("notes.txt")));
        assert!(!paths.iter().any(|(_, p)| p.ends_with("broken.json")));
    }

    pub(crate) fn sample(name: &str, updated: u64) -> Worker {
        Worker {
            name: name.into(),
            harness: "omp".into(),
            task: format!("task for {}", name).into(),
            dir: PathBuf::from("/tmp").into(),
            session: format!("mx-{}", name).into(),
            created: 1,
            updated,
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
        }
    }
