use super::{toml_string, Vars};
use std::fmt::Write as _;
use std::path::Path;

/// The project file `mx init` writes: every setting at its built-in default,
/// commented out. An active default would override the user's global config in
/// each initialised project without a word.
pub(crate) fn default_config_text() -> String {
    let cfg = super::Config::default();
    let mut out = String::new();
    out.push_str("# Multiplexeur — mx workers, each in its own harness session\n");
    out.push_str("# Layered over the global config. This file lives in the global\n");
    out.push_str("# per-project store (see `mx config` for the path in effect).\n");
    out.push_str("# Every setting is commented out and shows mx's built-in default: a\n");
    out.push_str(
        "# commented line follows the global config, an uncommented one wins over it.\n\n",
    );
    out.push_str("[general]\n");
    let _ = writeln!(out, "default_harness = \"{}\"", cfg.general.default_harness);
    let _ = writeln!(out, "session_prefix = \"{}\"", cfg.general.session_prefix);
    let _ = writeln!(
        out,
        "return_key = \"{}\"   # prefix key in worker sessions",
        cfg.general.return_key
    );
    out.push_str("status_hint = true      # show a return hint in worker status bars\n");
    out.push_str(
        "brief = true            # tell each worker it is an mx worker, and how to report\n",
    );
    out.push_str("# brief_extra = \"Project-specific rules for every worker.\"\n");
    out.push_str("# restore_on_start = true   # recreate workers after a reboot\n");
    out.push_str("# orchestrator_session = \"main\"\n");
    out.push_str("# socket = \"default\"\n");
    let _ = writeln!(out,
        "turn_retry_max = {}          # re-check a failing turn this many times, then set status=error",
        cfg.general.turn_retry_max
    );
    let _ = writeln!(out,
        "turn_retry_backoff_ms = {}   # base backoff between re-checks (1s, 2s, 4s, capped at 30s)\n",
        cfg.general.turn_retry_backoff_ms
    );
    out.push_str(
        "# idle_timeout_secs = 1800   # surface a stuck `running` worker as `waiting` (0 = off)\n",
    );
    let _ = writeln!(
        out,
        "max_depth = {}             # how deep workers may spawn workers (0 = off)",
        cfg.general.max_depth
    );
    let _ = writeln!(
        out,
        "default_approve = {}    # record every spawn as `pending` until approved",
        cfg.general.default_approve
    );
    let _ = writeln!(
        out,
        "approve_timeout_secs = {}   # deny an unanswered approval request (0 = wait forever)",
        cfg.general.approve_timeout_secs
    );
    out.push_str(
        "theme = \"auto\"            # dashboard colours: auto, dark or light background\n\n",
    );
    out.push_str(
        "[notifications]\n# on_worker_finish = \"tmux display-message 'worker done'\"\n\n",
    );
    for h in &cfg.harnesses {
        let _ = writeln!(out, "[harnesses.{}]", h.name);
        let _ = writeln!(out, "label = \"{}\"", h.label);
        let _ = writeln!(out, "command = \"{}\"", h.command);
        // The harness's own args matter: Codex blocks on an approval prompt
        // and loses its scrollback unless it is launched unattended with
        // --no-alt-screen. Writing a blanket `args = []` silently dropped
        // them for every project created by `mx init`.
        let _ = writeln!(out, "args = {}", toml_string_array(&h.args));
        // Same for the prompt: free-pi rejects a positional task
        // and must keep `prompt = ""`, or every worker spawned from a generated
        // config dies on an unknown argument.
        if h.prompt == "{task}" {
            out.push_str("prompt = \"{task}\"   # empty string = open interactively\n");
        } else {
            let _ = writeln!(
                out,
                "prompt = {}   # empty string = open interactively",
                toml_string(&h.prompt)
            );
        }
        if h.brief_args.is_empty() {
            out.push_str("brief_args = []\n");
        } else {
            let _ = writeln!(out, "brief_args = {}", toml_string_array(&h.brief_args));
        }
        if !h.resume_args.is_empty() {
            let args = h
                .resume_args
                .iter()
                .map(|a| toml_string(a))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "resume_args = [{args}]");
        }
        // The model fields are part of the same contract: a generated file that
        // omitted them would leave a user no way to see that they exist.
        let _ = writeln!(out, "model_args = {}", toml_string_array(&h.model_args));
        let _ = writeln!(out, "models = {}", toml_string_array(&h.models));
        let _ = writeln!(
            out,
            "models_command = {}",
            toml_string_array(&h.models_command)
        );
        let _ = writeln!(out, "models_json_key = {}", toml_string(&h.models_json_key));
        let _ = writeln!(out, "models_column = {}", h.models_column);
        let _ = writeln!(out, "models_skip_lines = {}", h.models_skip_lines);
        let _ = writeln!(out, "enabled = {}", h.enabled);
        out.push('\n');
    }
    comment_settings(&out)
}

/// Comment out every `key = value` line. The section headers stay active, so
/// uncommenting one key is enough; an empty section sets nothing.
fn comment_settings(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 512);
    for line in text.lines() {
        if !(line.is_empty() || line.starts_with(['#', '['])) {
            out.push_str("# ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Render a string list as a TOML array. Backslashes and quotes must survive
/// a re-parse, or `mx init` could write a config it then refuses to load.
pub(super) fn toml_string_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|a| toml_string(a)).collect();
    format!("[{}]", items.join(", "))
}

pub(crate) fn orchestrator_instructions() -> String {
    format!(
        r#"# Multiplexeur orchestrator notes

You are the orchestrator. Instead of running subagents inline, give each one
its own tmux session and coding harness, then keep the main session for
coordination.

Before your first `mx worker spawn`, run `mx orchestrator-skill` and follow the
supervision playbook; `mx orchestrator-skill --checklist` prints the full
reference. It ships inside mx, so the same text works in every harness.

Create a worker:

    mx worker spawn --name reviewer --harness claude --task "Review the auth changes"

Useful commands:

{commands}

The interface documents itself: `mx worker spawn --help` lists the exact
spawn options, so prefer it over reconstructing behaviour from the mx source
tree.

Keep one task per worker and name workers by role. Ask them to finish with
`mx worker submit-result` and read the line back with `mx worker inbox NAME`.
Inspect a running one with `mx worker open`.

Run `mx worker wait` in a background job (a shell `&` or your harness's
background mode), so the agent loop is not blocked. The wait returns as soon
as one selected worker is finished. When a worker is finished and its result
is read, clean it up: `mx worker kill NAME --forget` closes the session and
deletes the record, and `mx worker prune --done --yes` does it for a batch.

Configuration: run `mx config` for the project file in effect. It lives in
the global per-project store, not <root>/.mx/config.toml.
"#,
        commands = crate::vocabulary::surface::brief_lines().join("\n")
    )
}

/// The objective lines of a brief, or an empty string when the worker belongs
/// to no objective, so the brief keeps its shape without a dangling heading.
fn objective_block(vars: &Vars<'_>) -> String {
    if vars.objective.is_empty() {
        return String::new();
    }
    // Objectives live in the project state directory: the global store.
    // Naming the real directory keeps the brief accurate.
    let objective_path = crate::objective::dir(Path::new(vars.root))
        .join(format!("{}.md", crate::objective::slug(vars.objective)));
    let mut out = format!(
        "You share the objective `{}` with every other worker spawned for it.",
        vars.objective
    );
    if vars.objective_text.is_empty() {
        // `read` answers `Some("")` for a document that exists and holds no
        // text, and `None` for one that was never written; the brief only gets
        // the text, so it must not claim the stronger of the two.
        let _ = write!(
            out,
            "\n  Its document is {} (not written yet, or empty).",
            objective_path.display()
        );
        return out;
    }
    let _ = write!(
        out,
        "\n  Objective `{}` ({}):",
        vars.objective,
        objective_path.display()
    );
    for line in vars.objective_text.lines() {
        out.push_str("\n  | ");
        out.push_str(line);
    }
    out
}

/// The brief passed to every harness started by mx. Most harnesses receive it
/// through `brief_args` (or a `{brief}` placeholder in `args`); OMP has no argv
/// channel that does not mask `.omp/APPEND_SYSTEM.md`, so it reads the
/// `<!-- mx:begin -->` block `mx install omp` writes, and `MX_BRIEF` carries it
/// only for a harness-side reader a user may add.
///
/// It is deliberately a pointer, not a manual: one line that mx exists and where
/// its documentation is, the
/// shared objective when the worker has one, and the completion line the parent
/// reads back. Everything else (the verbs, their flags, the supervision
/// playbook) is one shell command away (`mx --help`, `mx orchestrator-skill`),
/// so carrying it in every worker's system prompt was paying for the same text
/// on every spawn. The richer decision rule stays in the project instructions
/// block ([`crate::config::instructions::instructions_body`]), which a user
/// reads and edits on disk.
pub(crate) fn brief(vars: &Vars<'_>) -> String {
    let mut out = String::with_capacity(512);
    out.push_str(
        "You can use the mx system as an orchestration harness; for more information\nrun `mx --help`, or `mx --docs` for the docs compiled into this binary.",
    );
    let objective = objective_block(vars);
    if !objective.is_empty() {
        out.push_str("\n\n");
        out.push_str(&objective);
    }
    // One completion protocol for every worker: the line and the status write
    // are one step, and the parent reads it with `mx worker inbox`.
    out.push_str(
        "\n\nFinish with `mx worker submit-result --summary \"...\"`; your parent\nreads that line with `mx worker inbox NAME`.",
    );
    out
}
