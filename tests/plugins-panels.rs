mod common;

use common::*;
use std::fs;
use std::path::Path;

/// Write `<root>/.mx/plugins/<name>/plugin.toml`, creating the directories.
fn write_plugin(root: &Path, name: &str, body: &str) {
    let folder = root.join(".mx/plugins").join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("plugin.toml"), body).unwrap();
}

/// A panel manifest: its command prints three lines, and it refreshes every
/// five seconds. `printf` interprets the `\n` the TOML subset unescapes.
const PANEL_MANIFEST: &str = "name = \"panel-demo\"\nkind = \"panel\"\ndescription = \"un panneau de demo\"\ninterval = 5\ncommand = [\"printf\", \"one\\ntwo\\nthree\\n\"]\n";

#[test]
fn show_describes_a_panel_plugin() {
    let p = Project::new("plugins-panels-show");
    write_plugin(&p.dir, "panel-demo", PANEL_MANIFEST);
    let (ok, out, err) = p.run(&["plugins", "show", "panel-demo"]);
    assert!(ok, "show must succeed: {err}");
    assert!(out.contains("kind:        panel"), "kind missing:\n{out}");
    assert!(out.contains("interval:    5"), "interval missing:\n{out}");
    assert!(out.contains("un panneau de demo"), "description missing:\n{out}");
    assert!(out.contains("printf"), "the panel argv is missing:\n{out}");
}

#[test]
fn list_marks_the_plugin_as_a_panel() {
    let p = Project::new("plugins-panels-list");
    write_plugin(&p.dir, "panel-demo", PANEL_MANIFEST);
    let (ok, out, err) = p.run(&["plugins", "list"]);
    assert!(ok, "list must succeed: {err}");
    let line = out
        .lines()
        .find(|line| line.split_whitespace().any(|field| field == "panel-demo"))
        .unwrap_or_else(|| panic!("no line for panel-demo in:\n{out}"));
    let fields: Vec<&str> = line.split_whitespace().collect();
    assert!(fields.contains(&"panel"), "kind missing from: {line}");
    assert!(fields.contains(&"project"), "origin missing from: {line}");
}

#[test]
fn a_panel_is_not_a_core_verb() {
    let p = Project::new("plugins-panels-verb");
    write_plugin(&p.dir, "panel-demo", PANEL_MANIFEST);
    // A panel is loaded and listed, but only a `cli` plugin is dispatched as a
    // verb: running one must be an unknown command, never the panel's argv.
    let (ok, out, err) = p.run(&["panel-demo"]);
    let all = format!("{out}{err}");
    assert!(!ok, "a panel plugin must not run as a verb:\n{all}");
    assert!(
        all.contains("unknown command `panel-demo`"),
        "a panel plugin was dispatched as a verb:\n{all}"
    );
}