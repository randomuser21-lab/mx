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
fn unknown_section_is_reported_at_the_header_line() {
    // The error must point at the `[section]` header, not the first key
    // under it, and name the real set of valid sections.
    let err = parse("[general]\ndefault_harness = \"codex\"\n\n[bogus]\nkey = 1\n").unwrap_err();
    assert!(err.starts_with("line 4:"), "got: {err}");
    assert!(err.contains("[bogus]"), "got: {err}");
    assert!(err.contains("[general]"), "got: {err}");
    assert!(err.contains("[harnesses.NAME]"), "got: {err}");
    assert!(err.contains("[hooks.NAME]"), "got: {err}");
}

#[test]
fn plugin_root_keys_in_a_config_are_rejected() {
    // A config.toml has no root keys: a plugin key at the root used to be
    // swallowed into `layer.plugin` and silently ignored by `apply`.
    for key in ["name", "kind", "description", "command", "enabled", "mcp", "interval"] {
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

#[test]
fn generated_config_round_trips_through_the_parser() {
    let layer = parse(&crate::config::default_config_text()).unwrap();
    let mut cfg = Config::default();
    cfg.apply(layer);
    cfg.normalize().unwrap();
    assert_eq!(
        cfg.harness("codex").unwrap().args,
        vec!["-a", "never", "-s", "workspace-write", "--no-alt-screen"]
    );
    // The generated file must keep the two free harnesses launchable: their
    // prompt stays empty (their CLI rejects a positional task), and their
    // resume flag survives the round trip.
    for name in ["freepi", "freebuff"] {
        let harness = cfg.harness(name).unwrap();
        assert_eq!(harness.prompt, "", "{name}");
        assert_eq!(harness.resume_args, vec!["--continue"], "{name}");
    }
    assert_eq!(
        cfg.harness("freepi").unwrap().args,
        vec!["-y", "free-pi-cli@latest"]
    );
    assert_eq!(
        cfg.harness("freebuff").unwrap().args,
        vec!["--trust-agents"]
    );
    // fx keeps the task in argv, so the generated file must not blank it.
    assert_eq!(cfg.harness("fx").unwrap().prompt, "{task}");
    assert_eq!(
        cfg.harness("fx").unwrap().model_args,
        vec!["--model", "{model}"]
    );
    assert_eq!(
        cfg.harness("fx").unwrap().models_command,
        vec!["fx", "models", "--json"]
    );
    assert_eq!(cfg.harness("fx").unwrap().models_json_key, "ids");
    // unharnessed prints a table: the model is the second column, after
    // the header row.
    let unharnessed = cfg.harness("unharnessed").unwrap();
    assert_eq!(unharnessed.models_column, 2);
    assert_eq!(unharnessed.models_skip_lines, 1);
    assert_eq!(
        unharnessed.models_command,
        vec!["unharnessed", "model", "list"]
    );
    assert!(unharnessed.models.is_empty());
    // jcode has no positional prompt and no usable resume flag.
    assert_eq!(cfg.harness("jcode").unwrap().prompt, "");
    assert!(cfg.harness("jcode").unwrap().resume_args.is_empty());
    assert_eq!(
        cfg.harness("jcode").unwrap().models_command,
        vec!["jcode", "model", "list"]
    );
    // OpenCode takes its task through `--prompt` and pins a stable
    // `--session` (the first free argument is the directory to start in, so
    // there is no positional prompt and no resume flag). It has no --model
    // flag: the bare TUI rejects it (only `opencode run` has it), so a model
    // pin is refused instead of killing the pane.
    let opencode = cfg.harness("opencode").unwrap();
    assert_eq!(opencode.prompt, "");
    assert_eq!(
        opencode.args,
        vec!["--prompt", "{task}", "--session", "ses_{session}"]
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
        let text = format!("[harnesses.claude]\nprompt = {}\n", bad);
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

    // A single-quoted value is literal: no escape processing.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = 'a\nb'
        "#,
    )
    .unwrap();
    assert_eq!(layer.harnesses[0].prompt.as_deref(), Some(r"a\nb"));
}

#[test]
fn backslash_is_literal_inside_single_quoted_strings() {
    // A single-quoted (literal) TOML string has no escapes: a backslash
    // before the closing quote does not escape it, so the value is `a\`.
    let layer = parse(
        r#"
        [harnesses.claude]
        prompt = 'a\' # c
        "#,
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
    let layer = parse(
        "[harnesses.claude]\nargs = [\n  \"a]b\",\n  \"c\",\n]\nprompt = \"hi\"\n",
    )
    .unwrap();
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