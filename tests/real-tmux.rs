//! The launch, send and exit paths against a real tmux.
//!
//! Every other suite talks to a fake tmux that logs its argv, so nothing there
//! notices a command real tmux refuses or reads differently. These run mx with
//! a small `sh` loop as the harness. They need tmux on PATH:
//!
//! ```sh
//! cargo test --test real-tmux -- --ignored
//! ```
//!
//! Each test has its own `TMUX_TMPDIR`, `HOME` and state home under one
//! temporary directory. Its tmux servers are the ones whose socket is there,
//! and [`Lab`] stops exactly those when it is dropped.

mod common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The harness. It records what it was started with and every line it receives
/// in files named after the worker, and obeys two lines: `quit`, and `! CMD`,
/// which runs CMD the way a harness runs a tool.
///
/// Raw input without echo, as a TUI sets it: the terminal's own line editing
/// cuts a line at 4096 bytes.
const HARNESS: &str = r#"#!/bin/sh
out=__LAB__/$MX_AGENT
stty -icanon -echo
pwd > "$out.pwd"
printf '%s' "$MX_BRIEF" > "$out.brief"
printf '%s' "$1" > "$out.task"
echo started >> "$out.starts"
[ "$1" = die ] && { echo fatal: cannot start; exit 3; }
echo ready
while IFS= read -r line; do
  case $line in
    quit) exit 0 ;;
    '! '*) (eval "${line#! }") > "$out.ran" 2>&1; echo "rc=$?" >> "$out.ran" ;;
    *) printf '%s\n' "$line" >> "$out.in" ;;
  esac
done
"#;

struct Lab {
    base: PathBuf,
    project: PathBuf,
}

impl Lab {
    fn new(tag: &str) -> Lab {
        // Short: a unix socket path holds 107 bytes.
        let base = std::env::temp_dir().join(format!("mxrt-{}-{tag}", std::process::id()));
        let project = base.join("proj");
        for dir in ["home", "tmux", "proj/.git"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        let base = base.canonicalize().unwrap();
        let project = project.canonicalize().unwrap();
        let lab = Lab { base, project };
        let harness = lab.base.join("loop.sh");
        fs::write(
            &harness,
            HARNESS.replace("__LAB__", &lab.base.display().to_string()),
        )
        .unwrap();
        make_executable(&harness);
        lab.configure(&lab.project);
        lab
    }

    fn configure(&self, project: &Path) {
        let state = state_dir_in(&self.base.join("state"), project);
        fs::create_dir_all(&state).unwrap();
        fs::write(
            state.join("config.toml"),
            format!(
                "[general]\ndefault_harness = \"loop\"\n\n[harnesses.loop]\ncommand = \"{}\"\nprompt = \"{{task}}\"\n",
                self.base.join("loop.sh").display()
            ),
        )
        .unwrap();
    }

    /// `program` in this lab's world and nowhere else.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        scrub_worker_env(&mut command);
        command
            .current_dir(&self.project)
            .env("HOME", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("home/.config"))
            .env("MX_STATE_HOME", self.base.join("state"))
            .env("TMUX_TMPDIR", self.base.join("tmux"))
            .env("SHELL", "/bin/sh")
            .env("PS1", "prompt> ")
            // What cron, a container or CI gives: no UTF-8 locale.
            .env("LC_ALL", "C")
            .env("TERM", "xterm-256color");
        command
    }

    fn try_mx(&self, args: &[&str]) -> (bool, String) {
        let out = self.command(mx()).args(args).output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    }

    fn mx(&self, args: &[&str]) -> String {
        let (ok, text) = self.try_mx(args);
        assert!(ok, "mx {args:.80?}: {text}");
        text
    }

    fn spawn(&self, name: &str, task: &str) -> String {
        let text = self.mx(&["worker", "spawn", "--name", name, "--task", task]);
        self.wait_for(name, "starts", |starts| starts.contains("started"));
        text
    }

    /// The sockets of this lab's servers, dead ones included.
    fn sockets(&self) -> Vec<PathBuf> {
        fs::read_dir(self.base.join("tmux"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|dir| fs::read_dir(dir.path()).ok())
            .flat_map(|dir| dir.flatten().map(|entry| entry.path()))
            .collect()
    }

    fn tmux(&self, socket: &Path, args: &[&str]) -> (bool, String) {
        let out = self
            .command("tmux")
            .arg("-S")
            .arg(socket)
            .args(args)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
        )
    }

    /// The server of the lab's project.
    fn server(&self) -> PathBuf {
        self.sockets()
            .into_iter()
            .find(|path| path.to_string_lossy().contains("/mx-proj-"))
            .expect("the project has a tmux server")
    }

    fn sessions(&self) -> String {
        self.tmux(&self.server(), &["list-sessions", "-F", "#{session_name}"])
            .1
    }

    fn status(&self, name: &str) -> String {
        let json = self.mx(&["worker", "list", "--json"]);
        json.split("{\"name\":")
            .find(|record| record.starts_with(&format!("\"{name}\"")))
            .and_then(|record| record.split("\"status\":\"").nth(1))
            .and_then(|rest| rest.split('"').next())
            .unwrap_or("absent")
            .to_string()
    }

    fn read(&self, name: &str, what: &str) -> String {
        fs::read_to_string(self.base.join(format!("{name}.{what}"))).unwrap_or_default()
    }

    fn wait_for(&self, name: &str, what: &str, done: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = self.read(name, what);
            if done(&text) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "{name}.{what} never got there: {} bytes, {text:.300?}",
                text.len()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Run `command` inside the worker `name`, as its harness would.
    fn run_in(&self, name: &str, command: &str) -> String {
        let _ = fs::remove_file(self.base.join(format!("{name}.ran")));
        let socket = self.server();
        let line = format!("! {command}");
        let target = format!("=mx-{name}:");
        assert!(
            self.tmux(&socket, &["send-keys", "-t", &target, "-l", "--", &line])
                .0
        );
        assert!(self.tmux(&socket, &["send-keys", "-t", &target, "Enter"]).0);
        self.wait_for(name, "ran", |text| text.contains("rc="))
    }
}

/// The user's own tmux: another server, with a shell in session `main`.
struct UserTmux<'a> {
    lab: &'a Lab,
    socket: PathBuf,
}

impl UserTmux<'_> {
    fn start(lab: &Lab) -> UserTmux<'_> {
        let start = ["-L", "user", "new-session", "-d", "-s", "main"];
        let mut tmux = lab.command("tmux");
        tmux.args(start).args(["-x", "100", "-y", "30", "sh"]);
        assert!(tmux.status().unwrap().success());
        let socket = lab
            .sockets()
            .into_iter()
            .find(|path| path.ends_with("user"))
            .unwrap();
        let user = UserTmux { lab, socket };
        // Typed any earlier, a line is echoed above the first prompt.
        user.until("the shell starts", || user.screen().starts_with("prompt>"));
        user
    }

    fn run(&self, args: &[&str]) -> String {
        let (ok, text) = self.lab.tmux(&self.socket, args);
        assert!(ok, "tmux {args:?}");
        text
    }

    fn keys(&self, keys: &[&str]) {
        self.run(&[&["send-keys", "-t", "=main:"], keys].concat());
    }

    fn screen(&self) -> String {
        self.run(&["capture-pane", "-p", "-t", "=main:"])
    }

    fn format(&self, format: &str) -> String {
        let text = self.run(&["display-message", "-p", "-t", "=main:", format]);
        text.trim_end().to_string()
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}: {}", self.screen());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for socket in self.sockets() {
            self.tmux(&socket, &["kill-server"]);
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Text that a shell, a tmux format or a tmux command line would change.
const SPECIAL: &str = r#"- it's "q" `id` $HOME $(id) #{pane_id} #S \' é a;b \;"#;

#[test]
#[ignore = "needs a real tmux"]
fn a_worker_runs_and_receives_every_message_verbatim() {
    let lab = Lab::new("send");
    let said = lab.spawn("w", SPECIAL);
    assert!(
        !said.contains("warning"),
        "a first spawn has nothing to warn about: {said}"
    );
    assert_eq!(lab.read("w", "task"), SPECIAL);
    assert_eq!(lab.status("w"), "running");
    assert_eq!(lab.sessions(), "mx-w\n");
    let (_, limit) = lab.tmux(
        &lab.server(),
        &["display-message", "-p", "-t", "=mx-w:", "#{history_limit}"],
    );
    assert_eq!(limit, "2000\n");

    let big = "0123456789abcdef".repeat(1200);
    let messages = ["one line", SPECIAL, "first\n  second\nthird;", &big];
    let mut expected = String::new();
    for message in messages {
        lab.mx(&["worker", "send", "w", message]);
        expected.push_str(message);
        expected.push('\n');
        let got = lab.wait_for("w", "in", |text| text.len() >= expected.len());
        assert!(
            got == expected,
            "sent {message:.80?}, the harness has {got:.300?}"
        );
    }
}

#[test]
#[ignore = "needs a real tmux"]
fn a_worker_starts_in_its_directory_whatever_the_name() {
    let lab = Lab::new("dir");
    let names = ["C#Sharp", "#(touch pwned)", "#{pane_id}#[x] ##", "end;"];
    for (i, name) in names.into_iter().enumerate() {
        let dir = lab.base.join(name);
        fs::create_dir_all(&dir).unwrap();
        let (worker, dir) = (format!("d{i}"), dir.display().to_string());
        lab.mx(&[
            "worker", "spawn", "--name", &worker, "--dir", &dir, "--task", "x",
        ]);
        let pwd = lab.wait_for(&worker, "pwd", |text| text.ends_with('\n'));
        assert_eq!(pwd, format!("{dir}\n"));
    }
}

#[test]
#[ignore = "needs a real tmux"]
fn a_task_over_the_tmux_message_limit_arrives_whole() {
    let lab = Lab::new("task");
    let task = format!("{SPECIAL}\n{}\nend;", "0123456789abcdef".repeat(1280));
    lab.spawn("w", &task);
    assert_eq!(lab.read("w", "task"), task);
    assert!(lab.read("w", "brief").contains("mx worker"), "no MX_BRIEF");
    // The script holds the task, so it must not outlive its launch.
    let left = state_dir_in(&lab.base.join("state"), &lab.project).join("launch");
    assert_eq!(fs::read_dir(left).unwrap().count(), 0, "a script was left");

    lab.mx(&["worker", "restart", "w", "--fresh"]);
    lab.wait_for("w", "starts", |text| text.lines().count() == 2);
    assert_eq!(lab.read("w", "task"), task);

    // Over what Linux can exec, the refusal comes before anything is stopped.
    let config = state_dir_in(&lab.base.join("state"), &lab.project).join("config.toml");
    let text = fs::read_to_string(&config).unwrap();
    let args = format!("args = [\"{}\"]\nprompt", "x".repeat(140_000));
    fs::write(&config, text.replace("prompt", &args)).unwrap();
    let (ok, said) = lab.try_mx(&["worker", "restart", "w"]);
    assert!(!ok && said.contains("too long"), "{said:.300}");
    assert_eq!(lab.status("w"), "running");
    assert_eq!(lab.sessions(), "mx-w\n");
}

#[test]
#[ignore = "needs a real tmux"]
fn an_ending_harness_reads_as_exited_and_a_dead_one_fails_the_spawn() {
    let lab = Lab::new("exit");
    lab.spawn("w", "x");
    // The pane is dead before mx can confirm the delivery, and it says so.
    lab.try_mx(&["worker", "send", "w", "quit"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while lab.status("w") != "exited" {
        assert!(Instant::now() < deadline, "still {}", lab.status("w"));
        std::thread::sleep(Duration::from_millis(100));
    }

    let (ok, said) = lab.try_mx(&["worker", "spawn", "--name", "dead", "--task", "die"]);
    assert!(!ok, "{said}");
    assert!(said.contains("exited immediately"), "{said}");
    assert!(said.contains("fatal: cannot start"), "{said}");

    // Present, so the preflight passes, but nothing the shell can run.
    fs::write(lab.base.join("loop.sh"), "#!/nonexistent/sh\n").unwrap();
    let (ok, said) = lab.try_mx(&["worker", "spawn", "--name", "gone", "--task", "x"]);
    assert!(!ok && said.contains("is not installed"), "{said}");
    assert_eq!(lab.status("dead"), "absent");
    assert_eq!(lab.status("gone"), "absent");
    assert_eq!(lab.sessions(), "mx-w\n");
}

#[test]
#[ignore = "needs a real tmux"]
fn restart_kill_and_restore_after_the_server_died() {
    let lab = Lab::new("life");
    lab.spawn("a", "x");
    lab.spawn("b", "y");
    lab.mx(&["worker", "restart", "a"]);
    lab.wait_for("a", "starts", |text| text.lines().count() == 2);
    assert_eq!(lab.sessions(), "mx-a\nmx-b\n");
    lab.mx(&["worker", "kill", "b", "--forget"]);
    assert_eq!(lab.sessions(), "mx-a\n");
    assert_eq!(lab.status("b"), "absent");

    // From here on this harness can resume, so the task is not sent again.
    assert_eq!(lab.read("a", "task"), "x");
    let config = state_dir_in(&lab.base.join("state"), &lab.project).join("config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text + "resume_args = [\"--continue\"]\n").unwrap();
    let server = lab.server();
    assert!(lab.tmux(&server, &["kill-server"]).0);
    while lab.tmux(&server, &["list-sessions"]).0 {}
    let said = lab.mx(&["restore"]);
    assert!(said.contains("restored"), "{said}");
    lab.wait_for("a", "starts", |text| text.lines().count() == 3);
    assert_eq!(lab.read("a", "task"), "--continue");
    assert_eq!(lab.sessions(), "mx-a\n");
}

#[test]
#[ignore = "needs a real tmux"]
fn a_team_of_five_starts() {
    let lab = Lab::new("team");
    let members: Vec<String> = (0..5)
        .map(|i| format!("{{\"name\":\"t{i}\",\"task\":\"job {i}\"}}"))
        .collect();
    let spec = lab.base.join("team.json");
    fs::write(&spec, format!("{{\"workers\":[{}]}}", members.join(","))).unwrap();
    let said = lab.mx(&["worker", "spawn-team", "--file", &spec.to_string_lossy()]);
    assert!(said.contains("\"failed\":[]"), "{said}");
    for i in 0..5 {
        let name = format!("t{i}");
        lab.wait_for(&name, "task", |text| text == format!("job {i}"));
        assert_eq!(lab.status(&name), "running");
    }
    assert_eq!(lab.sessions(), "mx-t0\nmx-t1\nmx-t2\nmx-t3\nmx-t4\n");
}

/// The user works in a tmux of their own; the project has another server.
#[test]
#[ignore = "needs a real tmux"]
fn the_users_own_tmux_can_spawn_open_and_come_back() {
    let lab = Lab::new("user");
    let bin = mx().display().to_string();
    let user = UserTmux::start(&lab);
    // P0-05: this pane has no record, and it is no worker.
    let typed = format!("{bin} worker spawn --name w --task x");
    user.keys(&[&typed, "Enter"]);
    user.until("spawn from the user's pane", || {
        !lab.read("w", "starts").is_empty()
    });
    // P1-01: this terminal is a client of the user's server, not the project's.
    let typed = format!("{bin} worker open w");
    user.keys(&[&typed, "Enter"]);
    user.until("open from the user's pane", || {
        lab.tmux(&lab.server(), &["list-clients", "-F", "#{session_name}"])
            .1
            == "mx-w\n"
    });
}

#[test]
#[ignore = "needs a real tmux"]
fn the_dashboard_opens_a_worker_and_gives_the_terminal_back() {
    let lab = Lab::new("dash");
    lab.spawn("painter", "x");
    let user = UserTmux::start(&lab);
    let clients = || {
        lab.tmux(&lab.server(), &["list-clients", "-F", "#{session_name}"])
            .1
    };
    let listed = || {
        let screen = user.screen();
        let row = screen.lines().find(|line| line.contains("painter"));
        user.format("#{alternate_on}") == "1"
            && row.is_some_and(|row| row.contains("loop"))
            && screen.contains("workers 1")
            && screen.contains("q quit")
    };
    let typed = format!("echo before; {}", mx().display());
    user.keys(&[&typed, "Enter"]);
    user.until("the dashboard lists the worker", listed);

    user.keys(&["Enter"]);
    user.until("enter opens the worker", || clients() == "mx-painter\n");
    user.keys(&["hello", "Enter"]);
    lab.wait_for("painter", "in", |text| text == "hello\n");
    user.keys(&["C-b", "d"]);
    user.until("detaching brings the dashboard back", || {
        clients().is_empty() && listed()
    });

    user.keys(&["q"]);
    user.until("q gives the prompt back", || {
        user.format("#{alternate_on}") == "0" && user.screen().trim_end().ends_with("\nprompt>")
    });
    let screen = user.screen();
    assert!(screen.contains("\nbefore\n"), "{screen}");
    assert!(!screen.contains("q quit"), "{screen}");
    let modes = "#{cursor_flag} #{wrap_flag} #{mouse_any_flag}";
    assert_eq!(user.format(modes), "1 1 0");
    // The line is echoed, and Enter runs it.
    user.keys(&["echo ty''ped", "Enter"]);
    user.until("typing works", || {
        let screen = user.screen();
        screen.contains("\nprompt> echo ty''ped\ntyped\n")
    });
    assert_eq!(lab.status("painter"), "running");
}

/// Identity through the pane alone, with the variables mx exports removed.
#[test]
#[ignore = "needs a real tmux"]
fn a_worker_is_itself_and_never_a_namesake() {
    let lab = Lab::new("who");
    let other = lab.base.join("other");
    fs::create_dir_all(other.join(".git")).unwrap();
    lab.configure(&other);
    lab.spawn("tests", "x");
    let bin = mx().display().to_string();
    let bare = "env -u MX_AGENT -u MX_WORKER -u MX_TMUX_SOCKET -u MX_PROJECT";

    let spawn = format!("{bin} worker spawn --task x --name");
    let said = lab.run_in("tests", &format!("{bare} {spawn} kid"));
    assert!(said.contains("rc=0"), "{said}");
    // A harness that runs its tools on a pty of its own.
    let nested = format!("{bare} script -qec '{spawn} pty' /dev/null");
    let said = lab.run_in("tests", &nested);
    assert!(said.contains("rc=0"), "{said}");
    let listed = lab.mx(&["worker", "list", "--json"]);
    assert_eq!(
        listed.matches("\"parent\":\"tests\"").count(),
        2,
        "{listed}"
    );

    // Its child is its own to close, the user's other worker is not.
    lab.spawn("beside", "x");
    let said = lab.run_in(
        "tests",
        &format!("{bare} {bin} worker kill beside --forget --force"),
    );
    assert!(said.contains("only close its own descendants"), "{said}");
    let said = lab.run_in("tests", &format!("{bare} {bin} worker kill kid --forget"));
    assert!(said.contains("rc=0"), "{said}");
    assert!(lab.sessions().contains("mx-beside\n"));
    assert!(!lab.sessions().contains("mx-kid\n"));

    // P1-26: the other project has no `tests`, and this one must survive.
    let elsewhere = format!("{bin} --root {} worker", other.display());
    lab.run_in("tests", &format!("{elsewhere} kill tests --forget"));
    let said = lab.run_in("tests", &format!("{elsewhere} spawn --name x --task x"));
    assert!(said.contains("cannot spawn"), "{said}");
    assert_eq!(lab.status("tests"), "running");
    assert!(lab.sessions().contains("mx-tests\n"));
}
