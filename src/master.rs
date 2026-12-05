//! `mx master` — one screen over every project's workers.
//!
//! The global store (`state_home()/projects/<key>/workers/*.json`) is the one
//! place every project's records live, so a master view reads it directly
//! instead of going through [`crate::registry::list`], which needs a project
//! root it does not have. A record's own `dir` is the worker's working
//! directory, not the project root (`--directory` can point it anywhere), so
//! the store directory is what groups the records and the root is recovered
//! from it.
//!
//! The interactive screen is deliberately simpler than the project dashboard:
//! it lists a snapshot, redraws the whole thing on each key (there are only a
//! handful of rows), and acts by re-executing `mx` against the chosen root, so
//! a project dashboard or a worker attach runs in a fresh process with the
//! right config and socket rather than being rebuilt in place.

use crate::registry::{self, Worker};
use crate::term::Terminal;
use crate::util::{display_safe, project_state_dir, push_display, state_home};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One project and the workers that belong to it.
pub struct Group {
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
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.root.display().to_string())
    }
}

/// Scan the global store and group every record by the project that owns it.
///
/// A record that will not parse is skipped, the same way the registry scan
/// skips a corrupt file: one bad record must not hide every other project.
pub fn scan() -> Vec<Group> {
    let base = state_home().join("projects");
    let mut groups: Vec<Group> = Vec::new();
    let Ok(projects) = fs::read_dir(&base) else {
        return groups;
    };
    for project in projects.flatten() {
        let workers_dir = project.path().join("workers");
        let Ok(files) = fs::read_dir(&workers_dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Ok(worker) = registry::read_record(&path) else {
                continue;
            };
            // The store directory says which project this is; the record's
            // `dir` is only the worker's cwd, so it cannot group anything.
            let key = project.path();
            if let Some(group) = groups.iter_mut().find(|g| g.key == key) {
                group.workers.push(worker);
                continue;
            }
            // Resolved once per project, not once per record.
            let root = project_root(&worker.dir, &key);
            groups.push(Group {
                key,
                root,
                workers: vec![worker],
            });
        }
    }
    for group in &mut groups {
        group
            .workers
            .sort_by(|a, b| (a.created, &a.name).cmp(&(b.created, &b.name)));
    }
    groups.sort_by_key(|g| g.name());
    groups
}

/// The project root a record's project stands for.
///
/// `dir` is the worker's working directory: the project root unless the worker
/// was spawned with `--directory`, which may name any directory. The store
/// directory is what the registry keys on, so walk up from `dir` to the
/// directory whose store is this one. A `dir` outside the project has no such
/// ancestor, and is then all there is to report.
fn project_root(dir: &Path, store: &Path) -> PathBuf {
    let original = dir;
    let mut dir = dir;
    loop {
        if project_state_dir(dir).as_path() == store {
            return dir.to_path_buf();
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            // No ancestor's store matches: `dir` is all there is to report,
            // not the filesystem root the walk happened to end on.
            None => return original.to_path_buf(),
        }
    }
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
            group.name(),
            group.workers.len(),
            group.root.display()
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

/// `mx master --json`: the same data as a single JSON array of projects.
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
            out.push_str(&registry::to_json(worker));
        }
        out.push_str("]}");
    }
    out.push(']');
    println!("{}", out);
}

pub fn run(args: &[String]) -> Result<i32, String> {
    // A flag mx does not know is a usage mistake, not a reason to fall through
    // to the interactive TUI: `mx master --jsn` must fail, not open a screen.
    for arg in args {
        if arg.starts_with('-') && arg != "--json" && arg != "--list" && arg != "-l" {
            return Err(format!(
                "unknown option `{}`\n\n  usage: mx master [--list] [--json]\n  run `mx master --help` for the options mx accepts",
                arg
            ));
        }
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

fn action_for(groups: &[Group], row: &Row) -> Option<Action> {
    match row {
        Row::Project(gi) => Some(Action::Dashboard(groups[*gi].root.clone())),
        Row::Worker(gi, wi) => {
            let worker = &groups[*gi].workers[*wi];
            Some(Action::Attach(
                groups[*gi].root.clone(),
                worker.name.to_string(),
            ))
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
    let exe = std::env::current_exe().map_err(|e| format!("cannot find the mx binary: {}", e))?;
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
    Err(format!("cannot launch mx master action: {}", err))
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
    // Selection is tracked by identity, not index, so a rescan that reorders
    // rows keeps the cursor on the same project or worker.
    let mut key = String::new();
    let mut top = 0usize;

    let result = (|| -> Result<i32, String> {
        loop {
            let (cols, height) = term.size();
            let width = cols.max(20);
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

            let mut frame = String::from("\x1b[2J\x1b[H");
            let total: usize = groups.iter().map(|g| g.workers.len()).sum();
            let title = format!(
                "mx master — {} project(s), {} worker(s)",
                groups.len(),
                total
            );
            frame.push_str(&fit(&title, width));
            frame.push_str("\r\n");
            for (index, row) in rows.iter().enumerate().take(top + list_height).skip(top) {
                let text = render_row(&groups, row, width);
                if index == selected {
                    frame.push_str("\x1b[7m");
                    frame.push_str(&text);
                    frame.push_str("\x1b[0m");
                } else {
                    frame.push_str(&text);
                }
                frame.push_str("\r\n");
            }
            if rows.is_empty() {
                frame.push_str(&fit("no workers in the global store yet", width));
                frame.push_str("\r\n");
            }
            frame.push_str(&fit("up/down move · enter open · r rescan · q quit", width));
            term.draw(&frame).map_err(|e| e.to_string())?;

            if !term.wait_readable(std::time::Duration::from_millis(500)) {
                continue;
            }
            let bytes = term.read_input();
            if bytes.is_empty() {
                continue;
            }
            match bytes[0] {
                b'q' => return Ok(0),
                b'r' => {
                    groups = scan();
                    rebuild(&groups, &mut rows);
                }
                b'k' => {
                    if selected > 0 {
                        key = row_key(&groups, &rows[selected - 1]);
                    }
                }
                b'j' => {
                    if selected + 1 < rows.len() {
                        key = row_key(&groups, &rows[selected + 1]);
                    }
                }
                b'\r' | b'\n' => {
                    if let Some(action) = rows.get(selected).and_then(|r| action_for(&groups, r)) {
                        term.suspend();
                        return exec_action(&action);
                    }
                }
                0x1b => {
                    // Arrow keys arrive as ESC [ A/B; a bare ESC quits.
                    if bytes.len() == 1 {
                        return Ok(0);
                    }
                    if bytes.len() >= 3 && bytes[1] == b'[' {
                        match bytes[2] {
                            b'A' if selected > 0 => {
                                key = row_key(&groups, &rows[selected - 1]);
                            }
                            b'B' if selected + 1 < rows.len() => {
                                key = row_key(&groups, &rows[selected + 1]);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    })();
    // Restore the terminal on any exit path that did not already hand it off
    // to the re-executed process.
    term.suspend();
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
        let dir = Path::new("/nonexistent-mx-probe/a/b");
        let store = Path::new("/nonexistent-mx-probe/store");
        assert_eq!(project_root(dir, store), dir);
    }
}
