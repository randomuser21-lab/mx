use super::json::json_string;
use super::record::Worker;
use super::record_io::preserved_unknown_fields;

/// The record's JSON fields in a fixed order, written straight into `out` and
/// shared by the on-disk format and the `--json` line output so a new field
/// cannot go into one and miss the other. `presentation` selects the `--json`
/// view: the status goes through `status_label()` and the derived `has_outbox`
/// probe is appended before `objective`, which must stay last because
/// `mx worker list --json` and the MCP `list_workers` tool share this array.
/// `pretty` switches between the indented on-disk layout and the single line.
fn write_json(out: &mut String, w: &Worker, presentation: bool, pretty: bool) {
    let mx_tools = w
        .mx_tools
        .as_ref().map_or_else(|| "null".to_string(), |names| {
            format!(
                "[{}]",
                names
                    .iter()
                    .map(|n| json_string(n))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        });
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
    out.push('{');
    if !presentation {
        // RG-01: the on-disk schema version. Absent on read is a tolerated
        // legacy v0; this build always writes v1 and preserves any newer
        // record's unknown fields raw below instead of refusing it. The
        // presentation (`--json`) view has its own documented key set and
        // does not carry the version or the preserved fields.
        field!("version", "1");
    }
    field!("name", json_string(&w.name));
    field!("harness", json_string(&w.harness));
    field!("task", json_string(&w.task));
    field!("dir", json_string(&w.dir.to_string_lossy()));
    field!("session", json_string(&w.session));
    if !presentation && !w.incarnation.is_empty() {
        // On-disk only (like `version` above): the `--json` presentation
        // keeps its documented key set. Emitted only when present, so a
        // legacy record rewritten untouched stays byte-identical apart
        // from the version upgrade it already received -- no schema v1
        // break, and the preserved-unknown-fields pass below is
        // untouched (the token is a known key now, never preserved-raw).
        field!("incarnation", json_string(&w.incarnation));
    }
    field!("created", w.created.to_string());
    field!("updated", w.updated.to_string());
    field!(
        "status",
        json_string(if presentation {
            w.status_label()
        } else {
            &w.status
        })
    );
    field!("orchestrator", json_string(&w.orchestrator));
    field!("parent", json_string(&w.parent));
    field!("depth", w.depth.to_string());
    field!("socket", json_string(&w.socket));
    field!("mx_tools", mx_tools);
    if presentation {
        // Lets `mx worker inbox --all` and its consumers see which workers
        // have an outbox without probing the filesystem per record.
        field!("has_outbox", crate::inbox::has_outbox(w).to_string());
    }
    field!("objective", json_string(&w.objective));
    field!("model", json_string(&w.model));
    if !presentation {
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
        field!("health", json_string(w.health.as_str()));
        field!("idle", w.idle.to_string());
        field!(
            "last_output_secs",
            w.last_output_secs.map_or_else(|| "null".to_string(), |secs| secs.to_string())
        );
    }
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

/// Append `health_reason` (only for [`Health::Error`], whose reason the
/// presentation serializer otherwise drops) and the always-present
/// `attention` to an MCP record object still open at `out` (no closing
/// brace yet), whether that object is the full or the compact view. Both
/// MCP views therefore carry the two fields with the same spelling; the
/// CLI `--json` line does not, because it keeps using [`to_json_line`].
///
/// [`Health::Error`]: crate::worker::Health::Error
fn append_health_reason_and_attention(out: &mut String, w: &Worker) {
    if let crate::worker::Health::Error(reason) = &w.health {
        out.push_str(",\"health_reason\":");
        out.push_str(&json_string(reason));
    }
    out.push_str(",\"attention\":");
    out.push_str(&json_string(crate::worker::attention_for(w).as_str()));
}

/// One-line JSON for the MCP `list_workers` full view: every field of
/// [`to_json_line`] (the CLI `--json` line) unchanged, plus
/// `health_reason` when the health is an error and the per-record
/// `attention`. Built by reopening the presentation line before its
/// closing brace so the full view cannot drift from the CLI fields: it
/// only ever appends.
pub(crate) fn to_json_line_mcp(w: &Worker) -> String {
    let mut out = to_json_line(w);
    debug_assert!(out.ends_with('}'), "presentation line closes its object");
    out.pop();
    append_health_reason_and_attention(&mut out, w);
    out.push('}');
    out
}

/// One-line JSON for the MCP `list_workers` compact view: the
/// presentation fields minus the long, fleet-repeated ones a supervisor
/// scanning many records does not need per record -- `task`, `dir`,
/// `session`, `created`, `orchestrator`, `socket`, `mx_tools`, `model`.
/// Everything else survives in its presentation relative order (`name`,
/// `harness`, `updated`, `status` label, `parent`, `depth`, `has_outbox`,
/// `objective`, `health`, `idle`, `last_output_secs`), followed by the
/// same `health_reason`/`attention` appendices as the full MCP view.
///
/// This is a new serializer beside [`to_json_line`], not a new mode of
/// `write_json`: the on-disk format and the CLI `--json` line are
/// untouched, and only `list_workers` with `view=compact` reaches here.
pub(crate) fn to_json_line_compact(w: &Worker) -> String {
    let mut out = String::new();
    let mut first = true;
    // Same append-one-field shape as `write_json`, minus the pretty mode:
    // a fixed field list, emitted in order, no intermediate collection.
    macro_rules! field {
        ($k:expr, $v:expr) => {{
            if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            out.push_str($k);
            out.push_str("\":");
            out.push_str(&$v);
        }};
    }
    out.push('{');
    field!("name", json_string(&w.name));
    field!("harness", json_string(&w.harness));
    field!("updated", w.updated.to_string());
    field!("status", json_string(w.status_label()));
    field!("parent", json_string(&w.parent));
    field!("depth", w.depth.to_string());
    field!("has_outbox", crate::inbox::has_outbox(w).to_string());
    field!("objective", json_string(&w.objective));
    field!("health", json_string(w.health.as_str()));
    field!("idle", w.idle.to_string());
    field!(
        "last_output_secs",
        w.last_output_secs
            .map_or_else(|| "null".to_string(), |secs| secs.to_string())
    );
    let _ = first;
    append_health_reason_and_attention(&mut out, w);
    out.push('}');
    out
}
