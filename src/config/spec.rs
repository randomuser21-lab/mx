use super::Harness;

/// Build the owned default harness table from the built-in registry. Empty
/// fields stay allocation-free (`String::new()`/`Vec::new()`); only the non-empty
/// fields copy, and an overlay replaces them later.
pub(super) fn builtin_harnesses() -> Vec<Harness> {
    crate::harness::BUILTINS
        .iter()
        .map(|b| {
            let s = b.spec;
            Harness {
                name: s.name.to_string(),
                label: s.label.to_string(),
                command: s.command.to_string(),
                args: s
                    .args
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                prompt: s.prompt.to_string(),
                brief_args: s
                    .brief_args
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                resume_args: s
                    .resume_args
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                model_args: s
                    .model_args
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                models: s
                    .models
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                models_command: s
                    .models_command
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                models_json_key: s.models_json_key.to_string(),
                models_column: s.models_column,
                models_skip_lines: s.models_skip_lines,
                enabled: true,
            }
        })
        .collect()
}
