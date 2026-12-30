use super::json::{json_string, json_string_into};
use super::record::Worker;
use super::record_io::preserved_unknown_fields;

/// The record's JSON fields in a fixed order, written straight into `out` and
/// shared by the on-disk format and the `--json` line output so a new field
/// cannot go into one and miss the other. `presentation` selects the `--json`
/// view: the status goes through `status_label()` and the derived `has_outbox`
/// probe is appended right after `socket`, where both layouts keep their key
/// order identical up to that point, so a new record field lands in front of
/// the derived and liveness keys instead of splitting them.
/// `pretty` switches between the indented on-disk layout and the single line.
fn write_json(out: &mut String, w: &Worker, presentation: bool, pretty: bool) {
    let mut first = true;
    // Append one `"key":value` pair, separated and indented for the active
    // layout, without building an intermediate `Vec` or a `format!` per field.
    macro_rules! field {
        ($k:expr, $v:expr) => {{
            if pretty {
                out.push_str(if first { "\n  " } else { ",\n  " });
            } else if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            out.push_str($k);
            out.push_str(if pretty { "\": " } else { "\":" });
            out.push_str(&$v);
        }};
    }
    macro_rules! field_json {
        ($k:expr, $v:expr) => {{
            if pretty {
                out.push_str(if first { "\n  " } else { ",\n  " });
            } else if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            out.push_str($k);
            out.push_str(if pretty { "\": " } else { "\":" });
            json_string_into(out, $v);
        }};
    }
    out.push('{');
    if !presentation {
        // RG-01: the on-disk schema version. Absent on read is a tolerated
        // legacy v0; this build always writes v1 and preserves any newer
        // record's unknown fields raw below instead of refusing it. The
        // presentation (`--json`) view has its own documented key set and
        // does not carry the version or the preserved fields.
        field!("version", "1");
    }
    field_json!("name", &w.name);
    field_json!("harness", &w.harness);
    field_json!("task", &w.task);
    field_json!("dir", &w.dir.to_string_lossy());
    field_json!("session", &w.session);
    if !presentation && !w.incarnation.is_empty() {
        // On-disk only (like `version` above): the `--json` presentation
        // keeps its documented key set. Emitted only when present, so a
        // legacy record rewritten untouched stays byte-identical apart
        // from the version upgrade it already received -- no schema v1
        // break, and the preserved-unknown-fields pass below is
        // untouched (the token is a known key now, never preserved-raw).
        field_json!("incarnation", &w.incarnation);
    }
    field!("created", w.created.to_string());
    field!("updated", w.updated.to_string());
    field_json!(
        "status",
        if presentation {
            w.status_label()
        } else {
            &w.status
        }
    );
    field_json!("orchestrator", &w.orchestrator);
    field_json!("parent", &w.parent);
    field!("depth", w.depth.to_string());
    field_json!("socket", &w.socket);
    if presentation {
        // Lets `mx worker inbox --all` and its consumers see which workers
        // have an outbox without probing the filesystem per record.
        // The path helper lives in `util`, so serialising a record does not
        // ask the outbox reader anything (`registry -> inbox` must not exist).
        field!(
            "has_outbox",
            crate::util::has_outbox_at(&crate::util::outbox_path_into(&w.name, &w.dir)).to_string()
        );
    }
    field_json!("objective", &w.objective);
    field_json!("model", &w.model);
    if !presentation && w.error_is_inferred() {
        field!("turn_failures", w.turn_failures.to_string());
    }
    if !presentation {
        if let Some(at) = w.launch.starting {
            field!("starting", at.to_string());
        }
        if w.launch.undelivered {
            field!("undelivered", "true");
        }
        if !w.launch.conversation.is_empty() {
            field_json!("conversation", &w.launch.conversation);
        }
        // RG-01: re-emit the unknown pairs this process parsed off this
        // record, in the order it read them, so a downgrade rewrite cannot
        // silently drop a field a newer mx wrote.
        if let Some(unknown) = preserved_unknown_fields(w) {
            for (key, value) in unknown.iter() {
                let mut raw = String::new();
                value.write_into(&mut raw);
                // The macro writes the key between quotes verbatim, so hand
                // it the escaped interior of the quoted key: a decoded key
                // may contain a quote or a control character.
                let quoted = json_string(key);
                let key_inner = &quoted[1..quoted.len() - 1];
                field!(key_inner, raw);
            }
        }
    }
    if presentation {
        // Liveness comes from the last `refresh_statuses` pass, not from the
        // record: a wedged harness keeps `status: "running"`, and `wait` must
        // be able to tell the two apart. `unknown` means nobody refreshed this
        // record yet.
        field_json!("health", w.health.as_str());
        field!("idle", w.idle.to_string());
        field!(
            "last_output_secs",
            w.last_output_secs
                .map_or_else(|| "null".to_string(), |secs| secs.to_string())
        );
    }
    // The macro writes `first = false` after every field, so the last
    // assignment is never read. Kept explicit rather than silenced silently.
    let _ = first;
    if pretty {
        out.push_str("\n}\n");
    } else {
        out.push('}');
    }
}

/// One-line JSON for `--json` consumers. The on-disk format stays readable,
/// but line-delimited consumers (CLI scripts, the OMP extension) need a single
/// line per record.
pub(crate) fn to_json_line(w: &Worker) -> String {
    let mut out = String::new();
    write_json(&mut out, w, true, false);
    out
}

/// The on-disk record, pretty-printed and storing the raw status: the file
/// is what `parse` reads back, so it keeps the lifecycle value as recorded
/// rather than its presentation label.
pub(crate) fn to_json(worker: &Worker) -> String {
    let mut out = String::new();
    write_json(&mut out, worker, false, true);
    out
}
