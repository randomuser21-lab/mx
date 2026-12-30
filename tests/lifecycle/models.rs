use crate::common::*;
use std::fs;

/// Model discovery: the static list and the command-driven list both answer,
/// and an unknown harness fails loudly.
#[test]
fn models_lists_a_harness_from_its_command_then_its_static_list() {
    let p = Project::new("models-cmd");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["models", "claude", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"claude","models":["sonnet","opus","haiku"]}"#
    );

    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.plain]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"a\\\\nb\\\\n\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "plain"]);
    assert!(ok, "{err}");
    assert_eq!(out, "a\nb\n");

    let (ok, _, err) = p.run(&["models", "nope"]);
    assert!(!ok);
    assert!(err.contains("nope"), "{err}");
}

/// A harness that prints its catalog as JSON declares the key to collect;
/// `enabled = false` removes a harness from spawn and from `mx doctor`.
#[test]
fn models_reads_a_json_catalog_and_a_disabled_harness_is_gone() {
    let p = Project::new("models-json");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.jsony]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"{\\\"models\\\":[{\\\"selector\\\":\\\"a/1\\\"},{\\\"selector\\\":\\\"b/2\\\"}]}\"]\n\
         models_json_key = \"selector\"\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "jsony", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), r#"{"harness":"jsony","models":["a/1","b/2"]}"#);

    // A catalog printed as one array under the key (fx's `ids`) reads in
    // order, not as nothing.
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.arrayy]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"{\\\"kind\\\":\\\"models\\\",\\\"ids\\\":[\\\"a/1\\\",\\\"b/2\\\"]}\"]\n\
         models_json_key = \"ids\"\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "arrayy", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), r#"{"harness":"arrayy","models":["a/1","b/2"]}"#);

    // Disabling the default harness makes the bare spawn fail loudly rather
    // than fall back to a harness the machine cannot run. The default moves to
    // an enabled harness first: a config whose default harness is disabled is
    // rejected outright by config::normalize.
    let mut text = fs::read_to_string(&config).unwrap();
    text = text.replace("[harnesses.claude]", "[harnesses.claude]\nenabled = false");
    text = text.replace(
        "default_harness = \"claude\"",
        "default_harness = \"codex\"",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok || !err.is_empty());
    assert!(!out.contains("claude"), "{out}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "d",
        "--harness",
        "claude",
        "--task",
        "x",
    ]);
    assert!(!ok, "a disabled harness must not spawn");
    assert!(err.contains("claude"), "{err}");
    // CLI-05: the "(available: ...)" list names only enabled harnesses.
    let available = err.split("(available:").nth(1).unwrap_or("");
    assert!(
        !available.contains("claude"),
        "a disabled harness listed as available: {err}"
    );
}

/// A harness that prints a table is read by column: the header row is dropped
/// and only the model field is kept.
#[test]
fn models_reads_a_table_by_column() {
    let p = Project::new("models-table");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.tabled]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"provider  model  context\\\\novh-proxy  kilo:a/free  1.0M\\\\novh-proxy  kilo:b/free  256K\\\\n\"]\n\
         models_column = 2\n\
         models_skip_lines = 1\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "tabled", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"tabled","models":["kilo:a/free","kilo:b/free"]}"#
    );
}

/// A `models_command` that exits non-zero surfaces its stderr. The static list
/// answers in its place; without one the command fails.
#[test]
fn models_command_failure_surfaces_stderr_and_falls_back() {
    let p = Project::new("models-fail");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.boom]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"fallback\"]\n\
         models_command = [\"sh\", \"-c\", \"echo kaboom >&2; exit 3\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "boom"]);
    assert!(ok, "the static list answers: {err}");
    assert_eq!(out, "fallback\n");
    assert!(err.contains("kaboom"), "stderr must be surfaced: {err}");

    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text.replace("models = [\"fallback\"]\n", "")).unwrap();
    let (ok, _, err) = p.run(&["models", "boom"]);
    assert!(!ok, "a failing models_command with no fallback must fail");
    assert!(err.contains("kaboom"), "stderr must be surfaced: {err}");
}

/// A `models_command` that prints nothing falls back to the static `models`
/// list rather than reporting an empty catalog.
#[test]
fn models_command_with_no_output_falls_back_to_static_list() {
    let p = Project::new("models-quiet");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.quiet]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"static1\", \"static2\"]\n\
         models_command = [\"true\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "quiet", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"quiet","models":["static1","static2"]}"#
    );
}

/// A `models_json_key` whose command prints unparsable JSON collects nothing,
/// so the static `models` list answers instead of an empty catalog.
#[test]
fn models_json_key_on_unparsable_output_falls_back_to_static_list() {
    let p = Project::new("models-badjson");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.badjson]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"fb1\", \"fb2\"]\n\
         models_command = [\"printf\", \"not json {{{\"]\n\
         models_json_key = \"selector\"\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "badjson", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"badjson","models":["fb1","fb2"]}"#
    );
}
