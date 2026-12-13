use super::{toml_string, Vars};
use std::fmt::Write as _;
use std::path::Path;

pub(crate) fn default_config_text() -> String {
    let cfg = super::Config::default();
    let mut out = String::new();
    out.push_str("# Multiplexeur — mx workers, each in its own harness session\n");
    out.push_str(
        "# Layered over the global config. In the default global state mode this file lives in\n",
    );
    out.push_str(
        "# the global per-project store (see `mx config` for the path in effect); with\n",
    );
    out.push_str("# MX_STATE_MODE=local it is <root>/.mx/config.toml and safe to commit.\n\n");
    out.push_str("[general]\n");
    let _ = writeln!(out, 
        "default_harness = \"{}\"",
        cfg.general.default_harness
    );
    let _ = writeln!(out, 
        "session_prefix = \"{}\"",
        cfg.general.session_prefix
    );
    let _ = writeln!(out, 
        "return_key = \"{}\"   # prefix key in worker sessions",
        cfg.general.return_key
    );
    out.push_str("status_hint = true      # show a return hint in worker status bars\n");
    out.push_str("brief = true            # tell each worker it is an mx worker, and how to report\n");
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
    out.push_str("# idle_timeout_secs = 1800   # surface a stuck `running` worker as `waiting` (0 = off)\n");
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
        "approve_timeout_secs = {}   # deny an unanswered approval request (0 = wait forever)\n",
        cfg.general.approve_timeout_secs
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
            let _ = writeln!(out, 
                "prompt = {}   # empty string = open interactively",
                toml_string(&h.prompt)
            );
        }
        if h.brief_args.is_empty() {
            out.push_str("brief_args = []\n");
        } else {
            let _ = writeln!(out, 
                "brief_args = {}",
                toml_string_array(&h.brief_args)
            );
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
        // omitted them silently pinned `command`/`args`/`prompt` while
        // inheriting these from the built-in, so a user who edited one list had
        // no way to see the others existed.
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
reference. It ships inside mx, so the same text works in every harness. OpenCode
also advertises it as the `orchestrator-supervision` skill.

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

Configuration: run `mx config` for the project file in effect. By default
(global state mode) that is the global per-project store, not
<root>/.mx/config.toml; the local path applies only with
MX_STATE_MODE=local.
"#,
        commands = crate::cli::surface::brief_lines().join("\n")
    )
}

/// The objective lines of a brief, as one element of the brief array. Empty
/// string when the worker belongs to no objective, so the brief keeps its
/// shape without a dangling heading.
fn objective_block(vars: &Vars<'_>) -> String {
    if vars.objective.is_empty() {
        return String::new();
    }
    // Objectives live in the project state directory: the global store
    // by default, `<root>/.mx` only in local mode. Naming the real
    // directory keeps the brief true in both modes (CF-01).
    let objective_path = crate::objective::dir(Path::new(vars.root))
        .join(format!("{}.md", crate::objective::slug(vars.objective)));
    let mut out = format!(
        "- You share the objective `{}` with every other worker spawned for it.",
        vars.objective
    );
    if vars.objective_text.is_empty() {
        // `read` answers `Some("")` for a document that exists and holds no
        // text, and `None` for one that was never written; the brief only gets
        // the text, so it must not claim the stronger of the two.
        let _ = write!(out, 
            "\n  Its document is {} (not written yet, or empty).",
            objective_path.display()
        );
        return out;
    }
    let _ = write!(out, 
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
/// channel that does not mask `.omp/APPEND_SYSTEM.md`, so it reads the same
/// capability text from the `<!-- mx:begin -->` block `mx install omp` writes,
/// and `MX_BRIEF` carries it only for a harness-side reader a user may add. It
/// introduces mx workers as an additional capability. The capability section
/// comes from
/// [`crate::config::instructions::capability_lines_for`], so the system prompt
/// and the project context file cannot drift apart again.
pub(crate) fn brief(vars: &Vars<'_>) -> String {
    let parent = if vars.parent.is_empty() {
        "none (root)"
    } else {
        vars.parent
    };
    let orchestrator = if vars.orchestrator.is_empty() {
        "unknown"
    } else {
        vars.orchestrator
    };
    // Build the brief into one pre-sized buffer, pushing a separating newline
    // only between lines, instead of allocating ~50 `String`s and joining them.
    let mut out = String::with_capacity(2048);
    let mut first = true;
    macro_rules! line {
        ($text:expr) => {{
            if !first {
                out.push('\n');
            }
            out.push_str(&$text);
            first = false;
        }};
    }
    line!(format!(
        "You are mx worker {} working in {}.",
        vars.name, vars.dir
    ));
    line!("");
    // The capability section is one canonical text, shared with the project
    // context file.
    for l in super::instructions::capability_lines_for() {
        line!(l);
    }
    line!(objective_block(vars));
    // One completion protocol for every worker: the line and the status write
    // are one step.
    line!("- Finish with mx worker submit-result --summary \"...\" [--files a,b] [--fail];");
    line!("  it writes the line your parent reads and sets your status in one step.");
    line!("  Your parent reads that line with `mx worker inbox NAME`. Delivery is");
    line!("  at-least-once, never exactly-once: a crash between delivery and commit");
    line!("  can replay a line, so a repeat is the same result, not a reason to");
    line!("  drop it unread.");
    line!("");
    line!(format!(
        "Project root: {}. mx state: {}",
        vars.root,
        crate::util::project_state_dir(Path::new(vars.root)).display()
    ));
    line!(format!("Working directory: {}.", vars.dir));
    line!(format!(
        "Parent: {}. Orchestrator session: {}.",
        parent, orchestrator
    ));
    // Silence the unused-assignment warning on the macro's final `first = false`.
    let _ = first;
    out
}
