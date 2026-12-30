use crate::common::*;
use std::fs;

/// P3 incarnation: read one string field out of a pretty on-disk record
/// without depending on any internal API, so these tests also run (and
/// fail for the missing behaviour) on a build without the token.
fn record_file_text(p: &Project, name: &str) -> String {
    let dir = state_dir(&p.dir).join("workers");
    let mut paths: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("workers dir unreadable: {e}"))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        let text = fs::read_to_string(&path).unwrap_or_default();
        if text.contains(&format!("\"name\": \"{name}\""))
            || text.contains(&format!("\"name\":\"{name}\""))
        {
            return text;
        }
    }
    panic!("record {name} not found in {}", dir.display())
}

pub(crate) fn record_text_field(p: &Project, name: &str, field: &str) -> String {
    let text = record_file_text(p, name);
    let needle = format!("\"{field}\"");
    let at = text
        .find(&needle)
        .unwrap_or_else(|| panic!("record {name} has no `{field}` field: {text}"));
    let rest = text[at + needle.len()..].trim_start();
    let rest = rest
        .strip_prefix(':')
        .unwrap_or_else(|| panic!("record {name} `{field}` has no colon: {text}"))
        .trim_start();
    let rest = rest
        .strip_prefix('"')
        .unwrap_or_else(|| panic!("record {name} `{field}` is not a string: {text}"));
    rest.split('"').next().unwrap_or_default().to_string()
}

pub(crate) fn record_number_field(p: &Project, name: &str, field: &str) -> u64 {
    let text = record_file_text(p, name);
    let needle = format!("\"{field}\"");
    let at = text.find(&needle).expect("numeric field present");
    let rest = text[at + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':').expect("colon").trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().expect("numeric field parses")
}

/// `lead` with a `mid` below it, a `leaf` below that, and `other` beside it.
pub(crate) fn family(p: &Project, status: &str) {
    write_config(&p.dir);
    for (name, parent) in [
        ("lead", ""),
        ("mid", "lead"),
        ("leaf", "mid"),
        ("other", ""),
    ] {
        let (file, session) = (format!("{name}.json"), format!("mx-{name}"));
        write_record(&p.dir, &file, name, &session, "omp", status, "x", parent);
    }
}

pub(crate) fn has_record(p: &Project, name: &str) -> bool {
    state_dir(&p.dir)
        .join(format!("workers/{name}.json"))
        .exists()
}

// ---------------------------------------------------------------------------
// TST-02b / TST-02c (Phase 1, slug tst02bc-matrix) — matrix tests coding the
// frozen SPEC-01 target and the
// TST-02b/02c lines. Tests only: no production code.
//
// Per-test status on integ/correction (base of this branch), 2026 audit:
//   GREEN today  — current code already matches the pinned matrix cell;
//                  the test closes a coverage hole (twin / sidecar / refresh
//                  cell that no test reached before).
//   RED today    — the cell is the *target*: it fails until the named fix
//                  lands, for the reason stated on the test. A red here is
//                  the acceptance signal, not a broken test.
// Missing-knob note resolved by TST-01 (now merged): the fake tmux in
// tests/common/mod.rs honours MX_FAKE_PANE_DEAD on the `-a` sweep branch
// too (`dead_val` on the pane_current_command query), and per-socket
// session state is read back through `Project::fake_sessions`, not by
// opening a state file directly.

/// Locate the on-disk record for `name` (mx saves with a space after the
/// colon, `write_record` fixtures without; compare space-free).
fn tst02_record_path(p: &Project, name: &str) -> std::path::PathBuf {
    let needle = format!("\"name\":\"{name}\"");
    for entry in fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        if text.replace(' ', "").contains(&needle) {
            return path;
        }
    }
    panic!("no worker record for {name}");
}

/// Byte span of the value of the first `"status"` key in a record text.
fn tst02_status_value_span(text: &str) -> (usize, usize) {
    let key = text.find("\"status\"").expect("status key in record");
    let after_key = key + "\"status\"".len();
    let open = after_key + text[after_key..].find('"').expect("status value");
    let start = open + 1;
    let end = start + text[start..].find('"').expect("status value end");
    (start, end)
}

pub(crate) fn tst02_disk_status(p: &Project, name: &str) -> String {
    let text = fs::read_to_string(tst02_record_path(p, name)).unwrap();
    let (start, end) = tst02_status_value_span(&text);
    text[start..end].to_string()
}

/// Hand-edit a record's persisted status, the way a record edited outside
/// mx can carry values the CLI refuses to write (`exited`, `denied`, ...).
pub(crate) fn tst02_set_disk_status(p: &Project, name: &str, status: &str) {
    let path = tst02_record_path(p, name);
    let text = fs::read_to_string(&path).unwrap();
    let (start, end) = tst02_status_value_span(&text);
    let mut edited = text[..start].to_string();
    edited.push_str(status);
    edited.push_str(&text[end..]);
    fs::write(path, edited).unwrap();
}

/// The `status` `list --json` reports for `name` (post-refresh label).
pub(crate) fn tst02_listed_status(json: &str, name: &str) -> String {
    let needle = format!("\"name\":\"{name}\"");
    let at = json
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} missing from list json: {json}"));
    let rest = &json[at..];
    let key = rest.find("\"status\":\"").expect("status in list json");
    let start = key + "\"status\":\"".len();
    let end = start + rest[start..].find('"').expect("status value end");
    rest[start..end].to_string()
}

/// The approval-deadline sidecar: `.mx/approvals/NAME` in local state mode
/// (`src/worker/approve.rs:94-96`, `project_state_dir` local arm).
pub(crate) fn tst02_sidecar(p: &Project, name: &str) -> std::path::PathBuf {
    state_dir(&p.dir).join("approvals").join(name)
}

pub(crate) fn tst02_add_general_config(p: &Project, line: &str) {
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", &format!("[general]\n{line}\n"), 1);
    fs::write(state_dir(&p.dir).join("config.toml"), cfg).unwrap();
}

/// Snapshot of `list --json` statuses for the given names, in order.
pub(crate) fn tst02_listed_statuses(p: &Project, names: &[&str]) -> Vec<String> {
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    names
        .iter()
        .map(|n| tst02_listed_status(&json, n))
        .collect()
}
