//! `mx master` — one screen over every project's workers.
//!
//! The global store (`state_home()/projects/<key>/workers/*.json`) is the one
//! place every project's records live, so a master view reads it directly
//! instead of going through [`crate::registry::list`], which needs a project
//! root it does not have. A record's own `dir` is the worker's working
//! directory, not the project root (`--directory` can point it anywhere), so
//! the store directory is what groups the records and the root comes from the
//! `root` marker written beside them — falling back to a walk up from the
//! records' `dir` only for a store that has no marker.
//!
//! The interactive screen is deliberately simpler than the project dashboard:
//! it lists a snapshot, re-scans it every couple of seconds (and on `r`), and
//! paints frame-to-frame diffs through the same `tui::paint` the dashboard uses,
//! keeping only the rows that did not change. It acts by re-executing `mx`
//! against the chosen root, so a project dashboard or a worker attach runs in a
//! fresh process with the right config rather than being rebuilt in place; the
//! tmux socket a worker lives on comes from its record, never from this argv.
//!
//! It reads the *global* store only. In local state mode (`MX_STATE_MODE=local`)
//! each project keeps its records in `<root>/.mx`, which this scan never walks,
//! so [`run`] refuses rather than presenting an empty store as an empty world.

use crate::registry::{self, Worker};
use crate::term::{Key, KeyParser, Terminal};
use crate::tui;
use crate::util::{display_safe, project_store_dir, push_display, state_home};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// One project and the workers that belong to it.
pub(crate) struct Group {
    /// The store directory the records live in (`state_home()/projects/<key>`):
    /// the authority on which project a record belongs to.
    pub key: PathBuf,
    /// The project root `enter` re-executes `mx` against.
    pub root: PathBuf,
    pub workers: Vec<Worker>,
}

impl Group {
    fn name(&self) -> String {
        self.root
            .file_name().map_or_else(|| self.root.display().to_string(), |n| n.to_string_lossy().to_string())
    }
}

/// Scan the global store and group every record by the project that owns it.
///
/// A record that will not parse is skipped, the same way the registry scan
/// skips a corrupt file: one bad record must not hide every other project.
pub(crate) fn scan() -> Vec<Group> {
    let base = state_home().join("projects");
    let mut groups: Vec<Group> = Vec::new();
    let Ok(projects) = fs::read_dir(&base) else {
        return groups;
    };
    for project in projects.flatten() {
        // The store directory says which project this is; the record's `dir`
        // is only the worker's cwd, so it can never group anything.
        let key = project.path();
        let workers_dir = key.join("workers");
        let Ok(files) = fs::read_dir(&workers_dir) else {
            continue;
        };
        let mut workers: Vec<Worker> = Vec::new();
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Ok(worker) = registry::read_record(&path) else {
                continue;
            };
            workers.push(worker);
        }
        if workers.is_empty() {
            continue;
        }
        // Resolved once per project, from the store's own marker when it has
        // one, so the group's name and order do not depend on which record
        // `read_dir` yielded first.
        let dirs: Vec<&Path> = workers.iter().map(|w| &*w.dir).collect();
        let root = stored_root(&key).unwrap_or_else(|| project_root(&dirs, &key));
        groups.push(Group {
            key,
            root,
            workers,
        });
    }
    for group in &mut groups {
        group
            .workers
            .sort_by(|a, b| (a.created, &a.name).cmp(&(b.created, &b.name)));
    }
    // Name first, root as the tie-break: two checkouts with the same basename
    // compare equal on the name alone, and `read_dir` order is then whatever the
    // filesystem felt like, so the block order (and the first row `enter` acts on
    // before the cursor moves) changed between runs.
    groups.sort_by(|a, b| a.name().cmp(&b.name()).then_with(|| a.root.cmp(&b.root)));
    groups
}

/// The project root a store stands for, recovered from its records.
///
/// This is the fallback for a store that carries no [`ROOT_MARKER`] (written
/// by a build older than the marker, or by a store a test planted by hand).
/// `dir` is a worker's working directory: the project root unless the worker
/// was spawned with `--directory`, which may name any directory. The store
/// directory is what the registry keys on, so walk up from `dir` to the
/// directory whose store is this one; a `dir` with no such ancestor cannot
/// supply a root.
///
/// The candidate directories are visited in sorted order rather than in the
/// order `read_dir` happened to yield them, so two scans of the same store
/// agree: a `dir` with no ancestor in the store can never win over one that
/// has, and the last resort — no candidate has one — is the smallest `dir` of
/// the group, not whichever record was read first. It takes the directories
/// rather than the records because they are all it needs, which is also what
/// makes it testable without building a record.
fn project_root(candidates: &[&Path], store: &Path) -> PathBuf {
    let mut dirs: Vec<&Path> = candidates
        .iter()
        .copied()
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    if dirs.is_empty() {
        return store.to_path_buf();
    }
    dirs.sort_unstable();
    for dir in &dirs {
        if let Some(root) = ancestor_in_store(dir, store) {
            return root;
        }
    }
    dirs[0].to_path_buf()
}

/// The outermost-free walk from `dir` up to the directory whose store is
/// `store`: that directory is the project root.
fn ancestor_in_store(dir: &Path, store: &Path) -> Option<PathBuf> {
    let mut dir = dir;
    loop {
        if project_store_dir(dir).as_path() == store {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

/// The project root recorded beside a store's records.
///
/// [`crate::registry::ensure_state`] writes `<store>/root` once per store, so
/// `master` does not have to recover a root from a worker's `dir` at all. The
/// file is a hint, never an authority: a marker that is missing, not a regular
/// file, empty, oversized, unreadable, relative, `"/"` or NUL-carrying is
/// ignored in favour of [`project_root`], because a store on disk is
/// user-controlled data and must not be able to make `master` fail.
fn stored_root(store: &Path) -> Option<PathBuf> {
    // Longest path a filesystem accepts (`PATH_MAX`); anything bigger is not
    // one, and reading it would be a trap rather than a lookup.
    const MAX_MARKER_BYTES: u64 = 4096;
    let path = store.join(registry::ROOT_MARKER);
    // `symlink_metadata`: a planted symlink is not a marker, and following one
    // would read whatever it points at.
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_MARKER_BYTES {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let text = text.trim();
    if text.is_empty() || text.contains('\0') {
        return None;
    }
    let root = Path::new(text);
    // A relative marker would be resolved against this process's cwd, which is
    // not the project, and `/` names no project at all.
    if !root.is_absolute() || root == Path::new("/") {
        return None;
    }
    // The marker must describe *this* store: the root it names has to be the
    // one whose store directory this is. Without that check a stale marker (the
    // project moved, the store was copied) or one dropped in by hand fixed the
    // group's name, its place in the ordering and the root `enter` re-executes
    // against — pointing the whole row at another checkout or at a directory
    // that no longer exists, which is exactly the authority this doc says the
    // file must never have.
    let own_store = crate::util::project_store_dir(root);
    if own_store.as_path() != store
        && fs::canonicalize(&own_store).ok().as_deref() != fs::canonicalize(store).ok().as_deref()
    {
        return None;
    }
    Some(root.to_path_buf())
}

/// A selectable row: a project header, or one of its workers.
enum Row {
    Project(usize),
    Worker(usize, usize),
}

/// What `enter` does on a row.
enum Action {
    Dashboard(PathBuf),
    Attach(PathBuf, String),
}

/// `mx master --list`: a plain, scriptable dump with no terminal handling.
fn print_list(groups: &[Group]) {
    for group in groups {
        println!(
            "{}  {} worker(s)  {}",
            display_safe(&group.name(), false),
            group.workers.len(),
            display_safe(&group.root.display().to_string(), false)
        );
        for worker in &group.workers {
            // A record's text is a worker's to write: sanitise every field,
            // the way `mx worker list` does, so a name or a task cannot type
            // escape codes onto a script's terminal.
            println!(
                "  {} {} {} {}",
                fit(&worker.name, 24),
                fit(&worker.harness, 10),
                fit(worker.status_label(), 8),
                display_safe(worker.task.trim(), false)
            );
        }
    }
}

/// `mx master --json`: the same data as a single JSON array of projects, each
/// worker rendered through the registry's `--json` view (`to_json_line`, the
/// one `mx worker list --json` uses). The raw record used to be emitted here,
/// which reported `running` where every other surface reports the derived
/// `waiting`, and carried fields the view deliberately hides.
fn print_json(groups: &[Group]) {
    let mut out = String::from("[");
    for (gi, group) in groups.iter().enumerate() {
        if gi > 0 {
            out.push(',');
        }
        out.push_str("{\"root\":");
        out.push_str(&registry::json_string(&group.root.display().to_string()));
        out.push_str(",\"workers\":[");
        for (wi, worker) in group.workers.iter().enumerate() {
            if wi > 0 {
                out.push(',');
            }
            out.push_str(&registry::to_json_line(worker));
        }
        out.push_str("]}");
    }
    out.push(']');
    println!("{out}");
}

pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    // A flag mx does not know is a usage mistake, not a reason to fall through
    // to the interactive TUI: `mx master --jsn` must fail, not open a screen.
    for arg in args {
        if arg.starts_with('-') && arg != "--json" && arg != "--list" && arg != "-l" {
            return Err(format!(
                "unknown option `{}`\n\n  usage: mx master [--list] [--json]\n  run `mx master --help` for the options mx accepts",
                display_safe(arg, false)
            ));
        }
    }
    // The scan below walks `state_home()/projects`; in local state mode there is
    // no such directory to walk, because each project keeps its records in its
    // own `.mx`. Every mode (list, json, interactive) would report an empty
    // world and exit 0, so refuse once, here, with the reason.
    if crate::util::state_mode_is_local() {
        return Err("mx master lists the global store; MX_STATE_MODE=local keeps each project's records in <root>/.mx, so there is nothing global to list (run the dashboard from the project instead)".to_string());
    }
    if args.iter().any(|a| a == "--json") {
        print_json(&scan());
        return Ok(0);
    }
    if args.iter().any(|a| a == "--list" || a == "-l") {
        print_list(&scan());
        return Ok(0);
    }
    interactive()
}

/// Clip and pad `text` to exactly `width` display columns. `push_display`
/// sanitises as it walks (escape sequences dropped, tabs expanded), so the
/// text is never built twice and the width it returns is the one to pad to.
fn fit(text: &str, width: usize) -> String {
    let mut out = String::with_capacity(width + 8);
    let used = push_display(&mut out, text, width);
    for _ in used..width {
        out.push(' ');
    }
    out
}

/// Stable identity for a row, so a rescan keeps the cursor on the same item.
fn row_key(groups: &[Group], row: &Row) -> String {
    match row {
        Row::Project(gi) => format!("p:{}", groups[*gi].key.display()),
        Row::Worker(gi, wi) => {
            format!(
                "w:{}#{}",
                groups[*gi].key.display(),
                groups[*gi].workers[*wi].name
            )
        }
    }
}

fn action_for(groups: &[Group], row: &Row) -> Action {
    match row {
        Row::Project(gi) => Action::Dashboard(groups[*gi].root.clone()),
        Row::Worker(gi, wi) => {
            let worker = &groups[*gi].workers[*wi];
            Action::Attach(groups[*gi].root.clone(), worker.name.to_string())
        }
    }
}

/// One line for a row, already padded to `width` and ready to highlight.
fn render_row(groups: &[Group], row: &Row, width: usize) -> String {
    match row {
        Row::Project(gi) => {
            let group = &groups[*gi];
            let text = format!(
                "{}  ({} worker{})  {}",
                group.name(),
                group.workers.len(),
                if group.workers.len() == 1 { "" } else { "s" },
                group.root.display()
            );
            fit(&text, width)
        }
        Row::Worker(gi, wi) => {
            let worker = &groups[*gi].workers[*wi];
            let text = format!(
                "  {}  [{}] {}  {}",
                worker.name,
                worker.harness,
                worker.status_label(),
                worker.task.trim()
            );
            fit(&text, width)
        }
    }
}

/// Replace this process with `mx` acting on the chosen root. The terminal has
/// already been restored by the caller, so the new process starts clean.
fn exec_action(action: &Action) -> Result<i32, String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| format!("cannot find the mx binary: {e}"))?;
    let mut cmd = Command::new(exe);
    match action {
        Action::Dashboard(root) => {
            cmd.arg("--root").arg(root);
        }
        Action::Attach(root, name) => {
            cmd.arg("--root").arg(root).args(["worker", "open", name]);
        }
    }
    let err = cmd.exec();
    Err(format!("cannot launch mx master action: {err}"))
}

/// How often the interactive master re-scans the global store on its own
/// (DB-08), so a snapshot left open does not freeze at spawn time until
/// the user thinks to press `r`. The dashboard re-reads its registry on
/// the same 2 s cadence; master is a handful of projects, so a scan per
/// period is the same order of work.
const MASTER_RESCAN_PERIOD: Duration = Duration::from_secs(2);

/// Whether the periodic re-scan is due at `now` (DB-08): equality counts,
/// so the boundary tick is not starved by the throttle that read it.
fn rescan_due(last_scan: Instant, now: Instant) -> bool {
    now.duration_since(last_scan) >= MASTER_RESCAN_PERIOD
}

/// Whether the terminal size moved since `prev` in a way that invalidates
/// the painted frame (DB-08): any change once a size has been seen. The
/// first observation (`None`) paints a full frame anyway.
fn resized(prev: Option<(usize, usize)>, now: (usize, usize)) -> bool {
    prev.is_some_and(|p| p != now)
}

fn interactive() -> Result<i32, String> {
    let mut groups = scan();
    let mut rows: Vec<Row> = Vec::new();
    let rebuild = |groups: &[Group], rows: &mut Vec<Row>| {
        rows.clear();
        for (gi, group) in groups.iter().enumerate() {
            rows.push(Row::Project(gi));
            for wi in 0..group.workers.len() {
                rows.push(Row::Worker(gi, wi));
            }
        }
    };
    rebuild(&groups, &mut rows);

    let mut term = Terminal::new()?;
    // Input is parsed incrementally: a key sequence split across two
    // reads (ESC then `[A`) is buffered and reassembled instead of the
    // lone ESC being taken for a bare-ESC quit (TUI-03). A genuine lone
    // Esc resolves through the parser's timeout flush on a wait tick.
    let mut parser = KeyParser::default();
    // Selection is tracked by identity, not index, so a rescan that reorders
    // rows keeps the cursor on the same project or worker.
    let mut key = String::new();
    let mut top = 0usize;
    // The frame the dashboard cached for its diff, reused here so an unchanged
    // row is never rewritten: the interactive view paints through the same
    // `tui::paint` diff as the project dashboard rather than clearing and
    // redrawing the whole screen each keystroke.
    let mut painted: Option<tui::Frame> = None;
    let mut out = String::new();
    // DB-08: geometry of the frame currently on screen, and when the
    // snapshot was taken. A resize invalidates `painted` (a frame composed
    // for the old geometry diffs away cells the terminal just revealed,
    // and rows past a shrunken height are never blanked by the diff), so
    // parity with the dashboard (`dashboard/draw.rs::resize`) is a full
    // clear plus a dropped cache. The snapshot re-scans itself on the
    // period above instead of only on `r`.
    let mut last_size: Option<(usize, usize)> = None;
    let mut last_scan = Instant::now();

    // Set when the enter path has already restored the terminal before handing
    // it to the re-executed process: the teardown below must not restore it a
    // second time on the one path where `exec` fails.
    let mut tty_restored = false;
    let result = (|| -> Result<i32, String> {
        loop {
            let (cols, height) = term.size();
            if resized(last_size, (cols, height)) {
                term.clear_screen()
                    .map_err(|e| format!("cannot clear: {e}"))?;
                painted = None;
            }
            last_size = Some((cols, height));
            if rescan_due(last_scan, Instant::now()) {
                groups = scan();
                rebuild(&groups, &mut rows);
                last_scan = Instant::now();
            }
            // Below this the rows cannot carry a name and a task; the dashboard
            // refuses to draw under the same bar instead of writing lines wider
            // than the terminal, which wrap and leave the frame diff repainting
            // cells it thinks it owns.
            const MIN_WIDTH: usize = 20;
            let too_narrow = cols < MIN_WIDTH;
            let width = if too_narrow { cols.max(1) } else { cols };
            let list_height = height.saturating_sub(2).max(1);
            let selected = rows
                .iter()
                .position(|r| row_key(&groups, r) == key)
                .unwrap_or(0);
            if selected < top {
                top = selected;
            }
            if selected >= top + list_height {
                top = selected + 1 - list_height;
            }

            // Compose one frame, row by row, exactly the way the dashboard
            // does: every row is `width` columns so the diff can skip the ones
            // that did not change without leaving stale cells underneath.
            let mut frame = tui::Frame::new(width, height);
            let total: usize = groups.iter().map(|g| g.workers.len()).sum();
            let title = format!(
                "mx master — {} project(s), {} worker(s)",
                groups.len(),
                total
            );
            let lines = frame.rows_mut();
            lines[0] = if too_narrow {
                fit(
                    &format!("mx master needs {MIN_WIDTH} columns (this terminal has {cols})"),
                    width,
                )
            } else {
                fit(&title, width)
            };
            if height >= 2 && !too_narrow {
                if rows.is_empty() {
                    lines[1] = fit("no workers in the global store yet", width);
                } else {
                    for (index, row) in rows.iter().enumerate().take(top + list_height).skip(top) {
                        let text = render_row(&groups, row, width);
                        // The selection bar is the only styling: reverse video
                        // over the full-width row, zero display columns of
                        // escape codes.
                        lines[1 + (index - top)] = if index == selected {
                            format!("\x1b[7m{text}\x1b[0m")
                        } else {
                            text
                        };
                    }
                }
            }
            if height >= 2 {
                lines[height - 1] = fit("up/down move · enter open · r rescan · q/Ctrl-C quit", width);
            }
            // Blank every row the body did not fill, so the frame always covers
            // what the previous one left behind.
            for line in lines.iter_mut() {
                if line.is_empty() {
                    *line = fit("", width);
                }
            }

            out.clear();
            tui::paint(&frame, painted.as_ref(), &mut out);
            if !out.is_empty() {
                term.draw(&out).map_err(|e| e.to_string())?;
            }
            painted = Some(frame);

            // TUI-03/TUI-04 (minimal hook, see submit-result): a wait
            // timeout still ticks the parser so a held lone ESC
            // resolves, and a hung-up tty exits cleanly below instead
            // of redrawing an empty diff forever.
            let ready = term.wait_readable(std::time::Duration::from_millis(500));
            let bytes = if ready { term.read_input() } else { Vec::new() };
            if term.input_closed() {
                return Ok(0);
            }
            let mut keys = parser.push(&bytes);
            if keys.is_empty() {
                keys = parser.flush_expired();
            }
            for k in keys {
                match k {
                    // DB-08: Ctrl-C quits cleanly like `q` (raw mode
                    // delivers it as a key, not SIGINT); returning here
                    // drops the rest of the batch un-dispatched and the
                    // teardown below restores the terminal. The EOF/HUP
                    // exit above (TUI-04) is untouched.
                    Key::Char('q') | Key::Esc | Key::CtrlC => return Ok(0),
                    Key::Char('r') => {
                        groups = scan();
                        rebuild(&groups, &mut rows);
                        last_scan = Instant::now();
                    }
                    Key::Up | Key::Char('k') => {
                        if selected > 0 {
                            key = row_key(&groups, &rows[selected - 1]);
                        }
                    }
                    Key::Down | Key::Char('j') => {
                        if selected + 1 < rows.len() {
                            key = row_key(&groups, &rows[selected + 1]);
                        }
                    }
                    Key::Enter => {
                        if let Some(action) =
                            rows.get(selected).map(|r| action_for(&groups, r))
                        {
                            term.suspend();
                            tty_restored = true;
                            return exec_action(&action);
                        }
                    }
                    _ => {}
                }
            }
        }
    })();
    // Restore the terminal on any exit path that did not already hand it off
    // to the re-executed process.
    if !tty_restored {
        term.suspend();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::display_width;

    #[test]
    fn fit_is_exactly_the_requested_width() {
        assert_eq!(display_width(&fit("hello", 10)), 10);
        assert_eq!(display_width(&fit("hello world", 4)), 4);
        assert_eq!(display_width(&fit("项目名", 10)), 10);
    }

    #[test]
    fn fit_strips_escape_codes() {
        let row = fit("\x1b[31mred\x1b[0m", 8);
        assert!(!row.contains('\x1b'));
        assert_eq!(display_width(&row), 8);
    }

    #[test]
    fn project_root_falls_back_to_the_dir_when_no_ancestor_matches() {
        // A store no ancestor of `dir` maps to: the walk must report `dir`
        // itself, never the filesystem root it ends on.
        let dirs: [&Path; 1] = [Path::new("/nonexistent-mx-probe/a/b")];
        let store = Path::new("/nonexistent-mx-probe/store");
        assert_eq!(project_root(&dirs, store), dirs[0]);
    }

    #[test]
    fn project_root_prefers_a_dir_with_an_ancestor_in_the_store() {
        // Two candidates, one of which cannot name the store at all: the walk
        // must pick the one that can, whatever order they arrive in, so a
        // group's root never depends on the directory enumeration.
        let store = crate::util::project_store_dir(Path::new("/tmp"));
        let stray = Path::new("/nonexistent-mx-probe/zzz");
        let inside = Path::new("/tmp/mx-probe-inside");
        assert_eq!(project_root(&[stray, inside], &store), Path::new("/tmp"));
        assert_eq!(project_root(&[inside, stray], &store), Path::new("/tmp"));
        // No candidate reaches the store: the smallest, not the first.
        assert_eq!(
            project_root(&[stray, Path::new("/nonexistent-mx-probe/aaa")], &store),
            Path::new("/nonexistent-mx-probe/aaa")
        );
    }

    #[test]
    fn resize_only_invalidates_once_a_size_was_seen() {
        // DB-08: the first frame paints in full anyway; every later move
        // (grow or shrink, either axis) must clear + drop the cache.
        assert!(!resized(None, (80, 24)));
        assert!(!resized(Some((80, 24)), (80, 24)));
        assert!(resized(Some((80, 24)), (81, 24)));
        assert!(resized(Some((80, 24)), (80, 23)));
        assert!(resized(Some((80, 24)), (120, 40)));
    }

    #[test]
    fn rescan_is_due_at_the_period_not_before() {
        // DB-08: the boundary tick is due (>=), just inside it is not, and
        // a freshly taken scan is never immediately due again.
        let now = Instant::now();
        let at_bound = now.checked_sub(MASTER_RESCAN_PERIOD).unwrap();
        let inside = now
            .checked_sub(MASTER_RESCAN_PERIOD.checked_sub(Duration::from_millis(1)).unwrap())
            .unwrap();
        assert!(rescan_due(at_bound, now), "equality is due");
        assert!(!rescan_due(inside, now));
        assert!(!rescan_due(now, now));
    }
}
