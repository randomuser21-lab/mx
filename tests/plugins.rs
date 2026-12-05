mod common;

use common::*;
use std::fs;
use std::path::Path;

/// Write `<root>/plugins/<dir>/plugin.toml`, creating the directories. `dir`
/// is the folder name, which the contract requires to equal `name` inside the
/// manifest; the mismatch case passes a different folder on purpose.
fn write_plugin(root: &Path, dir: &str, body: &str) {
    let folder = root.join("plugins").join(dir);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("plugin.toml"), body).unwrap();
}

/// The line `list` prints for one plugin, so a test can assert on that line
/// alone instead of on the whole table.
fn plugin_line<'a>(out: &'a str, name: &str) -> &'a str {
    out.lines()
        .find(|line| line.split_whitespace().any(|field| field == name))
        .unwrap_or_else(|| panic!("no line for {name} in:\n{out}"))
}

#[test]
fn list_without_any_manifest_says_no_plugin_is_configured() {
    let p = Project::new("plugins-empty");
    let (ok, out, err) = p.run(&["plugins", "list"]);
    assert!(ok, "list must succeed on an empty project: {err}");
    assert_eq!(
        out.trim(),
        "no plugin is configured (add .mx/plugins/<name>/plugin.toml)",
        "{out}"
    );
}

#[test]
fn list_shows_a_cli_plugin_with_the_project_origin() {
    let p = Project::new("plugins-list");
    write_plugin(
        &p.dir.join(".mx"),
        "demo",
        "name = \"demo\"\nkind = \"cli\"\ndescription = \"un plugin de demo\"\ncommand = [\"echo\", \"hello\"]\n",
    );
    let (ok, out, err) = p.run(&["plugins", "list"]);
    assert!(ok, "list must succeed: {err}");
    let line = plugin_line(&out, "demo");
    assert!(line.contains("cli"), "kind missing from: {line}");
    assert!(line.contains("project"), "origin missing from: {line}");
}

#[test]
fn list_json_has_the_documented_shape() {
    let p = Project::new("plugins-json");
    write_plugin(
        &p.dir.join(".mx"),
        "json-demo",
        "name = \"json-demo\"\nkind = \"cli\"\ndescription = \"json\"\ncommand = [\"echo\", \"x\"]\n",
    );
    let (ok, out, err) = p.run(&["plugins", "list", "--json"]);
    assert!(ok, "list --json must succeed: {err}");
    let object = "{\"name\":\"json-demo\",\"kind\":\"cli\",\"origin\":\"project\",\"enabled\":true,\"requires\":[]}";
    assert_eq!(out.trim(), format!("{{\"plugins\":[{object}]}}"), "{out}");
}

#[test]
fn show_prints_the_command_argv() {
    let p = Project::new("plugins-show");
    write_plugin(
        &p.dir.join(".mx"),
        "show-demo",
        "name = \"show-demo\"\nkind = \"cli\"\ndescription = \"montre l argv\"\ncommand = [\"printf\", \"plugin-argv\"]\n",
    );
    let (ok, out, err) = p.run(&["plugins", "show", "show-demo"]);
    assert!(ok, "show must succeed: {err}");
    assert!(out.contains("show-demo"), "{out}");
    assert!(out.contains("cli"), "{out}");
    assert!(out.contains("project"), "{out}");
    assert!(out.contains("printf"), "argv[0] missing from:\n{out}");
    assert!(out.contains("plugin-argv"), "argv[1] missing from:\n{out}");
}

#[test]
fn validate_accepts_a_valid_manifest_and_rejects_each_invalid_one() {
    let p = Project::new("plugins-validate");
    let root = p.dir.join(".mx");
    write_plugin(
        &root,
        "validate-ok",
        "name = \"validate-ok\"\nkind = \"cli\"\ndescription = \"valide\"\ncommand = [\"echo\", \"ok\"]\n",
    );
    let ok_path = root.join("plugins/validate-ok/plugin.toml");
    let (ok, out, err) = p.run(&["plugins", "validate", ok_path.to_str().unwrap()]);
    assert!(ok, "validate must accept a valid manifest: {err}");
    assert!(out.contains("ok: validate-ok (cli)"), "{out}");

    // One manifest per rejection reason, each in its own folder so a failure
    // names the case that produced it.
    let cases: [(&str, &str, &str); 7] = [
        (
            "kind-inconnu",
            "bad-kind",
            "name = \"bad-kind\"\nkind = \"widget\"\ndescription = \"x\"\ncommand = [\"echo\"]\n",
        ),
        (
            "command-vide",
            "bad-command",
            "name = \"bad-command\"\nkind = \"cli\"\ndescription = \"x\"\ncommand = []\n",
        ),
        (
            "requires-spawn",
            "bad-requires",
            "name = \"bad-requires\"\nkind = \"cli\"\ndescription = \"x\"\ncommand = [\"echo\"]\nrequires = [\"SPAWN\"]\n",
        ),
        (
            "replaces-joker",
            "bad-replaces",
            "name = \"bad-replaces\"\nkind = \"cli\"\ndescription = \"x\"\ncommand = [\"echo\"]\nreplaces = \"sp*w\"\n",
        ),
        (
            "schema-version-2",
            "bad-schema",
            "schema_version = 2\nname = \"bad-schema\"\nkind = \"cli\"\ndescription = \"x\"\ncommand = [\"echo\"]\n",
        ),
        (
            "dossier-differe",
            "folder-mismatch",
            "name = \"other-name\"\nkind = \"cli\"\ndescription = \"x\"\ncommand = [\"echo\"]\n",
        ),
        (
            "cle-inconnue",
            "bad-key",
            "name = \"bad-key\"\nkind = \"cli\"\ndescription = \"x\"\ncommand = [\"echo\"]\nbogus = 1\n",
        ),
    ];
    for (case, folder, body) in cases {
        write_plugin(&root, folder, body);
        let path = root.join("plugins").join(folder).join("plugin.toml");
        let (ok, out, err) = p.run(&["plugins", "validate", path.to_str().unwrap()]);
        assert!(!ok, "validate must reject {case}:\n{out}\n{err}");
        assert!(
            !out.trim().is_empty() || !err.trim().is_empty(),
            "validate must explain why it rejected {case}"
        );
    }
}

#[test]
fn a_disabled_plugin_is_hidden_from_list_but_visible_to_show() {
    let p = Project::new("plugins-disabled");
    write_plugin(
        &p.dir.join(".mx"),
        "off-demo",
        "name = \"off-demo\"\nkind = \"cli\"\ndescription = \"desactive\"\ncommand = [\"echo\", \"off\"]\nenabled = false\n",
    );
    let (ok, out, err) = p.run(&["plugins", "list"]);
    assert!(ok, "list must succeed: {err}");
    assert!(!out.contains("off-demo"), "disabled plugin leaked into list:\n{out}");

    let (ok, out, err) = p.run(&["plugins", "show", "off-demo"]);
    assert!(ok, "show must find a disabled plugin: {err}");
    assert!(out.contains("off-demo"), "{out}");
    assert!(out.contains("cli"), "{out}");
}

#[test]
fn the_home_scope_is_read_first_and_the_project_scope_wins() {
    let p = Project::new("plugins-scope");
    let home = p.dir.join("home");
    write_plugin(
        &home.join(".mx"),
        "dup",
        "name = \"dup\"\nkind = \"cli\"\ndescription = \"from home\"\ncommand = [\"echo\", \"home\"]\n",
    );
    write_plugin(
        &p.dir.join(".mx"),
        "dup",
        "name = \"dup\"\nkind = \"cli\"\ndescription = \"from project\"\ncommand = [\"echo\", \"project\"]\n",
    );
    let home_arg = home.to_str().unwrap();
    let envs = [("HOME", home_arg)];

    let (ok, out, err) = p.run_env(&["plugins", "list"], &envs);
    assert!(ok, "list must succeed: {err}");
    assert_eq!(
        out.matches("dup").count(),
        1,
        "the project manifest must shadow the home one:\n{out}"
    );
    let line = plugin_line(&out, "dup");
    assert!(line.contains("project"), "origin must be project: {line}");

    let (ok, out, err) = p.run_env(&["plugins", "show", "dup"], &envs);
    assert!(ok, "show must succeed: {err}");
    assert!(out.contains("from project"), "project description missing:\n{out}");
    assert!(
        !out.contains("from home"),
        "the home manifest must not be shown:\n{out}"
    );
    assert!(out.contains("project"), "origin must be project:\n{out}");
}