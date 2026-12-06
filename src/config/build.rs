use super::{Harness, Vars};

pub fn expand(template: &str, vars: &Vars) -> String {
    expand_inner(template, vars, false)
}

/// Expand a `model_args` template. Only this call site may see `{model}`.
pub(super) fn expand_model(template: &str, vars: &Vars) -> String {
    expand_inner(template, vars, true)
}

fn expand_inner(template: &str, vars: &Vars, with_model: bool) -> String {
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
            "prime_session_file" => Some(vars.prime_session_file),
            "prime_session_id" => Some(vars.prime_session_id),
            "home" => Some(vars.home),
            "uid" => Some(vars.uid),
            "runtime" => Some(vars.runtime),
            "objective" => Some(vars.objective),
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

impl Harness {
    /// The executable prefix plus arguments, ready for a POSIX shell.
    pub fn build_command(&self, vars: &Vars) -> String {
        self.build(vars, false)
    }

    /// Build a resume command: `resume_args` replaces the task prompt while
    /// the harness args, MCP arguments and brief stay in place.
    pub fn build_resume_command(&self, vars: &Vars) -> String {
        self.build(vars, true)
    }

    fn build(&self, vars: &Vars, resume: bool) -> String {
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
        // Model flags sit with the harness args, before the injected MCP
        // arguments and the prompt: every documented CLI parses its own
        // options up to the first positional, and OMP stops at the message.
        if !vars.model.trim().is_empty() {
            for arg in &self.model_args {
                part!(crate::util::shell_quote(&expand_model(arg, vars)));
            }
        }
        for arg in vars.mcp_args {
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
                part!(crate::util::shell_quote(&prompt));
            }
        }
        out
    }
}
