use super::Vars;

pub fn default_config_text() -> String {
    let cfg = super::Config::default();
    let mut out = String::new();
    out.push_str("# Multiplexeur — mx workers, each in its own harness session\n");
    out.push_str("# This file is safe to commit with your project.\n\n");
    out.push_str("[general]\n");
    out.push_str(&format!(
        "default_harness = \"{}\"\n",
        cfg.general.default_harness
    ));
    out.push_str(&format!(
        "session_prefix = \"{}\"\n",
        cfg.general.session_prefix
    ));
    out.push_str(&format!(
        "return_key = \"{}\"   # prefix key in worker sessions\n",
        cfg.general.return_key
    ));
    out.push_str("status_hint = true      # show a return hint in worker status bars\n");
    out.push_str("brief = true            # introduce mx workers alongside built-in subagents\n");
    out.push_str("# brief_extra = \"Project-specific rules for every worker.\"\n");
    out.push_str("# restore_on_start = true   # recreate workers after a reboot\n");
    out.push_str("# orchestrator_session = \"main\"\n");
    out.push_str("# socket = \"default\"\n");
    out.push_str(&format!(
        "turn_retry_max = {}          # re-check a failing turn this many times, then set status=error\n",
        cfg.general.turn_retry_max
    ));
    out.push_str(&format!(
        "turn_retry_backoff_ms = {}   # base backoff between re-checks (1s, 2s, 4s, capped at 30s)\n\n",
        cfg.general.turn_retry_backoff_ms
    ));
    out.push_str("# idle_timeout_secs = 1800   # surface a stuck `running` worker as `waiting` (0 = off)\n\n");
    for h in &cfg.harnesses {
        out.push_str(&format!("[harnesses.{}]\n", h.name));
        out.push_str(&format!("label = \"{}\"\n", h.label));
        out.push_str(&format!("command = \"{}\"\n", h.command));
        // The harness's own args matter: Codex blocks on an approval prompt
        // and loses its scrollback unless it is launched unattended with
        // --no-alt-screen. Writing a blanket `args = []` silently dropped
        // them for every project created by `mx init`.
        out.push_str(&format!("args = {}\n", toml_string_array(&h.args)));
        // Same for the prompt: free-pi and freebuff reject a positional task
        // and must keep `prompt = ""`, or every worker spawned from a generated
        // config dies on an unknown argument.
        if h.prompt == "{task}" {
            out.push_str("prompt = \"{task}\"   # empty string = open interactively\n");
        } else {
            out.push_str(&format!(
                "prompt = {}   # empty string = open interactively\n",
                toml_string(&h.prompt)
            ));
        }
        if h.brief_args.is_empty() {
            out.push_str("brief_args = []\n");
        } else {
            out.push_str(&format!(
                "brief_args = {}\n",
                toml_string_array(&h.brief_args)
            ));
        }
        if !h.resume_args.is_empty() {
            let args = h
                .resume_args
                .iter()
                .map(|a| toml_string(a))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("resume_args = [{}]\n", args));
        }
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

/// Quote and escape one TOML string. Backslashes are escaped first, or the
/// backslash a `\"` just produced would be doubled.
fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn orchestrator_instructions() -> String {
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

Restrict a worker:

    mx worker spawn --name audit --mx-tools parent-only \
        --task "Read the config and report back"

`--mx-tools parent-only` lets the worker call only `message_parent`; the mx
MCP server refuses every other tool.

Useful commands:

    mx worker list --json         machine-readable worker list
    mx worker status reviewer running   running|waiting|done|error|paused|killed
    mx worker send reviewer "message"   type a message into the worker
    mx worker wait [NAME...]      wait for workers to finish
    mx back                      return to the orchestrator session
    mx worker restart reviewer [--fresh]  restart, resuming OMP by default
    mx worker kill reviewer       close the session

The interface documents itself: `mx worker spawn --help` lists the exact
spawn options and names the capabilities that are not implemented yet, so
prefer it over reconstructing behaviour from the mx source tree.

Keep one task per worker, name workers by role, and ask them to report completion
with `mx worker status done` from inside their session. Inspect them with `mx worker open`.

Native tools: {}.

Configuration: .mx/config.toml
"#,
        crate::mcpconfig::TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(crate::mcpconfig::FEEDBACK_TOOL))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The objective lines of a brief, as one element of the brief array. Empty
/// string when the worker belongs to no objective, so the brief keeps its
/// shape without a dangling heading.
fn objective_block(vars: &Vars) -> String {
    if vars.objective.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "- You share the objective `{}` with every other worker spawned for it.",
        vars.objective
    );
    if vars.objective_text.is_empty() {
        out.push_str(&format!(
            "\n  Its document is {}/.mx/objectives/{}.md (not written yet).",
            vars.root, vars.objective
        ));
        return out;
    }
    out.push_str(&format!(
        "\n  Objective `{}` ({}/.mx/objectives/{}.md):",
        vars.objective, vars.root, vars.objective
    ));
    for line in vars.objective_text.lines() {
        out.push_str("\n  | ");
        out.push_str(line);
    }
    out
}

/// The brief passed to every harness started by mx. Most harnesses receive it
/// through `brief_args`; OMP receives it through `MX_BRIEF`. It introduces mx
/// workers as an additional capability; built-in subagents remain available.
/// The capability section comes from [`crate::mcpconfig::capability_lines_for`],
/// so the system prompt, the project context file and the Codex note cannot
/// drift apart again, and `policy` is the worker's own: a restricted worker
/// reads an inventory it can actually call.
pub fn brief(vars: &Vars, policy: &crate::policy::ToolPolicy) -> String {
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
    line!(format!("You are mx worker {} working in {}.", vars.name, vars.dir));
    line!(String::new());
    // The capability section is one canonical text, narrowed to this worker's
    // policy: a restricted worker must not read an inventory of tools its next
    // call is refused.
    for l in crate::mcpconfig::capability_lines_for(policy) {
        line!(l);
    }
    // The report channel is the way a worker finishes, so it is only useful to a
    // policy that can actually reach the parent; `submit-result` is gated as
    // `message_parent`, and the reader's half names `read_worker`.
    if policy.allows("message_parent") {
        line!("- Finish by reporting a result your parent can read back:".to_string());
        line!("    mx worker submit-result --summary \"what you did\" [--files a,b] [--fail]"
            .to_string());
        line!("  It appends one structured line to your outbox and sets your status, so".to_string());
        line!("  your parent stops waiting for you and gets your answer. `mx worker status"
            .to_string());
        line!("  done` sets the status alone; use it when there is no result to report.".to_string());
        if policy.allows("read_worker") {
            line!("  Your parent reads the line with `mx worker inbox NAME`, or the".to_string());
            line!(
                "  `read_worker` tool with inbox:true - one read, then it is consumed.".to_string()
            );
        }
    }
    line!(objective_block(vars));
    line!("- When your own task is finished, set your status to done and stop.".to_string());
    line!(String::new());
    line!(format!("Project root: {}. mx state: {}/.mx", vars.root, vars.root));
    line!(format!("Working directory: {}.", vars.dir));
    line!(format!(
        "Parent: {}. Orchestrator session: {}.",
        parent, orchestrator
    ));
    // Silence the unused-assignment warning on the macro's final `first = false`.
    let _ = first;
    out
}