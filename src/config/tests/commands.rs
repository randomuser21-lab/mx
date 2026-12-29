use crate::config::build::expand_model;
use crate::config::{expand, Config, Harness, Vars};

#[test]
fn commands_quote_user_text() {
    let cfg = Config::default();
    let h = cfg.harness("claude").unwrap();
    let vars = Vars {
        name: "r",
        task: "fix it's $HOME `now`",
        dir: "/tmp",
        session: "mx-r",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    let cmd = h.build_command(&vars);
    assert_eq!(cmd, "claude 'fix it'\\''s $HOME `now`'");
}

#[test]
fn empty_task_opens_interactively() {
    let cfg = Config::default();
    let h = cfg.harness("pi").unwrap();
    let vars = Vars {
        name: "r",
        task: "",
        dir: "/tmp",
        session: "mx-r",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    assert_eq!(h.build_command(&vars), "pi");
}

#[test]
fn placeholders_are_expanded_once() {
    let vars = Vars {
        name: "r",
        task: "document {dir} and {name}",
        dir: "/secret/path",
        session: "mx-r",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    assert_eq!(expand("{task}", &vars), "document {dir} and {name}");
    assert_eq!(
        expand("{dir}/{task}", &vars),
        "/secret/path/document {dir} and {name}"
    );
}

#[test]
fn model_is_only_a_model_args_placeholder() {
    let vars = Vars {
        name: "r",
        task: "say {model}",
        dir: "/tmp",
        session: "s",
        orchestrator: "m",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "sonnet",
    };
    assert_eq!(expand("{task}", &vars), "say {model}");
    assert_eq!(expand("{model}", &vars), "{model}");
    assert_eq!(expand_model("--model={model}", &vars), "--model=sonnet");
}

#[test]
fn objective_text_placeholder_expands_once() {
    let vars = Vars {
        name: "r",
        task: "",
        dir: "/tmp",
        session: "s",
        orchestrator: "m",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "ship-it",
        objective_text: "the goal mentions {name} literally",
        model: "",
    };
    assert_eq!(
        expand("[{objective_text}]", &vars),
        "[the goal mentions {name} literally]",
        "the objective document is a value: single pass, never rescanned"
    );
}

#[test]
fn unknown_placeholder_is_literal() {
    let vars = Vars {
        name: "r",
        task: "",
        dir: "/tmp",
        session: "s",
        orchestrator: "m",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    assert_eq!(expand("a {unknown} b {name}", &vars), "a {unknown} b r");
    assert_eq!(expand("unterminated {name", &vars), "unterminated {name");
}

#[test]
fn command_with_spaces_is_quoted() {
    let h = Harness {
        name: "custom".into(),
        label: "Custom".into(),
        command: "/opt/My Tools/agent".into(),
        args: vec![],
        prompt: String::new(),
        brief_args: vec![],
        resume_args: vec![],
        model_args: vec![],
        models: vec![],
        models_command: vec![],
        models_json_key: String::new(),
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    };
    let vars = Vars {
        name: "r",
        task: "",
        dir: "/tmp",
        session: "s",
        orchestrator: "m",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    assert_eq!(h.build_command(&vars), "'/opt/My Tools/agent'");
}

#[test]
fn home_placeholder_expands_but_not_in_a_task() {
    let cfg = Config::default();
    let h = cfg.harness("claude").unwrap();
    let vars = Vars {
        name: "r",
        task: "x",
        dir: "/tmp",
        session: "s",
        orchestrator: "m",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "/home/u",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    assert_eq!(expand("{home}/.codex", &vars), "/home/u/.codex");
    // A task that mentions {home} must stay literal.
    assert_eq!(h.build_command(&vars), "claude x");
}

/// `--task "- fix A"` must reach the harness as a task, not as an option. Only
/// the harnesses known to honour `--` get it.
#[test]
fn a_task_starting_with_a_dash_follows_an_end_of_options() {
    let cfg = Config::default();
    let mut vars = Vars {
        name: "r",
        task: "- fix A",
        dir: "/tmp",
        session: "s",
        orchestrator: "m",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    for name in ["claude", "codex", "pi"] {
        let cmd = cfg.harness(name).unwrap().build_command(&vars);
        assert!(cmd.ends_with(" -- '- fix A'"), "{name}: {cmd}");
    }
    let cmd = cfg.harness("omp").unwrap().build_command(&vars);
    assert!(!cmd.contains(" -- "), "{cmd}");
    vars.task = "fix - A";
    let cmd = cfg.harness("claude").unwrap().build_command(&vars);
    assert_eq!(cmd, "claude 'fix - A'");
}
