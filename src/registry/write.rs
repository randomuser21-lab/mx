use super::json::json_string;
use super::record::Worker;

/// The record's JSON fields in a fixed order, written straight into `out` and
/// shared by the on-disk format and the `--json` line output so a new field
/// cannot go into one and miss the other. `presentation` selects the `--json`
/// view: the status goes through `status_label()` and the derived `has_outbox`
/// probe is appended before `objective`, which must stay last because
/// `mx worker list --json` and the MCP `list_workers` tool share this array.
/// `pretty` switches between the indented on-disk layout and the single line.
fn write_json(out: &mut String, w: &Worker, presentation: bool, pretty: bool) {
    let optional_string =
        |value: Option<&str>| value.map(json_string).unwrap_or_else(|| "null".to_string());
    let mx_tools = w
        .mx_tools
        .as_ref()
        .map(|names| {
            format!(
                "[{}]",
                names
                    .iter()
                    .map(|n| json_string(n))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .unwrap_or_else(|| "null".to_string());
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
    field!("name", json_string(&w.name));
    field!("harness", json_string(&w.harness));
    field!("task", json_string(&w.task));
    field!("dir", json_string(&w.dir.to_string_lossy()));
    field!("session", json_string(&w.session));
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
    field!(
        "prime_session_file",
        optional_string(
            w.prime_session_file
                .as_ref()
                .map(|p| p.to_string_lossy())
                .as_deref(),
        )
    );
    field!(
        "prime_session_id",
        optional_string(w.prime_session_id.as_deref())
    );
    field!("mx_tools", mx_tools);
    if presentation {
        // Lets `mx worker inbox --all` and its consumers see which workers
        // have an outbox without probing the filesystem per record.
        field!("has_outbox", crate::inbox::has_outbox(w).to_string());
    }
    field!("objective", json_string(&w.objective));
    field!("model", json_string(&w.model));
    if presentation {
        // Liveness comes from the last `refresh_statuses` pass, not from the
        // record: a wedged harness keeps `status: "running"`, and `wait` must
        // be able to tell the two apart. `unknown` means nobody refreshed this
        // record yet.
        field!("health", json_string(w.health.as_str()));
        field!("idle", w.idle.to_string());
        field!(
            "last_output_secs",
            w.last_output_secs
                .map(|secs| secs.to_string())
                .unwrap_or_else(|| "null".to_string())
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
pub fn to_json_line(w: &Worker) -> String {
    let mut out = String::new();
    write_json(&mut out, w, true, false);
    out
}

/// The on-disk record, pretty-printed and storing the raw status: the file
/// is what `parse` reads back, so it keeps the lifecycle value as recorded
/// rather than its presentation label.
pub fn to_json(worker: &Worker) -> String {
    let mut out = String::new();
    write_json(&mut out, worker, false, true);
    out
}
