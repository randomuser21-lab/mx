//! Shared fixtures for the `messages` submodule tests.

use crate::inbox::{InboxLine, Options, Outcome, ReaderKey};
use crate::messages::append::append;
use crate::messages::paths::log_path;
use crate::messages::read_pending_for_reader;
use crate::registry::{self, Json, Worker};
use crate::util::TempRoot;
use crate::worker::Health;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn temp_root(tag: &str) -> TempRoot {
    let root = TempRoot::new(&format!("messages-{tag}"));
    fs::create_dir_all(registry::workers_dir(&root)).unwrap();
    root
}

pub(crate) fn sample(name: &str) -> Worker {
    Worker {
        incarnation: "".into(),
        name: name.into(),
        harness: "omp".into(),
        task: format!("task for {name}").into(),
        dir: PathBuf::from("/tmp").into(),
        session: format!("mx-{name}").into(),
        created: 1,
        updated: 2,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        model: "".into(),
        launch: crate::registry::Launch::default(),
        objective: "".into(),
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}

pub(crate) fn worker_in(root: &Path, name: &str) -> Worker {
    let mut w = sample(name);
    w.dir = root.to_path_buf().into();
    w
}

/// All fields of one recorded message, keyed by name.
pub(crate) fn fields(line: &InboxLine) -> HashMap<String, String> {
    line.parsed
        .as_ref()
        .and_then(Json::as_object)
        .expect("recorded lines parse")
        .iter()
        .map(|(k, v)| (k.clone(), v.to_json()))
        .collect()
}

/// `<root>/.mx/workers/<stem>.messages.jsonl.1`, the rotated log.
pub(crate) fn rotated_log_path(root: &Path, name: &str) -> PathBuf {
    let mut rotated = log_path(root, name).as_os_str().to_owned();
    rotated.push(".1");
    PathBuf::from(rotated)
}

pub(crate) fn append_two(root: &Path, name: &str) {
    append(root, name, "lead", "first").unwrap();
    append(root, name, "lead", "second").unwrap();
}

/// A consuming read: advance the stored cursor, as `mx worker messages`
/// does for a plain read with no `--since`.
pub(crate) fn read_now(root: &Path, worker: &Worker) -> Outcome {
    let mut pending = read_pending_for_reader(
        root,
        worker,
        &Options {
            since: None,
            reset: false,
            persist: true,
        },
        &ReaderKey::legacy(),
    )
    .unwrap();
    // As the former commit-before-return wrapper: a failed save
    // degrades to a `cursor not saved` warning instead of failing.
    if let Err(e) = pending.commit() {
        pending
            .outcome
            .warnings
            .push(format!("cursor not saved: {e}"));
    }
    pending.outcome
}
