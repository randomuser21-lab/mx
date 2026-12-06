use super::Harness;

/// One built-in harness as the binary ships it, before any user overlay. Every
/// field is a `&'static str` (or a slice of them) so the table lives in the
/// binary's read-only data: a load copies only the fields it needs into owned
/// `String`/`Vec` values, instead of allocating the whole table afresh.
struct HarnessSpec {
    name: &'static str,
    label: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    prompt: &'static str,
    brief_args: &'static [&'static str],
    resume_args: &'static [&'static str],
    model_args: &'static [&'static str],
    models: &'static [&'static str],
    models_command: &'static [&'static str],
    models_json_key: &'static str,
    models_column: usize,
    models_skip_lines: usize,
}

/// The built-in harness table. The per-harness comments explain the argv and
/// flags each driver launches with; they are the contract the tests pin.
///
/// Every built-in is enabled: `builtin_harnesses` sets `enabled: true` on each
/// one, so a machine that installs a harness later needs no config edit.
/// Whether a harness is actually present is reported by `mx doctor` (it probes
/// PATH and the login store) and enforced at spawn. On the machine this table
/// was last verified against, `claude`, `codex`, `fx` and `jcode` are NOT
/// installed; they are marked in place below.
static BUILTIN_HARNESSES: &[HarnessSpec] = &[
    HarnessSpec {
        name: "claude",
        label: "Claude Code",
        command: "claude",
        // NOT installed on this machine (no `claude` on PATH): `mx doctor`
        // reports it missing.
        args: &[],
        prompt: "{task}",
        // Claude's documented aliases, newest first.
        brief_args: &["--append-system-prompt", "{brief}"],
        resume_args: &[],
        model_args: &["--model", "{model}"],
        models: &["sonnet", "opus", "haiku"],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "codex",
        label: "Codex",
        command: "codex",
        // NOT installed on this machine (no `codex` on PATH): `mx doctor`
        // reports it missing.
        // A worker must run unattended, and it must keep its scrollback: Codex's
        // alternate screen leaves the tmux history empty, which blinds `mx worker
        // capture`, `read_worker` and the wait heuristic.
        args: &["-a", "never", "-s", "workspace-write", "--no-alt-screen"],
        prompt: "{task}",
        // A worker launched by mx needs the brief in its own argv: the installed
        // config is shared, while the brief names the worker and the project.
        // --no-daemon makes the -c explicit so Codex does not warn about
        // embedded mode.
        brief_args: &["-c", "developer_instructions={brief}"],
        resume_args: &[],
        // Codex takes -m/--model on the command line; it lists no models itself,
        // so none are shipped here.
        model_args: &["--model", "{model}"],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "pi",
        label: "Pi",
        command: "pi",
        args: &[],
        prompt: "{task}",
        brief_args: &["--append-system-prompt", "{brief}"],
        resume_args: &[],
        // pi 1.7.0 documents `--model <pattern>` (provider/id, globs, fuzzy)
        // and parses it before it validates the value, so the flag is real.
        model_args: &["--model", "{model}"],
        models: &[],
        // `pi --list-models` prints the same fixed-width table as unharnessed:
        // `provider  model  context  max-out  thinking  images` plus one header
        // row, so the model id is column 2 after one skipped line.
        models_command: &["pi", "--list-models"],
        models_json_key: "",
        models_column: 2,
        models_skip_lines: 1,
    },
    HarnessSpec {
        name: "prime",
        label: "Prime Agent",
        command: "prime-agent",
        // NOT installed on this machine as `prime` (doctor probes the
        // `prime-agent` daemon): it is reported missing.
        args: &[],
        prompt: "{task}",
        brief_args: &["--append-system-prompt", "{brief}"],
        resume_args: &["--resume", "{prime_session_file}"],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "omp",
        label: "OMP",
        command: "omp",
        args: &[],
        prompt: "{task}",
        // OMP's --append-system-prompt replaces .omp/APPEND_SYSTEM.md instead of
        // adding to it. Its extension receives the brief through MX_BRIEF.
        brief_args: &[],
        resume_args: &[],
        // OMP takes `--model=<value>` (fuzzy names, or provider/name) and prints
        // its catalog as JSON.
        model_args: &["--model={model}"],
        models: &[],
        models_command: &["omp", "models", "--json"],
        models_json_key: "selector",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "freepi",
        label: "free-pi",
        // npx keeps the harness on the published CLI, which is what the user
        // asked for; the pinned `--continue` resume flag is the one free-pi
        // itself documents.
        command: "npx",
        args: &["-y", "free-pi-cli@latest"],
        // free-pi's own parser refuses a positional prompt, so mx types the task
        // into its TUI after the pane paints.
        prompt: "",
        brief_args: &[],
        resume_args: &["--continue"],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "freebuff",
        label: "Freebuff",
        command: "freebuff",
        // Without this freebuff stops on a trust prompt for the project's
        // `.agents` files and its MCP server list.
        args: &["--trust-agents"],
        // Same as free-pi: the positional argument only accepts `login` or
        // `doctor`.
        prompt: "",
        brief_args: &[],
        resume_args: &["--continue"],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "fx",
        label: "fx",
        command: "fx",
        // NOT installed on this machine (no `fx` on PATH): `mx doctor`
        // reports it missing.
        args: &[],
        // `fx "<prompt>"` starts an interactive session with a first prompt;
        // `fx ask` is the one-shot command a worker must not use, since it exits
        // after one message.
        prompt: "{task}",
        // fx has no system-prompt flag: its project context comes from AGENTS.md
        // like the other file-reading harnesses.
        brief_args: &[],
        // `-c/--continue` resumes the remembered *workspace* session, which
        // several workers in one project would share. A restart therefore
        // launches a fresh session and hands the task over again.
        resume_args: &[],
        model_args: &["--model", "{model}"],
        models: &[],
        // `fx models` prints a header plus ` - name` lines; the JSON form
        // carries the catalog as one `ids` array, which `models_json_key`
        // collects in order.
        models_command: &["fx", "models", "--json"],
        models_json_key: "ids",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "jcode",
        label: "Jcode",
        command: "jcode",
        // NOT installed on this machine (no `jcode` on PATH): `mx doctor`
        // reports it missing.
        args: &[],
        // jcode has no positional prompt: `jcode run` exits after one message,
        // which ends the worker. mx types the task into the TUI instead.
        prompt: "",
        brief_args: &[],
        // `--resume [ID]` lists sessions when the id is omitted, so it cannot be
        // a restart flag. A restart starts a fresh client and re-types the task;
        // the per-worker daemon socket in the spawn plan keeps that client's
        // identity.
        resume_args: &[],
        model_args: &["--model", "{model}"],
        models: &[],
        models_command: &["jcode", "model", "list"],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "opencode",
        label: "OpenCode",
        command: "opencode",
        // OpenCode 2.4.2's TUI takes the first free argument as the directory
        // to start in, so the task rides in `--prompt` instead of being typed
        // into the composer. `--session ses_<name>` creates the session on the
        // first launch and continues it on a restart: the id is stable per
        // worker, so a restart resumes the same conversation and re-sends the
        // task from these args (resume_args stays empty).
        args: &["--prompt", "{task}", "--session", "ses_{session}"],
        prompt: "",
        // The TUI has no system-prompt flag, so the brief reaches the model
        // through the project AGENTS.md that the spawn writes.
        brief_args: &[],
        // The session is continued by `--session` in `args`, so no resume flag
        // is needed and the task is re-sent from `args` on a restart.
        resume_args: &[],
        // The bare `opencode` TUI has no --model flag (verified on 2.4.2:
        // `opencode --model x/y` prints the usage and exits 1); only
        // `opencode run` accepts it, and that subcommand exits after one
        // answer, so it cannot host a worker. Empty model_args makes
        // `--model` a clean refusal instead of a pane that dies at launch;
        // `opencode models` still feeds `mx models opencode`.
        model_args: &[],
        models: &[],
        models_command: &["opencode", "models"],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
    },
    HarnessSpec {
        name: "unharnessed",
        label: "Unharnessed",
        command: "unharnessed",
        args: &[],
        // `unharnessed "<prompt>"` starts an interactive session with a first
        // message, so the task rides in argv.
        prompt: "{task}",
        // The brief reaches the model through --append-system-prompt; the project
        // AGENTS.md is also discovered, but the mx instructions are
        // session-specific.
        brief_args: &["--append-system-prompt", "{brief}"],
        // A restart resumes this worker's own session directory (set by the
        // driver's spawn plan) with --continue, which replaces the task prompt
        // so it is not sent twice.
        resume_args: &["--continue"],
        model_args: &["--model", "{model}"],
        models: &[],
        // `unharnessed model list` prints a fixed-width table (provider, model,
        // context, ...) with a header row: the model name is the second column,
        // after that header.
        models_command: &["unharnessed", "model", "list"],
        models_json_key: "",
        models_column: 2,
        models_skip_lines: 1,
    },
];

/// Build the owned default harness table from the static specs. Empty fields
/// stay allocation-free (`String::new()`/`Vec::new()`); only the non-empty
/// fields copy, and an overlay replaces them later.
pub(super) fn builtin_harnesses() -> Vec<Harness> {
    BUILTIN_HARNESSES
        .iter()
        .map(|s| Harness {
            name: s.name.to_string(),
            label: s.label.to_string(),
            command: s.command.to_string(),
            args: s.args.iter().map(|a| a.to_string()).collect(),
            prompt: s.prompt.to_string(),
            brief_args: s.brief_args.iter().map(|a| a.to_string()).collect(),
            resume_args: s.resume_args.iter().map(|a| a.to_string()).collect(),
            model_args: s.model_args.iter().map(|a| a.to_string()).collect(),
            models: s.models.iter().map(|m| m.to_string()).collect(),
            models_command: s.models_command.iter().map(|c| c.to_string()).collect(),
            models_json_key: s.models_json_key.to_string(),
            models_column: s.models_column,
            models_skip_lines: s.models_skip_lines,
            enabled: true,
        })
        .collect()
}
