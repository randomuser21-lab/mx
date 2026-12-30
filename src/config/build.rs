use super::{Harness, Vars};

pub(crate) fn expand(template: &str, vars: &Vars<'_>) -> String {
    expand_inner(template, vars, false)
}

/// Expand a `model_args` template. Only this call site may see `{model}`.
pub(super) fn expand_model(template: &str, vars: &Vars<'_>) -> String {
    expand_inner(template, vars, true)
}

fn expand_inner(template: &str, vars: &Vars<'_>, with_model: bool) -> String {
    // Single pass: values are never rescanned for placeholders. A task such as
    // "document {dir}" must stay literal instead of turning into a path.
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let key = &after[..end];
        let value = match key {
            "name" => Some(vars.name),
            "task" => Some(vars.task),
            "dir" => Some(vars.dir),
            "root" => Some(vars.root),
            "session" => Some(vars.session),
            "orchestrator" => Some(vars.orchestrator),
            "parent" => Some(vars.parent),
            "brief" => Some(vars.brief),
            "model" if with_model => Some(vars.model),
            "home" => Some(vars.home),
            "uid" => Some(vars.uid),
            "runtime" => Some(vars.runtime),
            "objective" => Some(vars.objective),
            "objective_text" => Some(vars.objective_text),
            _ => None,
        };
        match value {
            Some(v) => out.push_str(v),
            None => out.push_str(&rest[start..start + end + 2]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Placeholder names a harness template may use (the allowlist in
/// `docs/architecture.md`). `{model}` is a known name: it expands only
/// inside `model_args` and stays literal elsewhere, by design, so a
/// task text can never leak the model name.
const KNOWN_PLACEHOLDERS: &[&str] = &[
    "name",
    "task",
    "dir",
    "root",
    "session",
    "orchestrator",
    "parent",
    "brief",
    "model",
    "home",
    "uid",
    "runtime",
    "objective",
    "objective_text",
];

/// Reject an unknown placeholder in a harness template at load time.
///
/// A typo such as `{hom}` used to stay literal and fail late (and
/// confusingly) at spawn; `normalize` rejects it here instead, naming
/// the harness, the field and the offending placeholder. Only
/// identifier-like keys (`[A-Za-z0-9_-]+`, no spaces or punctuation)
/// count as placeholder attempts: literal brace text such as
/// `{{task}}` or `{"a": 1}` is not a placeholder and stays allowed,
/// exactly as `expand` leaves it alone.
pub(super) fn validate_template_placeholders(
    template: &str,
    harness_name: &str,
    field: &str,
) -> Result<(), String> {
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            break;
        };
        let key = &after[..end];
        let is_placeholder_attempt = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        if is_placeholder_attempt && !KNOWN_PLACEHOLDERS.contains(&key) {
            return Err(format!(
                "harness `{}` {} uses unknown placeholder {{{key}}}; known placeholders are {} (fix the typo: unknown placeholders are rejected at load instead of failing late at spawn)",
                crate::util::display_safe(harness_name, false),
                field,
                KNOWN_PLACEHOLDERS
                    .iter()
                    .map(|name| format!("{{{name}}}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ));
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

impl Harness {
    /// Whether `--` before the prompt keeps a task such as `- fix A` from being
    /// read as an option. Only the harnesses whose command line is known to
    /// honour it: elsewhere, a wrapper included, `--` could itself become the
    /// prompt.
    fn takes_end_of_options(&self) -> bool {
        let builtin = crate::harness::from_name(&self.name);
        matches!(builtin.spec.name, "claude" | "codex" | "pi") && builtin.is_run_by(&self.command)
    }

    /// The executable prefix plus arguments, ready for a POSIX shell.
    pub(crate) fn build_command(&self, vars: &Vars<'_>) -> String {
        self.build(vars, false)
    }

    /// Build a resume command: `resume_args` replaces the task prompt while
    /// the harness args, the plan arguments and the brief stay in place.
    pub(crate) fn build_resume_command(&self, vars: &Vars<'_>) -> String {
        self.build(vars, true)
    }

    fn build(&self, vars: &Vars<'_>, resume: bool) -> String {
        // Assemble into one pre-sized buffer and append a separating space only
        // between parts, so the command is built once instead of a `Vec` plus a
        // final `join` copy. `shell_quote` never returns an empty string (an
        // empty value quotes to `''`), so the buffer is non-empty after the
        // first part and the leading-space test stays correct.
        let mut out = String::new();
        macro_rules! part {
            ($quoted:expr) => {{
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&$quoted);
            }};
        }
        // `command` is one executable, not a shell snippet. Quoting it keeps
        // paths like "/opt/My Tools/claude" working.
        part!(crate::util::shell_quote(&expand(self.command.trim(), vars)));
        for arg in &self.args {
            part!(crate::util::shell_quote(&expand(arg, vars)));
        }
        // Model flags sit with the harness args, before the plan's own
        // arguments and the prompt: every documented CLI parses its own
        // options up to the first positional, and OMP stops at the message.
        if !vars.model.trim().is_empty() {
            for arg in &self.model_args {
                part!(crate::util::shell_quote(&expand_model(arg, vars)));
            }
        }
        for arg in vars.plan_args {
            part!(crate::util::shell_quote(arg));
        }
        // A blank brief means the user disabled it: do not inject an empty
        // --append-system-prompt or a literal {brief} placeholder.
        if !vars.brief.trim().is_empty() {
            for arg in &self.brief_args {
                // The common `"{brief}"` template expands to the brief verbatim;
                // quote it straight from `vars.brief` and skip the intermediate
                // `expand` copy of a multi-kilobyte brief.
                if arg == "{brief}" {
                    part!(crate::util::shell_quote(vars.brief));
                } else {
                    part!(crate::util::shell_quote(&expand(arg, vars)));
                }
            }
        }
        if resume {
            for arg in &self.resume_args {
                part!(crate::util::shell_quote(&expand(arg, vars)));
            }
        } else {
            let prompt = expand(&self.prompt, vars);
            if !prompt.trim().is_empty() {
                if prompt.starts_with('-') && self.takes_end_of_options() {
                    part!("--");
                }
                part!(crate::util::shell_quote(&prompt));
            }
        }
        out
    }
}
