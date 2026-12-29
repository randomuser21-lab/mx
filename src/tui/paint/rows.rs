//! The worker list pane: its title, the tree of worker rows, the selection
//! sub-line and the filter prompt. `compose` calls [`draw_workers`] once per
//! frame with the pane's own width.

use super::forms::field_line;
use super::{
    blank_unwritten, build_tree_index, display_width, human_age, objective_count, put_row,
    status_style, tree_rows, tree_rows_filtered, unread_for, App, Line, TreeRow, ACCENT, BOLD,
    FAINT, MUTED, SEL_BG,
};
use crate::registry::Worker;

/// Columns a worker's name starts at on the first list row: the margin, the
/// selection bar, one three-column guide per ancestor, one elbow when nested,
/// then the status dot and the space after it.
fn name_indent(depth: usize, selected: bool) -> usize {
    1 + usize::from(selected) + 3 * depth + if depth > 0 { 3 } else { 0 } + 2
}

/// The list pane. Fills exactly `height` rows so the composed frame always
/// covers the previous one, and never leaves a stale line behind.
pub(super) fn draw_workers(
    rows: &mut [String],
    app: &App,
    width: usize,
    height: usize,
    shown: Option<&[usize]>,
) {
    draw_workers_inner(rows, app, width, height, shown);
    blank_unwritten(rows, width);
}

fn draw_workers_inner(
    rows: &mut [String],
    app: &App,
    width: usize,
    height: usize,
    shown: Option<&[usize]>,
) {
    if rows.is_empty() {
        return;
    }
    let total = app.workers.len();
    let shown_len = shown.map_or(total, <[usize]>::len);
    draw_workers_title(rows, app, width, shown, total);

    // The prompt bar owns the last row of the pane while it is open.
    let prompt_row = app.filtering.then_some(height.saturating_sub(1));
    let list_height = if app.filtering {
        height.saturating_sub(1)
    } else {
        height
    };
    let visible = list_height.saturating_sub(2).max(1);
    if app.workers.is_empty() {
        draw_workers_note(rows, width, "  press n to start a worker session");
        return;
    }
    if shown_len == 0 {
        draw_workers_note(rows, width, "  no workers match — esc clears the filter");
        return;
    }
    let shown_pos = shown.map(|s| {
        s.iter()
            .position(|&i| i == app.selected.min(total.saturating_sub(1)))
            .unwrap_or(0)
    });
    let selected_pos = shown_pos.unwrap_or(app.selected);
    let counter_row = shown_len > visible && height >= 2 && !app.filtering;
    // The selected row's sub-line takes one of the rows the counter leaves, so
    // the last window starts one worker later or its last worker never shows.
    let fit = visible.saturating_sub(usize::from(counter_row)).max(1);
    let start = selected_pos
        .saturating_sub(visible / 2)
        .min(shown_len.saturating_sub(fit));
    // Only the rows the list can actually draw need a `TreeRow` (each carries
    // a heap `Vec<bool>` of guides): building one per worker for all N was the
    // 1000-worker cost. The O(n) ancestry pass still runs over everyone, but
    // the per-row allocation is bounded by the visible window.
    let end = start.saturating_add(list_height).min(shown_len);
    let tree = match shown {
        Some(s) => tree_rows_filtered(&app.workers, s, start, end),
        None => cached_tree_rows(app, start, end),
    };
    let tree = &tree;
    // Map a row offset in the pane to its worker index.
    let at = |pos: usize| -> usize {
        match shown {
            Some(s) => s.get(pos).copied().unwrap_or(*s.last().unwrap_or(&0)),
            None => pos,
        }
    };
    let selected = app.selected.min(total.saturating_sub(1));
    let mut row = 1;
    let mut pos = start;
    while pos < shown_len {
        if row >= list_height {
            break;
        }
        let last_row = if counter_row {
            list_height - 1
        } else {
            list_height
        };
        if row >= last_row {
            break;
        }
        let i = at(pos);
        row = draw_workers_row(
            rows,
            row,
            last_row,
            app,
            &WorkerRow {
                worker: &app.workers[i],
                info: tree.get(pos - start),
                selected: i == selected,
            },
            width,
        );
        pos += 1;
    }
    if counter_row {
        let counter = format!("{}/{}", selected_pos + 1, shown_len);
        let mut line = Line::new(width);
        line.spaces(width.saturating_sub(display_width(&counter) + 1));
        line.push(&[FAINT], &counter);
        line.push(&[""], " ");
        put_row(rows, list_height - 1, line);
    }
    if let Some(prompt_row) = prompt_row {
        let mut line = Line::new(width);
        line.push(&[ACCENT], "  / ");
        line.append(&field_line(&app.filter, width.saturating_sub(6), true, ""));
        put_row(rows, prompt_row, line);
    }
}

/// The title row: what the pane holds, how many objectives it spans, and the
/// active filter with its match count.
fn draw_workers_title(
    rows: &mut [String],
    app: &App,
    width: usize,
    shown: Option<&[usize]>,
    total: usize,
) {
    let mut title = Line::new(width);
    title.push(&[BOLD], "WORKERS");
    if !app.workers.is_empty() {
        title.push(&[FAINT], &format!("  {}", app.workers.len()));
    }
    let teams = objective_count(app);
    if teams > 0 {
        title.push(&[FAINT], &format!("  ·  {teams}"));
        title.push(
            &[FAINT],
            if teams == 1 {
                " objective"
            } else {
                " objectives"
            },
        );
    }
    // The active-filter cue: what is typed and how many rows still match.
    if let Some(shown) = shown {
        title.push(&[ACCENT], "  filter ");
        title.push_data(&[ACCENT], &format!("\"{}\"", app.filter.text));
        title.push(&[FAINT], &format!("  {}/{}", shown.len(), total));
    }
    put_row(rows, 0, title);
}

/// The single hint line that stands in for the rows when there is nothing to
/// list: no worker at all, or none matching the filter.
fn draw_workers_note(rows: &mut [String], width: usize, note: &str) {
    let mut line = Line::new(width);
    line.push(&[MUTED], note);
    put_row(rows, 2, line);
}

/// One row's subject: the record, its place in the tree, and whether it is the
/// selected row. Bundled so the row drawer stays within the argument limit.
struct WorkerRow<'a> {
    worker: &'a Worker,
    info: Option<&'a TreeRow>,
    selected: bool,
}

/// One worker's row, plus the task line under it while it is selected. Returns
/// the next free row of the pane, so the caller only advances `pos`.
fn draw_workers_row(
    rows: &mut [String],
    row: usize,
    last_row: usize,
    app: &App,
    entry: &WorkerRow<'_>,
    width: usize,
) -> usize {
    let WorkerRow {
        worker,
        info,
        selected: is_sel,
    } = entry;
    let bg = if *is_sel { SEL_BG } else { "" };
    let status = worker.status_label();
    let (dot, color) = status_style(status);
    // An unknown status comes straight from the record, so it can carry a
    // tab or a newline that `push_data` will render as spaces; measure the
    // text it will actually draw.
    let status = crate::util::sanitize_terminal_text(status);
    // The age is when the worker was created. `updated` moves on every status
    // write, so using it here made the column jump back to "now" each time an
    // worker reported anything.
    // `push_data` sanitizes on the way to the row, but the columns are
    // reserved from the raw text: a tab or newline in a record would
    // reserve nothing and then render as spaces.
    // A wedged harness keeps `status: "running"`, so the row says so: the
    // dot is the status, this suffix is the liveness mx derived from the
    // pane. Without it a 404 loop and a working worker look identical.
    let health = match &worker.health {
        crate::worker::Health::Stalled => " · stalled",
        crate::worker::Health::Error(_) => " · error",
        // The status word already reads `waiting` for an idle worker; this
        // suffix says the wait is derived from inactivity, not reported.
        _ if worker.idle && &*worker.status == "running" => " · idle",
        _ => "",
    };
    let right = format!(
        "{} · {}{}",
        crate::util::sanitize_terminal_text(&worker.harness),
        human_age(worker.created),
        health
    );
    let mut line = Line::new(width);
    line.push(&[bg], " ");
    if *is_sel {
        line.push(&[bg, ACCENT], "▌");
    }
    // One guide column per ancestor level, then a single elbow for this
    // row. U+2502/U+2514 render cleanly even in narrow panes.
    let depth = info.map_or(0, |r| r.depth);
    if depth > 0 {
        for continues in
            info.map_or_default(|r| r.guides[..r.depth.min(crate::tui::MAX_TREE_DEPTH)].iter())
        {
            line.push(&[bg, FAINT], if *continues { "│  " } else { "   " });
        }
        let is_last = info.is_none_or(|r| r.is_last);
        line.push(&[bg, FAINT], if is_last { "└─ " } else { "├─ " });
    }
    line.push(&[color], dot);
    line.push(&[bg], " ");
    let right_w = display_width(&right);
    // Unread channels: one marker and the line count, drawn just before
    // the right column. It is a subtraction between two maps the refresh
    // thread filled, so building a row never touches the filesystem.
    let unread = unread_for(app, &worker.name);
    // Past four digits the exact figure stops being readable at a glance and
    // starts eating the name's room, so cap the display; the count itself
    // stays exact for the tests.
    let badge = match unread {
        0 => String::new(),
        1..=9999 => format!("•{unread}"),
        _ => "•9999+".to_string(),
    };
    let badge_w = if badge.is_empty() {
        0
    } else {
        display_width(&badge) + 1
    };
    // Reserve the right column, the badge, their separating spaces and the
    // status word before the name, so a long name can never push any of
    // them off the row.
    let status_w = display_width(&status) + 1;
    let room = width.saturating_sub(line.used + right_w + 3 + badge_w + status_w);
    let mut name = Line::new(room);
    name.push_data(&[bg, if *is_sel { BOLD } else { "" }], &worker.name);
    line.append(&name);
    // Show the status word, not just the dot, so a stuck or failed worker
    // is legible even without colour; error and exited rows use the
    // existing attribute constants — no new palette. It gets its own
    // budget: the name shrinks to nothing before this word is cut. At a
    // depth whose guides alone fill the frame even that budget is gone,
    // and `Line::append` clips the word to the frame width instead of
    // letting the row wrap (TUI-02).
    let mut state = Line::new(status_w);
    state.push_data(&[bg, color], &format!(" {status}"));
    line.append(&state);
    if !badge.is_empty() {
        line.push(&[bg], " ");
        line.push_data(&[bg, ACCENT], &badge);
    }
    line.spaces(width.saturating_sub(line.used + right_w + 2));
    line.push_data(&[bg, FAINT], &right);
    line.push(&[bg], " ");
    put_row(rows, row, line);
    let mut next = row + 1;
    if *is_sel && next < last_row {
        // The SELECTED row's sub-line carries the worker's latest structured
        // result when the refresh thread read one: a glyph, a clipped summary
        // and the first artifact pointer. Everything external goes through
        // `push_data`, the same sanitising path the task line uses.
        let result = app.results.get(&*worker.name);
        let first = worker.task.lines().next().unwrap_or("");
        let mut line = Line::new(width);
        // Start the task under the name, not at a fixed three spaces:
        // margin, selection bar, one guide column per ancestor, the elbow,
        // when nested, then the dot and its trailing space.
        line.push(&[SEL_BG], &" ".repeat(name_indent(depth, *is_sel)));
        match result {
            Some(head) => {
                let (glyph, glyph_style) = if head.ok {
                    ("\u{2713}", ACCENT)
                } else {
                    ("\u{2715}", "")
                };
                line.push(&[SEL_BG, glyph_style], glyph);
                line.push(&[SEL_BG], " ");
                line.push_data(&[SEL_BG, FAINT], &head.summary);
                if !head.artifact.is_empty() {
                    line.push(&[SEL_BG], " ");
                    line.push(&[SEL_BG, FAINT], "\u{00b7} ");
                    line.push_data(&[SEL_BG, FAINT], &head.artifact);
                }
            }
            None => line.push_data(
                &[SEL_BG, FAINT],
                if first.trim().is_empty() {
                    "waiting for input"
                } else {
                    first
                },
            ),
        }
        put_row(rows, next, line);
        next += 1;
    }
    next
}

/// Ancestry for every worker, in one pass. The previous version re-scanned the
/// whole list for each ancestor and each sibling, which made a 1000-worker
/// dashboard spend 128 ms per frame. The name→position index and sibling flags
/// are memoized per list generation (see [`super::super::rebuild_tree_cache`]);
/// this only walks the visible window, so a frame reuses them instead of
/// rebuilding.
fn cached_tree_rows(app: &App, start: usize, end: usize) -> Vec<TreeRow> {
    if app.tree.is_valid_for(&app.workers) {
        tree_rows(&app.tree, start..end)
    } else {
        // A list set without a refresh (a fresh app, a test), or replaced
        // inline at the same length (DB-07): a length match alone is not
        // proof the cache was built for this list — its fingerprint is.
        // Build the index for this compose rather than trusting a stale
        // cache's guides.
        let index = build_tree_index(&app.workers);
        tree_rows(&index, start..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn test_worker(name: &str, parent: &str) -> Worker {
        Worker {
            incarnation: "".into(),
            name: name.into(),
            harness: "omp".into(),
            task: "task".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
            session: format!("mx-{name}").into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: parent.into(),
            depth: 0,
            socket: "".into(),
            model: "".into(),
            launch: crate::registry::Launch::default(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    fn test_app(workers: Vec<Worker>) -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: Config::default(),
            workers,
            selected: 0,
            screen: super::super::super::Screen::Browse,
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
            filter: super::super::super::Field::new(""),
            filtering: false,
            log: Vec::new(),
            log_scroll: 0,
            feed: std::collections::HashMap::new(),
            seen: std::collections::HashMap::new(),
            results: std::collections::HashMap::new(),
            input: None,
            tree: super::super::super::TreeIndex::default(),
            objective_count: 0,
        }
    }

    #[test]
    fn same_length_replacement_rebuilds_guides() {
        // DB-07: an inline replacement at the same length that reparents a
        // worker must not keep serving the cached guides. `cached_tree_rows`
        // is the validity gate; the fingerprint (not the length) decides.
        let mut app = test_app(vec![test_worker("root", ""), test_worker("child", "root")]);
        crate::tui::rebuild_tree_cache(&mut app);
        let rows = cached_tree_rows(&app, 0, 2);
        assert_eq!(rows[1].depth, 1, "child starts nested under root");

        app.workers[1].parent = "".into();
        let rows = cached_tree_rows(&app, 0, 2);
        assert_eq!(
            rows[1].depth, 0,
            "same-length reparenting rebuilds the guides instead of reusing them"
        );
    }
}
