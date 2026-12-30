use crate::config::brief::toml_string_array;
use crate::config::parse::parse;
use crate::config::Config;

#[test]
fn parses_sections_and_merges_defaults() {
    let layer = parse(
        r#"
        [general]
        default_harness = "codex"
        status_hint = false
        # a comment

        [harnesses.claude]
        command = "/opt/claude"
        args = ["--model", "opus"]
        prompt = ""

        [harnesses.zed]
        command = "zed-agent"
        label = "Zed"
        "#,
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert_eq!(cfg.general.default_harness, "codex");
    assert!(!cfg.general.status_hint);
    let claude = cfg.harness("claude").unwrap();
    assert_eq!(claude.command, "/opt/claude");
    assert_eq!(claude.args, vec!["--model", "opus"]);
    assert_eq!(claude.prompt, "");
    assert_eq!(cfg.harness("zed").unwrap().label, "Zed");
}

#[test]
fn the_theme_is_auto_dark_or_light() {
    use crate::config::Theme;
    let mut cfg = Config::default();
    assert_eq!(cfg.general.theme, Theme::Auto);
    cfg.apply(parse("[general]\ntheme = \"light\"\n").unwrap());
    assert_eq!(cfg.general.theme, Theme::Light);
    let generated = uncommented(&crate::config::default_config_text());
    cfg.apply(parse(&generated).unwrap());
    assert_eq!(cfg.general.theme, Theme::Auto);
    let err = parse("[general]\ntheme = \"white\"\n").unwrap_err();
    assert!(err.starts_with("line 2: theme must be"), "{err}");
}

#[test]
fn unknown_section_is_reported_at_the_header_line() {
    // The error must point at the `[section]` header, not the first key
    // under it, and name the real set of valid sections.
    let err = parse("[general]\ndefault_harness = \"codex\"\n\n[bogus]\nkey = 1\n").unwrap_err();
    assert!(err.starts_with("line 4:"), "got: {err}");
    assert!(err.contains("[bogus]"), "got: {err}");
    assert!(err.contains("[general]"), "got: {err}");
    assert!(err.contains("[harnesses.NAME]"), "got: {err}");
}

#[test]
fn root_keys_in_a_config_are_rejected() {
    // A config.toml has no root keys: every key lives in a section, so a key
    // at the root is refused rather than silently ignored.
    for key in [
        "name",
        "kind",
        "description",
        "command",
        "enabled",
        "interval",
    ] {
        let text = format!("{key} = \"x\"\n[general]\ndefault_harness = \"claude\"\n");
        let err = parse(&text).unwrap_err();
        assert!(err.starts_with("line 1:"), "got: {err}");
        assert!(err.contains(&format!("`{key}`")), "got: {err}");
        assert!(err.contains("config.toml"), "got: {err}");
    }
    // The nominal config still parses: sections only, no root keys.
    let layer = parse("[general]\ndefault_harness = \"codex\"\n").unwrap();
    assert_eq!(layer.general.default_harness.as_deref(), Some("codex"));
}

#[test]
fn a_disabled_harness_disappears_from_every_lookup() {
    let layer = parse(
        r#"
        [general]
        default_harness = "mine"

        [harnesses.claude]
        enabled = false

        [harnesses.mine]
        command = "mine-agent"
        models_json_key = "selector"
        "#,
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert!(cfg
        .harnesses
        .iter()
        .any(|h| h.name == "claude" && !h.enabled));
    assert!(cfg.harness("claude").is_none());
    assert!(!cfg.enabled_harnesses().any(|h| h.name == "claude"));
    assert_eq!(cfg.harness("mine").unwrap().models_json_key, "selector");
    assert_eq!(cfg.general.default_harness, "mine");
}

#[test]
fn a_disabled_default_harness_is_refused() {
    let layer = parse(
        r#"
        [general]
        default_harness = "claude"

        [harnesses.claude]
        enabled = false

        [harnesses.mine]
        command = "mine-agent"
        "#,
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    let err = cfg.normalize().unwrap_err();
    assert!(err.contains("default_harness"), "{err}");
    // The available list is the enabled set only: `claude` is named once,
    // as the rejected default, never as a choice.
    assert!(err.ends_with("mine)"), "{err}");
}

/// Uncomment every `# key = value` line of a generated config.
fn uncommented(text: &str) -> String {
    text.lines()
        .map(|line| match line.strip_prefix("# ") {
            Some(rest)
                if rest.split_once(" = ").is_some_and(|(key, _)| {
                    key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                }) =>
            {
                rest
            }
            _ => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A project fresh from `mx init` follows the global config: the generated file
/// shows every default and sets none.
#[test]
fn generated_config_leaves_the_global_values_alone() {
    let mut cfg = Config::default();
    cfg.apply(
        parse(
            "[general]\ndefault_approve = true\nmax_depth = 1\n\n[notifications]\non_worker_finish = \"true\"\n\n[harnesses.codex]\ncommand = \"/opt/codex\"\nargs = [\"--mine\"]\n",
        )
        .unwrap(),
    );
    cfg.apply(parse(&crate::config::default_config_text()).unwrap());
    cfg.normalize().unwrap();
    assert!(cfg.general.default_approve);
    assert_eq!(cfg.general.max_depth, 1);
    assert_eq!(cfg.notifications.on_worker_finish, "true");
    let codex = cfg.harness("codex").unwrap();
    assert_eq!(codex.command, "/opt/codex");
    assert_eq!(codex.args, vec!["--mine"]);
}

#[test]
fn generated_config_round_trips_through_the_parser() {
    let layer = parse(&uncommented(&crate::config::default_config_text())).unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert_eq!(
        cfg.harness("codex").unwrap().args,
        vec!["-a", "never", "-s", "workspace-write", "--no-alt-screen"]
    );
    // The generated file must keep the free harness launchable: its
    // prompt stays empty (its CLI rejects a positional task), and its
    // resume flag survives the round trip.
    let freepi = cfg.harness("freepi").unwrap();
    assert_eq!(freepi.prompt, "");
    assert_eq!(freepi.resume_args, vec!["--continue"]);
    assert_eq!(
        cfg.harness("freepi").unwrap().args,
        vec!["-y", "free-pi-cli@latest"]
    );
    // The generated file carries every harness field mx reads, so a key the
    // built-in sets is visible (and editable) in the file `mx init` writes
    // instead of being inherited in silence.
    let omp = cfg.harness("omp").unwrap();
    assert_eq!(omp.model_args, vec!["--model={model}"]);
    assert_eq!(omp.models_command, vec!["omp", "models", "--json"]);
    assert_eq!(omp.models_json_key, "selector");
    assert!(omp.enabled);
    // A general key the file writes is the value that comes back.
    assert_eq!(
        cfg.general.default_approve,
        crate::config::Config::default().general.default_approve
    );
    assert_eq!(
        cfg.general.max_depth,
        crate::config::Config::default().general.max_depth
    );
    // unharnessed prints a table: the model is the second column, after
    // the header row.
    let unharnessed = cfg.harness("unharnessed").unwrap();
    assert_eq!(unharnessed.models_column, 2);
    assert_eq!(unharnessed.models_skip_lines, 1);
    assert_eq!(
        unharnessed.models_command,
        vec!["unharnessed", "model", "list"]
    );
    assert_eq!(
        unharnessed.models,
        vec!["Qwen3.8-Flash-Next", "Qwen4-35B-A3B", "ovh:Qwen3.8-27B"]
    );
    // OpenCode takes its task through `--prompt` (the first free argument is
    // the directory to start in, so there is no positional prompt); its driver
    // pins the `--session`. The brief rides
    // in that same `--prompt` value ahead of the task: there is no
    // system-prompt flag, so `brief_args` stays empty. It has no --model
    // flag: the bare TUI rejects it (only `opencode run` has it), so a model
    // pin is refused instead of killing the pane.
    let opencode = cfg.harness("opencode").unwrap();
    assert_eq!(opencode.prompt, "");
    assert_eq!(
        opencode.args,
        vec!["--prompt", "{brief}\n\nYour first task:\n{task}"]
    );
    assert!(opencode.resume_args.is_empty());
    assert!(opencode.brief_args.is_empty());
    assert!(opencode.model_args.is_empty());
    assert_eq!(opencode.models_command, vec!["opencode", "models"]);
    // pi 1.7.0 takes --model <pattern> and prints a table catalog.
    let pi = cfg.harness("pi").unwrap();
    assert_eq!(pi.model_args, vec!["--model", "{model}"]);
    assert_eq!(pi.models_command, vec!["pi", "--list-models"]);
    assert_eq!((pi.models_column, pi.models_skip_lines), (2, 1));
    // Unharnessed keeps the task in argv, takes --model and
    // --append-system-prompt, and resumes through its per-worker session
    // directory (so resume_args is empty here).
    let uh = cfg.harness("unharnessed").unwrap();
    assert_eq!(uh.prompt, "{task}");
    assert_eq!(uh.resume_args, vec!["--continue"]);
    assert_eq!(uh.brief_args, vec!["--append-system-prompt", "{brief}"]);
    assert_eq!(uh.model_args, vec!["--model", "{model}"]);
    // `unharnessed model list` prints a table, so the catalog is read by
    // column after its header row; the generated file must keep both.
    assert_eq!(uh.models_command, vec!["unharnessed", "model", "list"]);
    assert_eq!((uh.models_column, uh.models_skip_lines), (2, 1));
}

#[test]
fn toml_arrays_escape_quotes_and_backslashes() {
    let values = ["a\\b".to_string(), "say \"hi\"".to_string()];
    let text = format!("[harnesses.x]\nargs = {}\n", toml_string_array(&values));
    let layer = parse(&text).unwrap();
    assert_eq!(layer.harnesses[0].args.as_deref(), Some(&values[..]));
}

#[test]
fn toml_arrays_escape_newlines_so_templates_round_trip() {
    // The OpenCode `--prompt` template carries real newlines; written raw
    // into a generated config they folded into spaces on re-parse.
    let values = ["{brief}\n\nYour first task:\n{task}".to_string()];
    let text = format!("[harnesses.x]\nargs = {}\n", toml_string_array(&values));
    let layer = parse(&text).unwrap();
    assert_eq!(layer.harnesses[0].args.as_deref(), Some(&values[..]));
}

/// A path may legally contain a newline or a control character on Linux. Left
/// raw it would terminate a TOML basic string and inject keys, so the writer
/// must escape it and the reader must get the same value back.
#[test]
fn toml_string_escapes_newlines_and_control_chars() {
    use crate::config::toml_string;
    assert_eq!(toml_string("a\nb"), "\"a\\nb\"");
    assert_eq!(toml_string("a\rb"), "\"a\\rb\"");
    assert_eq!(toml_string("a\tb"), "\"a\\tb\"");
    assert_eq!(toml_string("a\u{0c}b"), "\"a\\fb\"");
    assert_eq!(toml_string("a\u{08}b"), "\"a\\bb\"");
    // Other control chars use the \uXXXX form; no raw newline survives.
    assert_eq!(toml_string("a\u{01}b"), "\"a\\u0001b\"");
    assert!(!toml_string("k = 1\ninject = 2").contains('\n'));
    // Nominal values are unchanged.
    assert_eq!(toml_string("/plain/path"), "\"/plain/path\"");
    assert_eq!(toml_string("a\\\"b"), "\"a\\\\\\\"b\"");
}

/// The writer half ([`toml_string`]) and the reader half ([`unquote`] through
/// the parser) must agree on every escape. They did not: `\b`, `\f` and
/// `\uXXXX` were written and read back as literal backslash sequences, so a
/// config `mx init` produced could carry different bytes from the one it wrote.
#[test]
fn every_escape_the_writer_emits_reads_back() {
    use crate::config::toml_string;
    // One value carrying every escape `toml_string` can emit, plus the two
    // quote/backslash cases.
    let nasty = "a\nb\rc\td\u{8}e\u{c}f\u{1}g\u{7f}h\"q\"\\z";
    let text = format!("[harnesses.x]\nargs = [{}]\n", toml_string(nasty));
    let layer = parse(&text).unwrap();
    assert_eq!(
        layer.harnesses[0].args.as_deref(),
        Some(&[nasty.to_string()][..]),
        "a control character did not survive the round trip"
    );
    // A lone `\u` that is not a full escape stays literal, as before.
    let literal = format!("[harnesses.x]\nargs = [{}]\n", toml_string("a\\u12"));
    let layer = parse(&literal).unwrap();
    assert_eq!(
        layer.harnesses[0].args.as_deref(),
        Some(&["a\\u12".to_string()][..])
    );
}

/// The `unknown key` message is the only place a user learns the key names, and
/// it used to be a format string besides the match arms. Probe every advertised
/// name back through the parser: a name the message prints must be accepted.
#[test]
fn the_unknown_key_message_lists_keys_the_parser_accepts() {
    for (section, keys) in [("[general]", "general"), ("[harnesses.x]", "harness")] {
        let err = parse(&format!("{section}\nnot_a_key = 1\n")).unwrap_err();
        let (_, known) = err.split_once("(known: ").expect("a known list");
        let known = known.trim_end_matches(')');
        assert!(!known.is_empty(), "{section}: empty known list");
        for key in known.split(", ") {
            // A value of the wrong *type* is a different error; the point here
            // is only that the key itself is recognized.
            let probe = parse(&format!("{section}\n{key} = 1\n"));
            let unknown = probe.err().is_some_and(|e| e.contains("unknown key"));
            assert!(!unknown, "{keys}: `{key}` is advertised but rejected");
        }
    }
}

/// `--harness`, `mx models` and `default_harness` must accept every name the
/// registry accepts, not only the canonical one: `mx install free-pi` always
/// did, while a spawn or a model lookup of the same name was refused.
#[test]
fn a_declared_alias_names_the_configured_harness() {
    let cfg = Config::default();
    for (alias, canonical) in [
        ("free-pi", "freepi"),
        ("Free_Pi", "freepi"),
        ("open-code", "opencode"),
        ("freebuff-cli", "freebuff"),
        ("un-harnessed", "unharnessed"),
        ("Claude", "claude"),
    ] {
        let h = cfg
            .harness(alias)
            .unwrap_or_else(|| panic!("{alias} not found"));
        assert_eq!(h.name, canonical, "{alias}");
    }
    // A custom entry keeps its own identity, even when a built-in naming
    // convention would otherwise match it.
    let layer = parse("[harnesses.codex_fast]\ncommand = \"/opt/x\"\n").unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert_eq!(cfg.harness("codex_fast").unwrap().command, "/opt/x");
    let codex = cfg.harness("codex-fast").unwrap();
    assert_eq!(codex.name, "codex");
    assert_eq!(codex.command, "codex", "the section leaked into codex");

    // An alias-named section overlays the built-in instead of pushing a ghost.
    let layer = parse("[harnesses.free-pi]\nlabel = \"FP\"\n").unwrap();
    let mut cfg = Config::default();
    let count = cfg.harnesses.len();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert_eq!(cfg.harnesses.len(), count, "a ghost entry was pushed");
    assert_eq!(cfg.harness("freepi").unwrap().label, "FP");

    // `default_harness` written as an alias is rewritten to the configured
    // spelling, so the enabled check and every label agree.
    let mut cfg = Config::default();
    cfg.general.default_harness = "Free-Pi".to_string();
    cfg.normalize().unwrap();
    assert_eq!(cfg.general.default_harness, "freepi");
}

/// `[harnesses.claude-yolo]` is a harness of its own. Overlaying it onto
/// `claude` gave its flags to every claude worker.
#[test]
fn a_section_named_after_a_builtin_never_changes_the_builtin() {
    let layer = parse(
        "[general]\ndefault_harness = \"claude-yolo\"\n\n[harnesses.claude-yolo]\ncommand = \"claude\"\nargs = [\"--dangerously-skip-permissions\"]\n",
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert!(cfg.harness("claude").unwrap().args.is_empty());
    let yolo = cfg.harness("claude-yolo").unwrap();
    assert_eq!(yolo.args, vec!["--dangerously-skip-permissions"]);
    // Choosing it as the default chooses it, not the built-in.
    assert_eq!(cfg.general.default_harness, "claude-yolo");

    // It inherits nothing, so a section without a command cannot start. That
    // is no reason to refuse the config, even when it is the default.
    let mut cfg = Config::default();
    let text =
        "[general]\ndefault_harness = \"codex-fast\"\n\n[harnesses.codex-fast]\nargs = [\"-x\"]\n";
    cfg.apply(parse(text).unwrap());
    cfg.normalize().unwrap();
    assert!(cfg.harness("codex").unwrap().unusable().is_none());
    let root = std::path::Path::new("/tmp");
    let err = crate::worker::resolve_harness(&cfg, "codex-fast", "", root).unwrap_err();
    assert!(err.contains("`codex-fast` has no command"), "{err}");
    assert!(err.contains("command = \"codex\""), "{err}");
}

/// The pair an old `mx init` wrote is not the user's choice of a session.
#[test]
fn the_old_opencode_session_default_is_dropped() {
    let args = |args: &str| {
        let mut cfg = Config::default();
        cfg.apply(parse(&format!("[harnesses.opencode]\nargs = {args}\n")).unwrap());
        cfg.normalize().unwrap();
        cfg.harness("opencode").unwrap().args.clone()
    };
    assert_eq!(
        args(r#"["--prompt", "{task}", "--session", "ses_{session}"]"#),
        ["--prompt", "{task}"]
    );
    let own = ["--session", "ses_mine"];
    assert_eq!(args(r#"["--session", "ses_mine"]"#), own);
}

#[test]
fn an_array_given_to_a_string_key_is_refused() {
    let err = parse("[harnesses.claude]\ncommand = [\"claude\"]\n").unwrap_err();
    assert!(err.starts_with("line 2: expected a string"), "{err}");
}

#[test]
fn hash_inside_a_quoted_value_is_not_a_comment() {
    // split_line must not start a comment inside a quoted value.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = "review PR #42"
        "#,
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("review PR #42"));

    // A real comment after the closing quote is still stripped.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = "review PR #42" # trailing comment
        "#,
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("review PR #42"));
}

#[test]
fn equals_inside_a_quoted_value_is_not_the_assignment() {
    // split_line must ignore `=` inside a quoted value and split on the
    // first (assignment) `=` only.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = "a=b=c"
        "#,
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("a=b=c"));
}

#[test]
fn trailing_text_after_closing_quote_is_rejected() {
    // A real parser must reject parasite text after the closing quote,
    // including when an escaped quote appears earlier in the value.
    for bad in ["\"a\"b", "\"a\"b\\\"c\"", "\"echo\" extra"] {
        let text = format!("[harnesses.claude]\nprompt = {bad}\n");
        assert!(parse(&text).is_err(), "expected reject: {bad}");
    }
    // The nominal cases still parse.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = "a\"b"
        "#,
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("a\"b"));
}

#[test]
fn multi_line_array_spans_lines_until_brackets_balance() {
    // bracket_depth > 0 keeps the value pending across lines until the
    // brackets balance, then the joined value is parsed as one array.
    let layer = parse(
        r#"
        [harnesses.claude]
        args = [
          "--model",
          "opus",
        ]
        prompt = "hi"
        "#,
    )
    .unwrap();
    assert_eq!(
        layer.harnesses[0].args.as_deref(),
        Some(&["--model".to_string(), "opus".to_string()][..])
    );
    // The line after the closing bracket is parsed normally.
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("hi"));
}

#[test]
fn an_unterminated_multi_line_array_is_rejected() {
    let err = parse("[harnesses.claude]\nargs = [\n  \"--model\",\n").unwrap_err();
    assert!(err.contains("unterminated array"), "{err}");
}

#[test]
fn unescape_handles_the_documented_escapes() {
    // \n \t \r \\ \" are the recognised escapes inside a double-quoted
    // value; each becomes the byte it names.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = "a\nb\tc\rd\\e\"f"
        "#,
    )
    .unwrap();
    assert_eq!(
        layer.harnesses[0].prompt.as_deref(),
        Some("a\nb\tc\rd\\e\"f")
    );

    // `\UXXXXXXXX` is the eight-digit form; a short one stays literal.
    let layer = parse("[harnesses.claude]\nprompt = \"\\U0001F600 \\U1F600\"\n").unwrap();
    assert_eq!(
        layer.harnesses[0].prompt.as_deref(),
        Some("\u{1F600} \\U1F600")
    );

    // A single-quoted value is literal: no escape processing.
    let layer = parse(
        r"
        [harnesses.claude]
        prompt = 'a\nb'
        ",
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some(r"a\nb"));
}

#[test]
fn backslash_is_literal_inside_single_quoted_strings() {
    // A single-quoted (literal) TOML string has no escapes: a backslash
    // before the closing quote does not escape it, so the value is `a\`.
    let layer = parse(
        r"
        [harnesses.claude]
        prompt = 'a\' # c
        ",
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some(r"a\"));
}

#[test]
fn a_bracket_inside_a_quoted_array_element_does_not_close_the_array() {
    // bracket_depth must ignore a `[`/`]` inside a quoted element, or the array
    // would look balanced (or unbalanced) at the wrong place. A `]` inside a
    // single-line array parses as one element.
    let layer = parse("[harnesses.claude]\nargs = [\"a]b\", \"c\"]\n").unwrap();
    assert_eq!(
        layer.harnesses[0].args.as_deref(),
        Some(&["a]b".to_string(), "c".to_string()][..])
    );

    // The same rule across a multi-line array: the quoted `]` on its own line
    // must not balance the opening `[`, so the array keeps spanning lines.
    let layer =
        parse("[harnesses.claude]\nargs = [\n  \"a]b\",\n  \"c\",\n]\nprompt = \"hi\"\n").unwrap();
    assert_eq!(
        layer.harnesses[0].args.as_deref(),
        Some(&["a]b".to_string(), "c".to_string()][..])
    );
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("hi"));
}

#[test]
fn an_array_with_an_unterminated_string_is_rejected() {
    // A quoted element that never closes is rejected rather than silently
    // dropped. Called directly: through `parse` the bracket scanner holds such a
    // value pending as a multi-line array first, so the array parser's own guard
    // is only reachable on the joined value.
    let err = crate::config::value::parse_array("[\"abc]").unwrap_err();
    assert!(err.contains("unterminated string in array"), "{err}");
}

#[test]
fn single_quoted_array_element_keeps_a_trailing_backslash() {
    // The no-escape rule for single-quoted strings must hold in the array
    // scanners too (bracket_depth and parse_array), not only in split_line and
    // unquote. A literal path such as `'a\'` is valid TOML; treating the
    // backslash as an escape left the quote open, so the value was rejected as
    // an unterminated array (and a following element never parsed).
    let layer = parse("[harnesses.claude]\nargs = ['a\\', 'b']\n").unwrap();
    assert_eq!(
        layer.harnesses[0].args.as_deref(),
        Some(&["a\\".to_string(), "b".to_string()][..])
    );
}

#[test]
fn duplicate_key_in_general_is_rejected_at_the_second_line() {
    // TOML forbids a repeated key: the second assignment must not silently
    // overwrite the first (last-wins).
    let err = parse("[general]\ndefault_harness = \"codex\"\ndefault_harness = \"claude\"\n")
        .unwrap_err();
    assert!(err.starts_with("line 3:"), "got: {err}");
    assert!(
        err.contains("duplicate key `default_harness`"),
        "got: {err}"
    );
    assert!(err.contains("[general]"), "got: {err}");
    assert!(err.contains("first defined at line 2"), "got: {err}");
}

#[test]
fn duplicate_key_in_a_harness_section_is_rejected_at_the_second_line() {
    // Same rule inside a harness section, including when the repeat is a
    // multi-line array (the error points at the line the value starts on)
    // and when the repeated key is quoted (`"command"` == `command`).
    let err = parse("[harnesses.claude]\ncommand = \"a\"\ncommand = \"b\"\n").unwrap_err();
    assert!(err.starts_with("line 3:"), "got: {err}");
    assert!(err.contains("duplicate key `command`"), "got: {err}");
    assert!(err.contains("claude"), "got: {err}");
    assert!(err.contains("first defined at line 2"), "got: {err}");

    let err = parse("[harnesses.claude]\nargs = []\nargs = [\n  \"--model\",\n]\n").unwrap_err();
    assert!(err.starts_with("line 3:"), "got: {err}");
    assert!(err.contains("duplicate key `args`"), "got: {err}");

    let err = parse("[harnesses.claude]\ncommand = \"a\"\n\"command\" = \"b\"\n").unwrap_err();
    assert!(err.starts_with("line 3:"), "got: {err}");
    assert!(err.contains("duplicate key `command`"), "got: {err}");

    // The same key in two different harness sections is not a duplicate.
    let layer =
        parse("[harnesses.claude]\ncommand = \"a\"\n\n[harnesses.codex]\ncommand = \"b\"\n")
            .unwrap();
    assert_eq!(layer.harnesses.len(), 2);
}

#[test]
fn duplicate_general_section_is_rejected_at_the_second_header() {
    let text = "[general]\ndefault_harness = \"codex\"\n\n[harnesses.claude]\ncommand = \"echo\"\n\n[general]\nstatus_hint = false\n";
    let err = parse(text).unwrap_err();
    assert!(err.starts_with("line 7:"), "got: {err}");
    assert!(err.contains("duplicate section [general]"), "got: {err}");
    assert!(err.contains("first defined at line 1"), "got: {err}");
}

#[test]
fn duplicate_harness_section_is_rejected_at_the_second_header() {
    let text = "[harnesses.claude]\ncommand = \"echo\"\n\n[harnesses.codex]\ncommand = \"echo\"\n\n[harnesses.claude]\nlabel = \"again\"\n";
    let err = parse(text).unwrap_err();
    assert!(err.starts_with("line 7:"), "got: {err}");
    assert!(
        err.contains("duplicate section [harnesses.claude]"),
        "got: {err}"
    );
    assert!(err.contains("first defined at line 1"), "got: {err}");

    // Quoting the name does not dodge the check: `[harnesses."claude"]`
    // is the same section as `[harnesses.claude]`.
    let err =
        parse("[harnesses.claude]\ncommand = \"echo\"\n[harnesses.\"claude\"]\nlabel = \"x\"\n")
            .unwrap_err();
    assert!(err.starts_with("line 3:"), "got: {err}");
    assert!(
        err.contains("duplicate section [harnesses.claude]"),
        "got: {err}"
    );
}

#[test]
fn junk_after_a_section_header_is_rejected_with_its_line() {
    // Text after the closing `]` used to be ignored; it is now rejected,
    // like trailing text after a closing quote, for both section kinds.
    for (text, header) in [
        ("[general] junk\ndefault_harness = \"codex\"\n", "[general]"),
        (
            "[harnesses.claude] extra\ncommand = \"echo\"\n",
            "[harnesses.claude]",
        ),
        ("[general]]\ndefault_harness = \"codex\"\n", "[general]"),
    ] {
        let err = parse(text).unwrap_err();
        assert!(err.starts_with("line 1:"), "got: {err}");
        assert!(
            err.contains("unexpected text after section header"),
            "got: {err}"
        );
        assert!(err.contains(header), "got: {err}");
    }

    // A trailing comment is still fine, as is trailing whitespace: neither
    // is junk (`split_line` strips the comment before the header is read).
    let layer = parse("[general] # a comment\ndefault_harness = \"codex\"\n").unwrap();
    assert_eq!(layer.general.default_harness.as_deref(), Some("codex"));
    let layer = parse("[harnesses.claude]   \ncommand = \"echo\"\n").unwrap();
    assert_eq!(layer.harnesses[0].command.as_deref(), Some("echo"));
}
