use crate::config::Config;
use crate::registry::Worker;
use crate::term::Key;
use crate::util::{display_width, human_age, pad_right, shorten_path, visible_width};
const FG: &str = "\x1b[38;5;252m";
const MUTED: &str = "\x1b[38;5;244m";
const FAINT: &str = "\x1b[38;5;240m";
const ACCENT: &str = "\x1b[38;5;81m";
const GREEN: &str = "\x1b[38;5;114m";
const YELLOW: &str = "\x1b[38;5;221m";
const RED: &str = "\x1b[38;5;203m";
const BLUE: &str = "\x1b[38;5;111m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";
const SEL_BG: &str = "\x1b[48;5;237m";

pub enum Screen {
    Browse,
    New(NewAgentForm),
    ConfirmRestart(String),
    ConfirmKill(String),
    ConfirmDelete(String),
}

pub struct App {
    pub root: std::path::PathBuf,
    pub cfg: Config,
    pub workers: Vec<Worker>,
    pub selected: usize,
    pub screen: Screen,
    pub preview: String,
    pub preview_for: String,
    pub toast: Option<(String, u64)>,
    pub orchestrator: String,
    pub quit: bool,
    /// Last rendered terminal size, so key handling can refuse actions on a
    /// screen that is currently not visible.
    pub size: (usize, usize),
}

pub struct Field {
    pub text: String,
    pub cursor: usize,
}

impl Field {
    fn new(text: &str) -> Self {
        Field {
            text: text.to_string(),
            cursor: text.chars().count(),
        }
    }

    fn insert(&mut self, ch: char) {
        let idx = self.byte_index(self.cursor);
        self.text.insert(idx, ch);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    fn delete(&mut self) {
        if self.cursor >= self.text.chars().count() {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    fn byte_index(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.chars().count());
    }

    fn home(&mut self) {
        self.cursor = 0;
    }

    fn end(&mut self) {
        self.cursor = self.text.chars().count();
    }

    fn clear_line(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    fn kill_word(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let start = self.byte_index(i);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor = i;
    }
}

pub struct NewAgentForm {
    pub name: Field,
    pub task: Field,
    pub harness_idx: usize,
    /// Index into `app.cfg.sandboxes`; 0 is "none" and the profiles follow.
    pub sandbox_idx: usize,
    pub mx_tools: Field,
    pub focus: usize,
    pub error: Option<String>,
}

impl NewAgentForm {
    pub fn new(cfg: &Config) -> Self {
        NewAgentForm {
            name: Field::new(""),
            task: Field::new(""),
            harness_idx: cfg.harness_index(&cfg.general.default_harness),
            sandbox_idx: cfg
                .sandboxes
                .iter()
                .position(|s| s.name == cfg.general.default_sandbox)
                .map(|i| i + 1)
                .unwrap_or(0),
            mx_tools: Field::new(""),
            focus: 0,
            error: None,
        }
    }
}

pub fn screen_id(app: &App) -> u8 {
    match app.screen {
        Screen::Browse => 0,
        Screen::New(_) => 1,
        Screen::ConfirmKill(_) => 2,
        Screen::ConfirmDelete(_) => 3,
        Screen::ConfirmRestart(_) => 4,
    }
}

pub fn render(app: &App, width: usize, height: usize, full_clear: bool) -> String {
    let mut buf = String::with_capacity(width * height * 2 + 256);
    if full_clear {
        buf.push_str("\x1b[2J");
    }
    buf.push_str("\x1b[?25l");
    if width < 48 || height < 12 {
        buf.push_str("\x1b[H\x1b[2J");
        let row = 2.min(height.max(1));
        let msg = clip_text(
            &format!("need 48x12, got {}x{}", width, height),
            width.saturating_sub(2),
        );
        buf.push_str(&format!("\x1b[{};1H{}{}{}", row, BOLD, msg, RESET));
        return buf;
    }
    draw_header(&mut buf, app, width);
    let body_top = 3;
    let footer_top = height - 1;
    let body_height = footer_top.saturating_sub(body_top);
    if body_height >= 6 {
        let list_width = (width * 46 / 100).max(34).min(width.saturating_sub(30));
        draw_agents(&mut buf, app, 1, body_top, list_width, body_height);
        draw_preview(
            &mut buf,
            app,
            list_width + 3,
            body_top,
            width.saturating_sub(list_width + 4),
            body_height,
        );
    }
    match &app.screen {
        Screen::Browse => {}
        Screen::New(form) => draw_new_form(&mut buf, app, form, width, height),
        Screen::ConfirmRestart(name) => draw_restart_confirm(&mut buf, name, width, height),
        Screen::ConfirmKill(name) => draw_confirm(&mut buf, name, width, height),
        Screen::ConfirmDelete(name) => draw_delete_confirm(&mut buf, name, width, height),
    }
    // Footer last: modals dim the whole screen, so the key bar and toast must
    // be painted after their background.
    draw_footer(&mut buf, app, width, height);
    buf
}

fn draw_header(buf: &mut String, app: &App, width: usize) {
    let dark = "\x1b[48;5;235m";
    let right = if app.orchestrator.is_empty() {
        format!("{}workers {}{}", MUTED, app.workers.len(), RESET)
    } else {
        format!("{}orchestrator {}{}", MUTED, app.orchestrator, RESET)
    };
    let right_w = visible_width(&right);
    let reserved = if width > right_w + 34 { right_w + 4 } else { 4 };
    let path_room = width.saturating_sub(18 + reserved);
    let line = format!(
        "{}  {}{}multiplexeur{}  {}{}{}",
        dark,
        BOLD,
        ACCENT,
        RESET,
        MUTED,
        shorten_path(&app.root.display().to_string(), path_room),
        RESET
    );
    buf.push_str(&format!("\x1b[1;1H{}\x1b[K", fill_line(&line, width, dark)));
    if width > right_w + 34 {
        buf.push_str(&format!(
            "\x1b[1;{}H{}{}{}",
            width - right_w + 1,
            dark,
            right,
            RESET
        ));
    }
    buf.push_str("\x1b[2;1H");
    buf.push_str(&format!("{}{}{}", FAINT, "─".repeat(width), RESET));
}

fn footer_keys(app: &App, width: usize) -> &'static str {
    let full = match &app.screen {
        Screen::Browse => {
            "j/k move  enter jump  n new  r restart  d done  p pause  x kill  X delete  q quit"
        }
        Screen::New(_) => "tab field  h/l harness  enter create  esc cancel",
        Screen::ConfirmRestart(_) => "y restart  esc cancel",
        Screen::ConfirmKill(_) => "y confirm  esc cancel",
        Screen::ConfirmDelete(_) => "y delete permanently  esc cancel",
    };
    if display_width(full) + 2 <= width {
        return full;
    }
    match &app.screen {
        Screen::Browse if width >= 40 => "j/k  enter  n  x  X  q",
        Screen::Browse if width >= 24 => "j/k  enter  n  q",
        Screen::Browse => "j/k n q",
        Screen::New(_) if width >= 24 => "tab  enter  esc",
        Screen::New(_) => "enter esc",
        Screen::ConfirmRestart(_) | Screen::ConfirmKill(_) | Screen::ConfirmDelete(_) => "y  esc",
    }
}

fn draw_footer(buf: &mut String, app: &App, width: usize, height: usize) {
    let line_no = height;
    // A toast shares the bottom line: reserve room for it before choosing the
    // key bar variant, otherwise a long bar hides the message.
    let reserved = if app.toast.is_some() {
        width.saturating_sub(width / 3).max(24)
    } else {
        width
    };
    let keys = footer_keys(app, reserved);
    let bar = format!(
        "{}{}{}",
        "\x1b[48;5;235m",
        pad_right(&format!(" {}", keys), width),
        RESET
    );
    buf.push_str(&format!("\x1b[{};1H{}{}", line_no, bar, RESET));
    if let Some((msg, _)) = &app.toast {
        let keys_w = display_width(keys) + 1;
        let avail = width.saturating_sub(keys_w + 2);
        if avail >= 6 {
            let msg = clip_text(msg, avail.saturating_sub(2));
            let text = format!(" {} ", msg);
            let w = display_width(&text);
            if w <= avail {
                buf.push_str(&format!(
                    "\x1b[{};{}H{}{}{}{}",
                    line_no,
                    width + 1 - w,
                    "\x1b[48;5;238m",
                    FG,
                    text,
                    RESET
                ));
            }
        }
    }
}

fn fill_line(styled: &str, width: usize, bg: &str) -> String {
    let used = visible_width(styled);
    let mut out = String::with_capacity(styled.len() + 16);
    out.push_str(styled);
    if used < width {
        out.push_str(bg);
        out.push_str(&" ".repeat(width - used));
    }
    out.push_str(RESET);
    out
}

/// One terminal row that tracks the visible width of styled text.
struct Line {
    text: String,
    used: usize,
    width: usize,
}

impl Line {
    fn new(width: usize) -> Line {
        Line {
            text: String::new(),
            used: 0,
            width,
        }
    }

    fn push(&mut self, style: &str, text: &str) {
        // Every caller may pass external data (names, tasks, paths, config).
        // Sanitise here so no caller can inject escape sequences.
        let safe = crate::util::display_safe(text, false);
        if self.used >= self.width || safe.is_empty() {
            return;
        }
        let clipped = clip_text(&safe, self.width - self.used);
        if clipped.is_empty() {
            return;
        }
        self.text.push_str(style);
        self.text.push_str(&clipped);
        self.used += display_width(&clipped);
    }

    fn spaces(&mut self, n: usize) {
        let n = n.min(self.width.saturating_sub(self.used));
        if n == 0 {
            return;
        }
        self.text.push_str(&" ".repeat(n));
        self.used += n;
    }

    fn finish(mut self, bg: &str) -> String {
        if self.used < self.width {
            self.text.push_str(bg);
            self.text.push_str(&" ".repeat(self.width - self.used));
        }
        self.text.push_str(RESET);
        self.text
    }
}

fn place(buf: &mut String, row: usize, col: usize, line: String) {
    buf.push_str(&format!("\x1b[{};{}H{}", row, col, line));
}

fn clear_row(buf: &mut String, row: usize, col: usize, width: usize) {
    buf.push_str(&format!(
        "\x1b[{};{}H{}{}\x1b[K",
        row,
        col,
        " ".repeat(width),
        RESET
    ));
}

fn draw_agents(buf: &mut String, app: &App, x: usize, y: usize, width: usize, height: usize) {
    let mut row = y;
    let mut title = Line::new(width);
    title.push(BOLD, "WORKERS");
    title.push(FAINT, &format!("  {}", app.workers.len()));
    let mut teams: Vec<&str> = app
        .workers
        .iter()
        .map(|w| w.objective.as_str())
        .filter(|name| !name.is_empty())
        .collect();
    teams.sort_unstable();
    teams.dedup();
    if !teams.is_empty() {
        title.push(FAINT, &format!("  ·  {}", teams.len()));
        title.push(FAINT, if teams.len() == 1 { " objective" } else { " objectives" });
    }
    place(buf, row, x, title.finish(""));
    row += 1;

    let visible = height.saturating_sub(3).max(1);
    if app.workers.is_empty() {
        if row < y + height {
            let mut line = Line::new(width);
            line.push(MUTED, "  press n to start a worker session");
            place(buf, row + 1, x, line.finish(""));
        }
        return;
    }
    let selected = app.selected.min(app.workers.len() - 1);
    let rows = tree_rows(&app.workers);
    let start = selected
        .saturating_sub(visible / 2)
        .min(app.workers.len().saturating_sub(visible));
    for (i, agent) in app.workers.iter().enumerate().skip(start) {
        if row + 1 >= y + height {
            break;
        }
        let is_sel = i == selected;
        let bg = if is_sel { SEL_BG } else { "" };
        let (dot, color) = status_style(agent.status_label());
        let right = format!("{} · {}", agent.harness, human_age(agent.updated));
        let right_w = display_width(&right);
        let mut line = Line::new(width);
        let row_info = rows.get(i);
        let depth = row_info.map(|r| r.depth).unwrap_or(0);
        let is_last = row_info.map(|r| r.is_last).unwrap_or(true);
        line.push(bg, " ");
        // Draw one guide column per ancestor level, then a single elbow for
        // this row. U+2502/U+2514 render cleanly even in narrow panes.
        if depth > 0 {
            let mut guides = String::new();
            if let Some(info) = row_info {
                for continues in info.guides.iter() {
                    guides.push_str(if *continues { "│  " } else { "   " });
                }
            }
            guides.push_str(if is_last { "└─ " } else { "├─ " });
            line.push(&format!("{}{}", bg, FAINT), &guides);
        }
        line.push(color, dot);
        line.push(bg, " ");
        let reserved = right_w + 3;
        let name = clip_text(&agent.name, width.saturating_sub(reserved + 2));
        line.push(&format!("{}{}", bg, if is_sel { BOLD } else { "" }), &name);
        line.spaces(line.width.saturating_sub(line.used + reserved));
        line.push(&format!("{}{}", bg, FAINT), &right);
        line.push(bg, " ");
        place(buf, row, x, line.finish(bg));
        row += 1;
        if is_sel {
            let task = if agent.task.is_empty() {
                "waiting for input".to_string()
            } else {
                agent.task.lines().next().unwrap_or("").to_string()
            };
            let mut line = Line::new(width);
            line.push(SEL_BG, "  ");
            line.push(&format!("{}{}", SEL_BG, FAINT), &task);
            place(buf, row, x, line.finish(SEL_BG));
            row += 1;
        }
    }
    if app.workers.len() > visible {
        let counter = format!("{}/{}", selected + 1, app.workers.len());
        let mut line = Line::new(width);
        line.spaces(width.saturating_sub(display_width(&counter)));
        line.push(FAINT, &counter);
        place(buf, y + height - 1, x, line.finish(""));
    }
    // Remove rows left over after the list shrinks (kill/delete).
    while row < y + height {
        clear_row(buf, row, x, width);
        row += 1;
    }
}

/// For each worker, the ancestor chain, whether it is the last child at each
/// level, and whether it is the last child of its own parent.
struct TreeRow {
    depth: usize,
    /// One bool per ancestor level: true when that ancestor still has a
    /// sibling after it, so its guide column must continue.
    guides: Vec<bool>,
    is_last: bool,
}

fn tree_rows(workers: &[crate::registry::Worker]) -> Vec<TreeRow> {
    let has_next_sibling = |name: &str| -> bool {
        let Some(pos) = workers.iter().position(|w| w.name == name) else {
            return false;
        };
        let parent = workers[pos].parent.clone();
        workers[pos + 1..].iter().any(|w| w.parent == parent)
    };
    workers
        .iter()
        .map(|worker| {
            let mut chain = Vec::new();
            let mut current = worker.clone();
            let mut guard = 0;
            while !current.parent.is_empty() && guard < 32 {
                let Some(parent) = workers.iter().find(|w| w.name == current.parent) else {
                    break;
                };
                chain.push(parent.name.clone());
                current = parent.clone();
                guard += 1;
            }
            chain.reverse();
            let guides = chain.iter().map(|name| has_next_sibling(name)).collect();
            let depth = chain.len();
            let is_last = !has_next_sibling(&worker.name);
            TreeRow {
                depth,
                guides,
                is_last,
            }
        })
        .collect()
}

fn draw_preview(buf: &mut String, app: &App, x: usize, y: usize, width: usize, height: usize) {
    let bottom = y + height;
    if bottom <= y || width < 8 {
        return;
    }
    let Some(agent) = app
        .workers
        .get(app.selected.min(app.workers.len().saturating_sub(1)))
    else {
        let mut title = Line::new(width);
        title.push(FAINT, &"─".repeat(width));
        place(buf, y, x, title.finish(""));
        let hints = [
            "  Start an isolated harness session.",
            "",
            "  Each agent gets its own tmux session,",
            "  working directory and status.",
            "",
            "  n    new worker",
            "  j/k  move",
            "  enter jump into the session",
            "  q    quit",
            "",
            "  Configure harnesses in .multiplexeur/config.toml",
        ];
        for (i, hint) in hints.iter().enumerate() {
            let row = y + 1 + i;
            if row >= bottom {
                break;
            }
            let mut line = Line::new(width);
            line.push(if i == 1 { FG } else { MUTED }, hint);
            place(buf, row, x, line.finish(""));
        }
        return;
    };

    let (dot, color) = status_style(agent.status_label());
    let mut line = Line::new(width);
    line.push(BOLD, &agent.name);
    line.push("", "  ");
    line.push(color, dot);
    line.push(color, &format!(" {}", agent.status_label()));
    place(buf, y, x, line.finish(""));

    let mut row = y + 2;
    let mut output_end = row;
    if row + 2 < bottom {
        let mut meta = Line::new(width);
        meta.push(MUTED, "harness ");
        meta.push(FG, &agent.harness);
        meta.push(FAINT, "  ·  ");
        meta.push(MUTED, "age ");
        meta.push(FG, &human_age(agent.created));
        place(buf, row, x, meta.finish(""));
        row += 1;
        let mut dir = Line::new(width);
        dir.push(MUTED, "dir ");
        dir.push(BLUE, &agent.dir.display().to_string());
        place(buf, row, x, dir.finish(""));
        row += 1;
        let mut session = Line::new(width);
        session.push(MUTED, "tmux ");
        session.push(FAINT, &agent.session);
        place(buf, row, x, session.finish(""));
        row += 1;
        if !agent.objective.is_empty() {
            let mut objective = Line::new(width);
            objective.push(MUTED, "objective ");
            objective.push(FG, &agent.objective);
            place(buf, row, x, objective.finish(""));
            row += 1;
        }
        // Only worth a row when the worker actually restricts one of them.
        if !agent.sandbox.is_empty() || agent.mx_tools.is_some() {
            let mut limits = Line::new(width);
            limits.push(MUTED, "sandbox ");
            limits.push(
                FG,
                if agent.sandbox.is_empty() {
                    "none"
                } else {
                    &agent.sandbox
                },
            );
            limits.push(FAINT, "  ·  ");
            limits.push(MUTED, "tools ");
            limits.push(
                FG,
                &agent
                    .mx_tools
                    .as_ref()
                    .map(|names| {
                        if names.is_empty() {
                            "none".to_string()
                        } else {
                            names.join(",")
                        }
                    })
                    .unwrap_or_else(|| "all".to_string()),
            );
            place(buf, row, x, limits.finish(""));
        }
        row += 1;
    }

    let task = if agent.task.trim().is_empty() {
        "No task yet — jump in and start working.".to_string()
    } else {
        agent.task.clone()
    };
    let task_limit = bottom.saturating_sub(4);
    for part in wrap(&task, width) {
        if row >= task_limit {
            break;
        }
        let mut line = Line::new(width);
        line.push(FG, &part);
        place(buf, row, x, line.finish(""));
        row += 1;
    }
    if row + 2 < bottom {
        let divider = row + 1;
        let mut line = Line::new(width);
        line.push(FAINT, "─ live output ");
        line.spaces(width.saturating_sub(line.used));
        place(buf, divider, x, line.finish(""));
        let mut prow = divider + 1;
        let output_lines: Vec<&str> = app.preview.lines().collect();
        let available = bottom.saturating_sub(prow + 2);
        let start = output_lines.len().saturating_sub(available);
        for text in output_lines.iter().skip(start) {
            if prow >= bottom.saturating_sub(2) {
                break;
            }
            let mut line = Line::new(width);
            line.push(FG, text);
            place(buf, prow, x, line.finish(""));
            prow += 1;
        }
        output_end = prow;
    }
    // Erase rows the previous frame left below the output.
    let mut clear = output_end.max(row + 1);
    while clear < bottom.saturating_sub(1) {
        clear_row(buf, clear, x, width);
        clear += 1;
    }
    let mut hint = Line::new(width);
    hint.push(FAINT, "enter");
    hint.push(MUTED, " jump into session   ");
    hint.push(
        FAINT,
        if app.preview_for == agent.session {
            "refreshing every 2s"
        } else {
            "loading preview"
        },
    );
    place(buf, bottom - 1, x, hint.finish(""));
}

fn draw_new_form(buf: &mut String, app: &App, form: &NewAgentForm, width: usize, height: usize) {
    // The form grew two rows for sandbox and mx tools; below this the info
    // line and the error line would overlap the border.
    if height < 21 || width < 50 {
        dim_background(buf, width, height);
        let mut line = Line::new(width.saturating_sub(4));
        line.push(
            YELLOW,
            "terminal too small for the new-worker form (need 50x21)",
        );
        place(buf, height / 2, 3, line.finish(""));
        let mut hint = Line::new(width.saturating_sub(4));
        hint.push(FAINT, "esc cancel");
        place(buf, (height / 2 + 2).min(height), 3, hint.finish(""));
        return;
    }
    let w = 78.min(width.saturating_sub(4)).max(50);
    let h = 19;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    let bg = "\x1b[48;5;236m";
    dim_background(buf, width, height);
    draw_box(buf, x, y, w, h);
    let ix = x + 2;
    let iw = w.saturating_sub(4);
    let field_w = iw.saturating_sub(11);
    let Some(harness) = app.cfg.harnesses.get(form.harness_idx) else {
        let mut line = Line::new(iw);
        line.push(&format!("{}{}", bg, RED), "No harness is configured.");
        place(buf, y + 2, ix, line.finish(bg));
        let mut hint = Line::new(iw);
        hint.push(
            &format!("{}{}", bg, FAINT),
            "esc close   edit .multiplexeur/config.toml",
        );
        place(buf, y + h - 2, ix, hint.finish(bg));
        return;
    };

    let mut header = Line::new(iw);
    header.push(&format!("{}{}", bg, ACCENT), "+");
    header.push(&format!("{}{}", bg, BOLD), " new worker");
    header.push(&format!("{}{}", bg, MUTED), "   isolated harness session");
    place(buf, y + 1, ix, header.finish(bg));

    let labels = ["name", "harness", "sandbox", "task", "mx tools"];
    for (idx, label) in labels.iter().enumerate() {
        let fy = y + 3 + idx * 2;
        let focused = form.focus == idx;
        let mut lab = Line::new(9);
        lab.push(
            &format!("{}{}", bg, if focused { ACCENT } else { MUTED }),
            label,
        );
        place(buf, fy, ix, lab.finish(bg));

        let vx = ix + 10;
        match idx {
            0 => draw_field(buf, &form.name, fy, vx, field_w, focused, "reviewer"),
            1 => {
                let mut value = Line::new(field_w);
                value.push(&format!("{}{}", bg, FG), &harness.label);
                value.push(
                    &format!("{}{}", bg, FAINT),
                    &format!("  ({})", harness.command),
                );
                place(buf, fy, vx, value.finish(bg));
                if focused {
                    let mut arrows = Line::new(field_w);
                    arrows.spaces(field_w.saturating_sub(3));
                    arrows.push(&format!("{}{}", bg, ACCENT), "◀▶");
                    place(buf, fy + 1, vx, arrows.finish(bg));
                }
            }
            2 => {
                // Index 0 is "no sandbox"; the configured profiles follow.
                let name = form
                    .sandbox_idx
                    .checked_sub(1)
                    .and_then(|i| app.cfg.sandboxes.get(i))
                    .map(|s| s.name.clone());
                let mut value = Line::new(field_w);
                match &name {
                    Some(name) => value.push(&format!("{}{}", bg, FG), name),
                    None => value.push(&format!("{}{}", bg, FAINT), "none"),
                }
                if app.cfg.sandboxes.is_empty() {
                    value.push(
                        &format!("{}{}", bg, FAINT),
                        "  (add [sandboxes.NAME])",
                    );
                } else if focused {
                    value.push(&format!("{}{}", bg, ACCENT), "  ◀▶");
                }
                place(buf, fy, vx, value.finish(bg));
            }
            3 => draw_field(
                buf,
                &form.task,
                fy,
                vx,
                field_w,
                focused,
                "what should it work on?",
            ),
            _ => draw_field(
                buf,
                &form.mx_tools,
                fy,
                vx,
                field_w,
                focused,
                "all, parent-only, none, or a list",
            ),
        }
    }

    let info = match form.focus {
        1 => format!(
            "harnesses: {}",
            app.cfg
                .harnesses
                .iter()
                .map(|h| h.name.as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        2 => format!(
            "sandboxes: {}",
            if app.cfg.sandboxes.is_empty() {
                "none configured".to_string()
            } else {
                app.cfg
                    .sandboxes
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            }
        ),
        4 => "mx tools: blank inherits from the parent; parent-only = message_parent".to_string(),
        _ => format!(
            "starts {} in a new tmux session · leave task empty to open it interactively",
            harness.label
        ),
    };
    for (offset, part) in wrap(&info, iw).into_iter().take(2).enumerate() {
        let mut line = Line::new(iw);
        line.push(&format!("{}{}", bg, FAINT), &part);
        place(buf, y + 13 + offset, ix, line.finish(bg));
    }

    if let Some(err) = &form.error {
        let mut line = Line::new(iw);
        line.push(&format!("{}{}", bg, RED), err);
        place(buf, y + 16, ix, line.finish(bg));
    }

    let mut actions = Line::new(iw);
    actions.push(
        &format!("{}{}", bg, FAINT),
        "tab next   shift-tab back   enter create   esc cancel",
    );
    place(buf, y + h - 2, ix, actions.finish(bg));
}

fn draw_field(
    buf: &mut String,
    field: &Field,
    y: usize,
    x: usize,
    width: usize,
    focused: bool,
    placeholder: &str,
) {
    let bg = "\x1b[48;5;236m";
    let mut line = Line::new(width);
    if field.text.is_empty() && !focused {
        line.push(&format!("{}{}", bg, FAINT), placeholder);
        place(buf, y, x, line.finish(bg));
        return;
    }
    let chars: Vec<char> = field.text.chars().collect();
    let cursor = field.cursor.min(chars.len());
    // Scroll by columns, not characters: a CJK or emoji glyph occupies two
    // cells, so a character count would push the cursor off-screen.
    // Walk backwards once, accumulating columns, instead of remeasuring the
    // whole prefix each time the start moves (quadratic on long tasks).
    let mut start = cursor;
    let mut used = 0usize;
    let budget = width.saturating_sub(1);
    while start > 0 {
        let w = crate::util::char_width(chars[start - 1]);
        if used + w > budget {
            break;
        }
        used += w;
        start -= 1;
    }
    let before: String = chars[start..cursor].iter().collect();
    let cur = chars.get(cursor).copied().unwrap_or(' ').to_string();
    let rest: String = chars
        .iter()
        .skip(cursor + usize::from(cursor < chars.len()))
        .take(width)
        .collect();
    line.push(&format!("{}{}", bg, FG), &before);
    if focused {
        line.push(&format!("{}{}", bg, "\x1b[7m"), &cur);
        line.push(&format!("{}{}", bg, "\x1b[27m"), &rest);
    } else {
        line.push(&format!("{}{}", bg, FG), &cur);
        line.push(&format!("{}{}", bg, FG), &rest);
    }
    place(buf, y, x, line.finish(bg));
}

fn clip_text(s: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        if ch.is_control() {
            continue;
        }
        let w = crate::util::char_width(ch);
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with(screen: Screen) -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: Config::default(),
            workers: Vec::new(),
            selected: 0,
            screen,
            preview: String::new(),
            preview_for: String::new(),
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
        }
    }

    #[test]
    fn full_clear_resets_the_screen() {
        let app = app_with(Screen::Browse);
        let frame = render(&app, 80, 24, true);
        assert!(
            frame.contains("\x1b[2J"),
            "a view change must clear the screen"
        );
        assert!(!render(&app, 80, 24, false).contains("\x1b[2J"));
    }

    #[test]
    fn place_never_erases_beyond_the_written_text() {
        let mut buf = String::new();
        place(&mut buf, 4, 3, "short".to_string());
        assert_eq!(buf, "\x1b[4;3Hshort");
        let mut clear = String::new();
        clear_row(&mut clear, 4, 3, 5);
        assert!(clear.ends_with("\x1b[K"));
    }

    #[test]
    fn overlays_have_their_own_screen_id() {
        let app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
        assert_eq!(screen_id(&app), 1);
        assert_eq!(screen_id(&app_with(Screen::Browse)), 0);
    }

    #[test]
    fn external_strings_cannot_inject_escape_sequences() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "evil".to_string(),
            harness: "omp".to_string(),
            task: "x\x1b[2Jy\u{9b}2J".to_string(),
            dir: std::path::PathBuf::from("/tmp/\x1b]8;;http://x\x07"),
            session: "mx-evil".to_string(),
            created: 0,
            updated: 0,
            status: "running".to_string(),
            orchestrator: String::new(),
            parent: String::new(),
            depth: 0,
            socket: String::new(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: String::new(),
            mx_tools: None,
            objective: String::new(),
        });
        let frame = render(&app, 100, 30, false);
        // Our own styling uses ESC, so look for the injected payloads only.
        assert!(!frame.contains("\x1b[2J"), "CSI injection survived");
        assert!(!frame.contains("\u{9b}"), "C1 CSI injection survived");
        assert!(!frame.contains("http://x"), "OSC payload survived");
        assert!(!frame.contains("\x07"), "BEL survived");
    }

    #[test]
    fn task_is_visible_at_common_heights() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "w".to_string(),
            harness: "omp".to_string(),
            task: "visible task text".to_string(),
            dir: std::path::PathBuf::from("/tmp"),
            session: "mx-w".to_string(),
            created: 0,
            updated: 0,
            status: "running".to_string(),
            orchestrator: String::new(),
            parent: String::new(),
            depth: 0,
            socket: String::new(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: String::new(),
            mx_tools: None,
            objective: String::new(),
        });
        for height in [18, 19, 20, 24] {
            let frame = render(&app, 100, height, false);
            assert!(
                frame.contains("visible task text"),
                "task missing at height {height}"
            );
        }
    }

    #[test]
    fn a_worker_shows_the_objective_it_belongs_to() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "w".to_string(),
            harness: "omp".to_string(),
            task: "x".to_string(),
            dir: std::path::PathBuf::from("/tmp"),
            session: "mx-w".to_string(),
            created: 0,
            updated: 0,
            status: "running".to_string(),
            orchestrator: String::new(),
            parent: String::new(),
            depth: 0,
            socket: String::new(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: String::new(),
            mx_tools: None,
            objective: "de-risk-mx".to_string(),
        });
        let frame = render(&app, 100, 30, false);
        // Styling splits the label from the slug, so assert on the parts.
        assert!(
            frame.contains("objective ") && frame.contains("de-risk-mx"),
            "the preview must name the shared objective\n{frame}"
        );
        let plain = strip_escapes(&frame);
        assert!(
            plain.contains("1 objective"),
            "the list header must count the objectives\n{plain}"
        );
    }

    /// Drop SGR/CSI sequences so a test can assert on what a human reads.
    fn strip_escapes(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch != '\x1b' {
                out.push(ch);
                continue;
            }
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
        out
    }

    #[test]
    fn toast_survives_narrow_terminals() {
        let mut app = app_with(Screen::Browse);
        app.toast = Some(("saved".to_string(), 0));
        for width in [60, 80, 120] {
            let frame = render(&app, width, 24, false);
            assert!(
                frame.contains("saved") || frame.contains("av"),
                "toast missing at width {width}\n{frame}"
            );
        }
    }

    #[test]
    fn wrap_preserves_indentation() {
        let lines = wrap("  fn main() {\n    run();\n  }", 40);
        assert_eq!(lines, vec!["  fn main() {", "    run();", "  }"]);
    }

    #[test]
    fn delete_shortcut_asks_for_confirmation() {
        let agent = crate::registry::Worker {
            name: "old".to_string(),
            harness: "claude".to_string(),
            task: "t".to_string(),
            dir: std::path::PathBuf::from("/tmp"),
            session: "mx-old".to_string(),
            created: 0,
            updated: 0,
            status: "done".to_string(),
            orchestrator: String::new(),
            parent: String::new(),
            depth: 0,
            socket: String::new(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: String::new(),
            mx_tools: None,
            objective: String::new(),
        };
        let mut app = app_with(Screen::Browse);
        app.workers.push(agent);
        assert!(matches!(
            handle_key(&mut app, Key::Char('X')),
            Some(Action::None)
        ));
        assert!(matches!(app.screen, Screen::ConfirmDelete(ref n) if n == "old"));
        assert!(matches!(handle_key(&mut app, Key::Esc), None));
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn delete_confirmation_emits_delete_action() {
        let mut app = app_with(Screen::ConfirmDelete("old".to_string()));
        let action = handle_key(&mut app, Key::Char('y'));
        assert!(matches!(action, Some(Action::Delete(ref n)) if n == "old"));
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn restart_shortcut_asks_for_confirmation() {
        let agent = crate::registry::Worker {
            name: "old".to_string(),
            harness: "claude".to_string(),
            task: "t".to_string(),
            dir: std::path::PathBuf::from("/tmp"),
            session: "mx-old".to_string(),
            created: 0,
            updated: 0,
            status: "done".to_string(),
            orchestrator: String::new(),
            parent: String::new(),
            depth: 0,
            socket: String::new(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: String::new(),
            mx_tools: None,
            objective: String::new(),
        };
        let mut app = app_with(Screen::Browse);
        app.workers.push(agent);
        assert!(matches!(
            handle_key(&mut app, Key::Char('r')),
            Some(Action::None)
        ));
        assert!(matches!(app.screen, Screen::ConfirmRestart(ref n) if n == "old"));
        assert!(handle_key(&mut app, Key::Esc).is_none());
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn restart_confirmation_emits_restart_action() {
        let mut app = app_with(Screen::ConfirmRestart("old".to_string()));
        let action = handle_key(&mut app, Key::Char('y'));
        assert!(matches!(action, Some(Action::Restart(ref n)) if n == "old"));
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn restart_confirm_renders_without_touching_the_action() {
        let app = app_with(Screen::ConfirmRestart("old".to_string()));
        let frame = render(&app, 100, 30, true);
        assert!(frame.contains("Restart"));
        assert!(frame.contains("old"));
    }

    #[test]
    fn tiny_screen_blocks_destructive_actions() {
        let mut app = app_with(Screen::ConfirmDelete("old".to_string()));
        app.size = (40, 10);
        assert!(handle_key(&mut app, Key::Char('y')).is_none());
        assert!(matches!(app.screen, Screen::ConfirmDelete(_)));
    }

    #[test]
    fn form_blocks_spawn_when_not_renderable() {
        let mut app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
        app.size = (60, 15);
        if let Screen::New(form) = &mut app.screen {
            form.name.text = "agent".to_string();
            form.name.cursor = 5;
        }
        assert!(handle_key(&mut app, Key::Enter).is_none());
        assert!(matches!(app.screen, Screen::New(_)));
    }

    #[test]
    fn form_shows_sandbox_and_tool_rows() {
        let mut cfg = Config::default();
        cfg.sandboxes.push(crate::config::Sandbox {
            name: "strict".into(),
            command: "bwrap".into(),
            read_only: vec!["/".into()],
            writable: vec!["{dir}".into()],
            network: crate::config::NetworkMode::Shared,
            allow_domains: Vec::new(),
            devices: true,
            unshare_user: false,
            unshare_cgroup: false,
            mask_sockets: true,
            protect_repo: true,
            extra_args: vec![],
        });
        let mut app = app_with(Screen::New(NewAgentForm::new(&cfg)));
        // `app_with` starts from the default config; the form reads profiles
        // from the app, not from the screen.
        app.cfg = cfg;
        if let Screen::New(form) = &mut app.screen {
            form.sandbox_idx = 1;
        }
        let frame = render(&app, 100, 30, true);
        for label in ["sandbox", "mx tools", "strict", "parent-only"] {
            assert!(frame.contains(label), "{label} missing from the form");
        }
    }

    #[test]
    fn choosing_no_sandbox_is_an_explicit_none() {
        let mut cfg = Config::default();
        cfg.sandboxes.push(crate::config::Sandbox {
            name: "strict".into(),
            command: "bwrap".into(),
            read_only: vec!["/".into()],
            writable: vec!["{dir}".into()],
            network: crate::config::NetworkMode::Shared,
            allow_domains: Vec::new(),
            devices: true,
            unshare_user: false,
            unshare_cgroup: false,
            mask_sockets: true,
            protect_repo: true,
            extra_args: vec![],
        });
        let mut app = app_with(Screen::New(NewAgentForm::new(&cfg)));
        app.cfg = cfg;
        app.size = (100, 30);
        if let Screen::New(form) = &mut app.screen {
            form.name.text = "agent".into();
            form.name.cursor = 5;
            form.sandbox_idx = 0;
        }
        let action = handle_key(&mut app, Key::CtrlS);
        match action {
            Some(Action::Spawn { sandbox, mx_tools, .. }) => {
                assert_eq!(sandbox.as_deref(), Some("none"));
                assert!(mx_tools.is_none());
            }
            _ => panic!("expected a spawn action"),
        }
    }
}

fn draw_confirm(buf: &mut String, name: &str, width: usize, height: usize) {
    let w = 60.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    let bg = "\x1b[48;5;236m";
    dim_background(buf, width, height);
    draw_box(buf, x, y, w, h);
    let ix = x + 2;
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(&format!("{}{}", bg, BOLD), &format!("Close {}?", name));
    place(buf, y + 2, ix, title.finish(bg));
    let mut body = Line::new(iw);
    body.push(
        &format!("{}{}", bg, MUTED),
        "The tmux session is killed. History stays listed.",
    );
    place(buf, y + 4, ix, body.finish(bg));
    let mut actions = Line::new(iw);
    actions.push(&format!("{}{}", bg, GREEN), "y");
    actions.push(&format!("{}{}", bg, MUTED), " close   ");
    actions.push(&format!("{}{}", bg, FG), "esc");
    actions.push(&format!("{}{}", bg, MUTED), " cancel");
    place(buf, y + 6, ix, actions.finish(bg));
}

fn draw_restart_confirm(buf: &mut String, name: &str, width: usize, height: usize) {
    let w = 68.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    let bg = "\x1b[48;5;236m";
    dim_background(buf, width, height);
    draw_box(buf, x, y, w, h);
    let ix = x + 2;
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(&format!("{}{}", bg, YELLOW), "Restart ");
    title.push(&format!("{}{}", bg, BOLD), name);
    title.push(&format!("{}{}", bg, YELLOW), "?");
    place(buf, y + 2, ix, title.finish(bg));
    let body_lines = wrap(
        "The current tmux session is closed and the harness starts again from its task.",
        iw,
    );
    for (offset, part) in body_lines.iter().take(2).enumerate() {
        let mut body = Line::new(iw);
        body.push(&format!("{}{}", bg, MUTED), part);
        place(buf, y + 4 + offset, ix, body.finish(bg));
    }
    let mut actions = Line::new(iw);
    actions.push(&format!("{}{}", bg, GREEN), "y");
    actions.push(&format!("{}{}", bg, MUTED), " restart   ");
    actions.push(&format!("{}{}", bg, FG), "esc");
    actions.push(&format!("{}{}", bg, MUTED), " cancel");
    place(buf, y + h - 3, ix, actions.finish(bg));
}

fn draw_delete_confirm(buf: &mut String, name: &str, width: usize, height: usize) {
    let w = 74.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    let bg = "\x1b[48;5;236m";
    dim_background(buf, width, height);
    draw_box(buf, x, y, w, h);
    let ix = x + 2;
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(&format!("{}{}", bg, RED), "Delete ");
    title.push(&format!("{}{}", bg, BOLD), name);
    title.push(&format!("{}{}", bg, RED), "?");
    place(buf, y + 2, ix, title.finish(bg));
    let body_lines = wrap(
        "Removes the record permanently. The tmux session is closed first.",
        iw,
    );
    for (offset, part) in body_lines.iter().take(2).enumerate() {
        let mut body = Line::new(iw);
        body.push(&format!("{}{}", bg, MUTED), part);
        place(buf, y + 4 + offset, ix, body.finish(bg));
    }
    let mut actions = Line::new(iw);
    actions.push(&format!("{}{}", bg, RED), "y");
    actions.push(&format!("{}{}", bg, MUTED), " delete   ");
    actions.push(&format!("{}{}", bg, FG), "esc");
    actions.push(&format!("{}{}", bg, MUTED), " cancel");
    place(buf, y + h - 3, ix, actions.finish(bg));
}

fn dim_background(buf: &mut String, width: usize, height: usize) {
    for row in 1..=height {
        buf.push_str(&format!(
            "\x1b[{};1H\x1b[48;5;234m{}\x1b[K",
            row,
            " ".repeat(width)
        ));
    }
}

fn draw_box(buf: &mut String, x: usize, y: usize, w: usize, h: usize) {
    let bg = "\x1b[48;5;236m";
    for row in 0..h {
        buf.push_str(&format!("\x1b[{};{}H{}{}", y + row, x, bg, " ".repeat(w)));
    }
    let top = format!("┌{}┐", "─".repeat(w.saturating_sub(2)));
    let bottom = format!("└{}┘", "─".repeat(w.saturating_sub(2)));
    buf.push_str(&format!("\x1b[{};{}H{}{}{}", y, x, ACCENT, bg, top));
    buf.push_str(&format!(
        "\x1b[{};{}H{}{}{}",
        y + h - 1,
        x,
        ACCENT,
        bg,
        bottom
    ));
    for row in 1..h - 1 {
        buf.push_str(&format!("\x1b[{};{}H{}{}│", y + row, x, ACCENT, bg));
        buf.push_str(&format!("\x1b[{};{}H{}{}│", y + row, x + w - 1, ACCENT, bg));
    }
}

fn status_style(status: &str) -> (&'static str, &'static str) {
    match status {
        "running" => ("●", GREEN),
        "waiting" => ("◐", YELLOW),
        "done" => ("✓", BLUE),
        "error" => ("✕", RED),
        "paused" => ("Ⅱ", YELLOW),
        "killed" | "exited" => ("○", FAINT),
        _ => ("●", MUTED),
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    if width == 0 {
        return out;
    }
    for raw in text.lines() {
        let expanded = raw.replace('\t', "    ");
        if expanded.trim_end().is_empty() {
            out.push(String::new());
            continue;
        }
        // Preserve indentation: tasks often contain code blocks and lists.
        let indent_len = expanded.len() - expanded.trim_start().len();
        let indent: String = expanded
            .chars()
            .take(indent_len.min(width.saturating_sub(1)))
            .collect();
        let indent_w = display_width(&indent);
        let body = expanded[indent.len()..].trim_end();
        let mut line = indent.clone();
        let mut used = indent_w;
        for word in body.split_whitespace() {
            let w = display_width(word);
            if used > indent_w && used + 1 + w > width {
                out.push(std::mem::take(&mut line));
                line.push_str(&indent);
                used = indent_w;
            }
            if used > indent_w {
                line.push(' ');
                used += 1;
            }
            if w > width.saturating_sub(indent_w).max(1) {
                // Break very long tokens on column boundaries.
                for ch in word.chars() {
                    let cw = crate::util::char_width(ch);
                    if used + cw > width {
                        out.push(std::mem::take(&mut line));
                        line.push_str(&indent);
                        used = indent_w;
                    }
                    line.push(ch);
                    used += cw;
                }
            } else {
                line.push_str(word);
                used += w;
            }
        }
        out.push(line);
    }
    out
}

pub fn handle_key(app: &mut App, key: Key) -> Option<Action> {
    let visible = app.size.0 >= 48 && app.size.1 >= 12;
    // Must match `draw_new_form`: below this the form cannot show every row.
    let form_visible = app.size.0 >= 50 && app.size.1 >= 21;
    if !visible {
        if matches!(key, Key::Esc | Key::CtrlC | Key::Char('q')) {
            if matches!(app.screen, Screen::Browse) {
                return Some(Action::Quit);
            }
            app.screen = Screen::Browse;
        }
        return None;
    }
    app.selected = app.selected.min(app.workers.len().saturating_sub(1));
    match &mut app.screen {
        Screen::Browse => match key {
            Key::Char('q') | Key::CtrlC => Some(Action::Quit),
            Key::Down | Key::Char('j') | Key::CtrlE => {
                if !app.workers.is_empty() {
                    app.selected = (app.selected + 1).min(app.workers.len() - 1);
                }
                None
            }
            Key::Up | Key::Char('k') | Key::CtrlA => {
                app.selected = app.selected.saturating_sub(1);
                None
            }
            Key::Char('g') | Key::Home => {
                app.selected = 0;
                None
            }
            Key::Char('G') | Key::End => {
                app.selected = app.workers.len().saturating_sub(1);
                None
            }
            Key::Char('n') => {
                app.screen = Screen::New(NewAgentForm::new(&app.cfg));
                None
            }
            Key::Enter | Key::Char('o') => app
                .workers
                .get(app.selected)
                .map(|a| Action::Open(a.session.clone())),
            Key::Char('r') => app.workers.get(app.selected).map(|a| {
                let name = a.name.clone();
                app.screen = Screen::ConfirmRestart(name);
                Action::None
            }),
            Key::Char('d') => app
                .workers
                .get(app.selected)
                .map(|a| Action::Status(a.name.clone(), "done".to_string())),
            Key::Char('p') => app
                .workers
                .get(app.selected)
                .map(|a| Action::Status(a.name.clone(), "paused".to_string())),
            Key::Char('x') => app.workers.get(app.selected).map(|a| {
                let name = a.name.clone();
                app.screen = Screen::ConfirmKill(name.clone());
                Action::None
            }),
            Key::Delete | Key::Char('X') => app.workers.get(app.selected).map(|a| {
                let name = a.name.clone();
                app.screen = Screen::ConfirmDelete(name);
                Action::None
            }),
            _ => None,
        },
        Screen::ConfirmKill(name) => match key {
            Key::Char('y') | Key::Char('Y') | Key::Enter => {
                let n = name.clone();
                app.screen = Screen::Browse;
                Some(Action::Kill(n))
            }
            Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
        Screen::ConfirmRestart(name) => match key {
            Key::Char('y') | Key::Char('Y') | Key::Enter => {
                let n = name.clone();
                app.screen = Screen::Browse;
                Some(Action::Restart(n))
            }
            Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
        Screen::ConfirmDelete(name) => match key {
            Key::Char('y') | Key::Char('Y') => {
                let n = name.clone();
                app.screen = Screen::Browse;
                Some(Action::Delete(n))
            }
            Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
        Screen::New(form) => match key {
            _ if !form_visible => {
                if matches!(key, Key::Esc | Key::CtrlC) {
                    app.screen = Screen::Browse;
                }
                None
            }
            Key::Esc => {
                app.screen = Screen::Browse;
                None
            }
            Key::Tab => {
                form.focus = (form.focus + 1) % 5;
                None
            }
            Key::BackTab => {
                form.focus = (form.focus + 4) % 5;
                None
            }
            // Enter in the task field inserts a newline: tasks are often
            // multi-line. Ctrl-S creates the worker from any field.
            Key::Enter if form.focus == 3 => {
                form.task.insert('\n');
                None
            }
            Key::CtrlS | Key::Enter => {
                let name = form.name.text.trim().to_string();
                if name.is_empty() {
                    form.error = Some("Give this agent a name.".to_string());
                    form.focus = 0;
                    return None;
                }
                let Some(harness) = app.cfg.harnesses.get(form.harness_idx) else {
                    form.error = Some("No harness is configured.".to_string());
                    return None;
                };
                let harness = harness.name.clone();
                let task = form.task.text.trim().to_string();
                // Index 0 is an explicit "none": it must override
                // `general.default_sandbox`, not fall back to it.
                let sandbox = match form.sandbox_idx.checked_sub(1) {
                    Some(i) => app.cfg.sandboxes.get(i).map(|s| s.name.clone()),
                    None => Some("none".to_string()),
                };
                let tools_text = form.mx_tools.text.trim().to_string();
                let mx_tools = if tools_text.is_empty() {
                    None
                } else {
                    if let Err(e) = crate::policy::ToolPolicy::parse(&tools_text) {
                        form.error = Some(e);
                        form.focus = 4;
                        return None;
                    }
                    Some(tools_text)
                };
                if !name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    form.error = Some("Name must start with a letter or digit.".to_string());
                    form.focus = 0;
                    return None;
                }
                if app.workers.iter().any(|a| a.name == name) {
                    form.error = Some(format!("A worker named `{}` already exists.", name));
                    form.focus = 0;
                    return None;
                }
                Some(Action::Spawn {
                    name,
                    harness,
                    task,
                    sandbox,
                    mx_tools,
                })
            }
            Key::Left if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + n - 1) % n;
                None
            }
            Key::Right if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + 1) % n;
                None
            }
            Key::Char('h') if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + n - 1) % n;
                None
            }
            Key::Char('l') if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + 1) % n;
                None
            }
            Key::Left if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + n - 1) % n;
                None
            }
            Key::Right if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + 1) % n;
                None
            }
            Key::Char('h') if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + n - 1) % n;
                None
            }
            Key::Char('l') if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + 1) % n;
                None
            }
            _ => {
                let field = match form.focus {
                    0 => &mut form.name,
                    3 => &mut form.task,
                    4 => &mut form.mx_tools,
                    _ => return None,
                };
                form.error = None;
                match key {
                    Key::Char(ch) => field.insert(ch),
                    Key::Backspace => field.backspace(),
                    Key::Delete => field.delete(),
                    Key::Left => field.left(),
                    Key::Right => field.right(),
                    Key::Home | Key::CtrlA => field.home(),
                    Key::End | Key::CtrlE => field.end(),
                    Key::CtrlU => field.clear_line(),
                    Key::CtrlW => field.kill_word(),
                    Key::CtrlC => {
                        app.screen = Screen::Browse;
                    }
                    _ => {}
                }
                None
            }
        },
    }
}

pub enum Action {
    None,
    Quit,
    Open(String),
    Spawn {
        name: String,
        harness: String,
        task: String,
        sandbox: Option<String>,
        mx_tools: Option<String>,
    },
    Restart(String),
    Kill(String),
    Delete(String),
    Status(String, String),
}
