#![warn(unfulfilled_lint_expectations)]
// Shared helpers every crate imports through `use common::*`; the ones a
// given crate does not exercise would read as dead in that crate alone.
#![expect(dead_code)]

// Shared harness for the mx integration tests, moved verbatim out of the old
// tests/integration.rs. Each tests/*.rs, and tests/lifecycle/, is its own
// crate, so every helper is `pub` and imported per file with `use common::*;`.
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
pub(crate) fn mx() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mx"))
}

/// Remove every variable mx exports into a worker session, and every one of the
/// user's session that mx or a harness adapter reads. A test run from inside an
/// mx worker would otherwise inherit an identity or a socket, and one run by a
/// developer that developer's configuration. Keep this in sync with the spawn
/// environment in src/worker/ and with the `env::var` calls of src/.
pub(crate) fn scrub_worker_env(command: &mut Command) {
    for key in [
        "MX_AGENT",
        "MX_AGENT_SESSION",
        "MX_BIN",
        "MX_BRIEF",
        "MX_DEPTH",
        "MX_FEEDBACK_FILE",
        "MX_ORCHESTRATOR",
        "MX_PARENT",
        "MX_PROJECT",
        "MX_TMUX_SOCKET",
        "MX_WORKER",
        "TMUX",
        "TMUX_PANE",
        "TMUX_TMPDIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "COLUMNS",
        "FREEBUFF_CONFIG_DIR",
        "LINES",
        "NO_COLOR",
        "UNHARNESSED_CODING_AGENT_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        command.env_remove(key);
    }
}

/// `mx args`, run as [`isolated_command`] runs a program.
pub(crate) fn mx_command(dir: &Path, args: &[&str]) -> Command {
    isolated_command(&mx(), dir, args)
}

/// `program args`, run in the project at `dir` with its fake tmux first on
/// `PATH` and nothing of the developer's environment: no worker variable, no
/// real home, configuration or state.
pub(crate) fn isolated_command(program: &Path, dir: &Path, args: &[&str]) -> Command {
    let path = std::env::var("PATH").unwrap_or_default();
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("PATH", format!("{}:{path}", dir.display()));
    scrub_worker_env(&mut command);
    command
        .env("MX_STATE_HOME", dir.join("state-home"))
        .env("HOME", dir.join("test-home"));
    command
}

/// Whether the suite runs as root, which no permission bit stops. A test that
/// needs a refused write calls this, and skips what it cannot show.
pub(crate) fn running_as_root(skipped: &str) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let root = fs::metadata("/proc/self").unwrap().uid() == 0;
    if root {
        eprintln!("SKIPPED: {skipped}: root ignores permission bits");
    }
    root
}

/// Body of the fake `tmux` script `Project::new` installs; `__MX_FAKE_DIR__`
/// is replaced with the shell-quoted project dir before it is written.
///
/// State is per tmux server, not one shared file: the default server (no
/// `-L`, and `-L default` -- the same real server) keeps the legacy
/// `sessions` file, every `-L <key>` server gets `sessions-<key>`.
/// `Project::set_fake_sessions` also writes `sessions-seed`, which the fake
/// copies into a named socket's state file the first time it sees that
/// socket, so a fixture written before the first spawn is visible on
/// whichever socket mx resolves. `sockets` holds one line per invocation,
/// aligned with `tmux.log`; an empty line is a default-server call, so
/// default calls are visible without changing the verb-first log shape.
/// `tmux.log` is one line per invocation with argv shell-quoted (bare when
/// every byte is in `[A-Za-z0-9_@%+=:,./-]`, else single-quoted with
/// `'\''`, `\\`, `\n`, `\t`, `\r` escapes) and the `-L` global stripped;
/// `timeline.log` reconstructs the `-L` form. `pane-ttys` holds
/// `<session>\t<tty>` lines (see `Project::set_pane_tty`).
///
/// Failure knobs are env vars read by the fake: `MX_FAKE_<VERB>_FAIL=1`
/// fails the verb with a default stderr line, `=text` fails it with `text`
/// as stderr, and `MX_FAKE_<VERB>_EXIT=n` sets the exit code. Verbs:
/// `HAS_SESSION`, `NEW_SESSION`, `RESPAWN_PANE`, `LIST_PANES`,
/// `LIST_SESSIONS`, `CAPTURE_PLAIN`, `CAPTURE_ALT`, `SEND_KEYS`,
/// `PASTE_BUFFER`, `LOAD_BUFFER`, `DELETE_BUFFER`, `KILL_SESSION`,
/// `KILL_SERVER`, `SET_OPTION`, `SET_ENVIRONMENT`, `BIND_KEY`,
/// `SWITCH_CLIENT`, `ATTACH_SESSION`, `DISPLAY_MESSAGE` (segment knobs also
/// fire inside `;`-chained invocations). Every one of those is set by a test in
/// `tests/tmux-failures.rs` or `tests/attach.rs` except two: `LIST_SESSIONS`,
/// which only costs `mx doctor` a count, and `KILL_SERVER`, a verb this binary
/// never calls (sessions are killed one at a time). Older knobs keep their meaning:
/// `MX_FAKE_TMUX_FAIL`, `MX_FAKE_TMUX_REBOOT`, `MX_FAKE_PANE_DEAD` (now also
/// the `-a` sweep), `MX_FAKE_PANE_TTY` (`1` = caller's tty, a `/dev/pts/N`
/// value = that tty for every session; the per-session map wins),
/// `MX_FAKE_PANE`, `MX_FAKE_ALT`, `MX_FAKE_CMD`, `MX_FAKE_ACTIVITY`,
/// `MX_FAKE_TMUX_VERSION`, `MX_FAKE_CLIENT_TTY`, `MX_FAKE_NO_PANE_ID` (the
/// sweep's 5th `pane_id` column is emitted empty, as an older tmux would),
/// and `MX_FAKE_LIST_PANES_TRUNCATED` (the sweep emits the session column
/// only). Pane ids: every session gets a stable `%N` pane id in
/// list-panes formats asking for `pane_id` (the five-column sweep ends
/// with `pane_id`; the targeted locate is `%N<TAB>dead`; `%0`/dead=1 when
/// absent), a new id is assigned on new-session and respawn-pane and
/// dropped on
/// kill-session, and `-t %N` targets resolve back to their session. The
/// assign/respawn churn is how a restart between locate and send is faked.
/// `MX_FAKE_PANE_MOVES=1` ends the plain capture with a line that changes on
/// every call; `MX_FAKE_COMPOSER=<prompt>` fakes a harness that swallows Enter:
/// typed text stays on a `<prompt>` line, above the `MX_FAKE_PANE` text.
/// Unknown verbs exit 1 like real tmux. Concurrent calls are served one at a
/// time, behind the `fake.lock` directory.
const FAKE_TMUX_SCRIPT: &str = r#"#!/bin/sh
# Byte-wise operations everywhere: pattern removals and printf precision
# then agree on one byte per step, so multibyte argv survives quoting intact.
LC_ALL=C
export LC_ALL
# Fake tmux: see tests/common/mod.rs for the knob table.
fake_dir=__MX_FAKE_DIR__
log_file="$fake_dir/tmux.log"
timeline_file="$fake_dir/timeline.log"
sockets_file="$fake_dir/sockets"
stamps_file="$fake_dir/stamps.log"
buffers_file="$fake_dir/buffers.log"
tty_map_file="$fake_dir/pane-ttys"
legacy_state="$fake_dir/sessions"

socket=""
while [ $# -ge 2 ]; do
  case $1 in
    -L|-S) socket=$2; shift 2 ;;
    -f) shift 2 ;;
    -u) shift ;;
    *) break ;;
  esac
done

key=$socket
case $key in
  ''|default) key=default ;;
  */*) key=${key##*/} ;;
esac
case $key in
  *[!A-Za-z0-9._-]*) key=$(printf '%s' "$key" | tr -c 'A-Za-z0-9._-' '_') ;;
esac
[ -n "$key" ] || key=default
if [ "$key" = default ]; then
  state=$legacy_state
else
  state="$fake_dir/sessions-$key"
fi
seed_state="$fake_dir/sessions-seed"
pane_ids_file="$state.pane-ids"
pane_id_counter_file="$fake_dir/pane-id-counter"
assign_pane_id() {
  apid_name=$1
  apid_next=0
  if [ -f "$pane_id_counter_file" ]; then apid_next=$(cat "$pane_id_counter_file"); fi
  case $apid_next in ''|*[!0-9]*) apid_next=0 ;; esac
  apid_next=$((apid_next + 1))
  printf '%s\n' "$apid_next" > "$pane_id_counter_file"
  awk -v n="$apid_name" '$1 != n' "$pane_ids_file" > "$pane_ids_file.tmp.$$" 2>/dev/null || true
  mv "$pane_ids_file.tmp.$$" "$pane_ids_file" 2>/dev/null || true
  printf '%s\t%%%s\n' "$apid_name" "$apid_next" >> "$pane_ids_file"
}
pane_id_for() {
  awk -F '\t' -v want="$1" '$1 == want { print $2; exit }' "$pane_ids_file" 2>/dev/null
}
session_for_pane_id() {
  awk -F '\t' -v want="$1" '$2 == want { print $1; exit }' "$pane_ids_file" 2>/dev/null
}
reboot_file="$fake_dir/reboot-socket-gone-$key"

nl='
'
tab=$(printf '\t')
cr=$(printf '\r')

quote_arg() {
  qa=$1
  case $qa in
    ''|*[!A-Za-z0-9_@%+=:,./-]*)
      printf "'"
      while [ -n "$qa" ]; do
        case $qa in
          \'*) printf '%s' "'\\''"; qa=${qa#?} ;;
          '\'*) printf '\\\\'; qa=${qa#?} ;;
          "$nl"*) printf '\\n'; qa=${qa#?} ;;
          "$tab"*) printf '\\t'; qa=${qa#?} ;;
          "$cr"*) printf '\\r'; qa=${qa#?} ;;
          *)
            qa_safe=${qa%%[!A-Za-z0-9_@%+=:,./-]*}
            if [ -n "$qa_safe" ]; then
              printf '%s' "$qa_safe"
              qa=${qa#"$qa_safe"}
            else
              printf '%.1s' "$qa"
              qa=${qa#?}
            fi
            ;;
        esac
      done
      printf "'"
      ;;
    *) printf '%s' "$qa" ;;
  esac
}

quoted_argv() {
  first=1
  for a in "$@"; do
    [ "$first" = 1 ] || printf ' '
    first=0
    quote_arg "$a"
  done
}

fake_fail() {
  eval "ff_val=\${MX_FAKE_$1_FAIL-}"
  case $ff_val in
    ''|0) return 0 ;;
  esac
  if [ "$ff_val" != 1 ]; then
    ff_msg=$ff_val
  else
    ff_msg=$2
  fi
  eval "ff_code=\${MX_FAKE_$1_EXIT-}"
  case $ff_code in
    ''|*[!0-9]*) ff_code=1 ;;
  esac
  printf '%s\n' "$ff_msg" >&2
  exit "$ff_code"
}

check_segment_fails() {
  expect_verb=1
  for a in "$@"; do
    if [ "$expect_verb" = 1 ]; then
      case $a in
        set-option) fake_fail SET_OPTION "fake tmux: set-option failed" ;;
        set-environment) fake_fail SET_ENVIRONMENT "fake tmux: set-environment failed" ;;
        bind-key) fake_fail BIND_KEY "fake tmux: bind-key failed" ;;
        switch-client) fake_fail SWITCH_CLIENT "fake tmux: switch-client failed" ;;
        attach-session) fake_fail ATTACH_SESSION "fake tmux: attach-session failed" ;;
      esac
      expect_verb=0
    elif [ "$a" = ";" ]; then
      expect_verb=1
    fi
  done
}

value_after() {
  va_flag=$1
  shift
  va_prev=""
  found_value=""
  for va_a in "$@"; do
    if [ "$va_prev" = "$va_flag" ]; then found_value=$va_a; fi
    va_prev=$va_a
  done
}

token_present() {
  tp_want=$1
  shift
  for tp_a in "$@"; do
    if [ "$tp_a" = "$tp_want" ]; then return 0; fi
  done
  return 1
}

target_session() {
  ts_prev=""
  found_target=""
  for ts_a in "$@"; do
    if [ "$ts_prev" = "-t" ]; then found_target=$ts_a; fi
    ts_prev=$ts_a
  done
  found_target=${found_target#=}
  found_target=${found_target%%:*}
  case $found_target in
    %*)
      ts_resolved=$(session_for_pane_id "$found_target")
      if [ -n "$ts_resolved" ]; then found_target=$ts_resolved; fi
      ;;
  esac
}

session_exists() {
  while IFS= read -r se_line; do
    if [ "$se_line" = "$1" ]; then return 0; fi
  done < "$state"
  return 1
}

socket_gone() {
  if [ -n "${MX_FAKE_TMUX_REBOOT:-}" ] && [ ! -f "$reboot_file" ]; then
    printf 'error connecting to /tmp/tmux-1000/%s (No such file or directory)\n' "$key" >&2
    return 0
  fi
  return 1
}

argv_quoted=$(quoted_argv "$@")

# mx calls tmux from several threads. A real server answers one request at a
# time, so everything below is one critical section; the slow quoting is not in
# it. A lock whose owner was killed is taken over after about two seconds.
lock_dir="$fake_dir/fake.lock"
lock_tries=0
until mkdir "$lock_dir" 2>/dev/null; do
  lock_tries=$((lock_tries + 1))
  if [ "$lock_tries" -ge 400 ]; then break; fi
  sleep 0.005
done
trap 'rmdir "$lock_dir" 2>/dev/null' EXIT

printf '%s\n' "$socket" >> "$sockets_file"
if [ ! -f "$state" ]; then
  if [ "$key" != default ] && [ -f "$seed_state" ]; then
    cp "$seed_state" "$state"
  else
    : > "$state"
  fi
fi
printf '%s\n' "$argv_quoted" >> "$log_file"
if [ -n "$socket" ]; then
  printf 'tmux -L %s %s\n' "$(quote_arg "$socket")" "$argv_quoted" >> "$timeline_file"
else
  printf 'tmux %s\n' "$argv_quoted" >> "$timeline_file"
fi
check_segment_fails "$@"

verb=${1:-}
case $verb in
  -V)
    printf '%s\n' "${MX_FAKE_TMUX_VERSION:-tmux 3.8}"
    exit 0
    ;;
  has-session)
    if socket_gone; then exit 1; fi
    fake_fail HAS_SESSION "error connecting to fake tmux server"
    if [ -n "${MX_FAKE_TMUX_FAIL:-}" ]; then
      printf 'error connecting to server\n' >&2
      exit 1
    fi
    target_session "$@"
    if session_exists "$found_target"; then
      exit 0
    fi
    printf "can't find session: %s\n" "$found_target" >&2
    exit 1
    ;;
  new-session)
    fake_fail NEW_SESSION "fake tmux: new-session failed"
    value_after -s "$@"
    name=$found_value
    if [ -z "$name" ]; then
      printf 'fake tmux: new-session without -s\n' >&2
      exit 1
    fi
    if [ -n "${MX_FAKE_TMUX_REBOOT:-}" ] && [ ! -f "$reboot_file" ]; then
      : > "$state"
    fi
    if session_exists "$name"; then
      printf 'duplicate session: %s\n' "$name" >&2
      exit 1
    fi
    printf '%s\n' "$name" >> "$state"
    assign_pane_id "$name"
    if [ -n "${MX_FAKE_TMUX_REBOOT:-}" ]; then touch "$reboot_file"; fi
    exit 0
    ;;
  list-sessions)
    fake_fail LIST_SESSIONS "fake tmux: list-sessions failed"
    cat "$state" 2>/dev/null
    exit 0
    ;;
  list-panes)
    if socket_gone; then exit 1; fi
    fake_fail LIST_PANES "fake tmux: list-panes failed"
    value_after -F "$@"
    format=$found_value
    target_session "$@"
    list_target=$found_target
    dead_val=0
    case ${MX_FAKE_PANE_DEAD:-} in
      ''|0) ;;
      *) dead_val=1 ;;
    esac
    truncated=0
    case ${MX_FAKE_LIST_PANES_TRUNCATED:-} in
      ''|0) ;;
      *) truncated=1 ;;
    esac
    case $format in
      *pane_id*pane_dead*)
        if [ -n "$list_target" ]; then
          pid=$(pane_id_for "$list_target")
          if [ -z "$pid" ] && session_exists "$list_target"; then
            assign_pane_id "$list_target"
            pid=$(pane_id_for "$list_target")
          fi
          if [ -n "$pid" ]; then printf '%s\t%s\n' "$pid" "$dead_val"; else printf '%%0\t1\n'; fi
        else
          while IFS= read -r s; do
            [ -n "$s" ] || continue
            pid=$(pane_id_for "$s")
            if [ -z "$pid" ]; then assign_pane_id "$s"; pid=$(pane_id_for "$s"); fi
            printf '%s\t%s\t%s\n' "$s" "$pid" "$dead_val"
          done < "$state"
        fi
        ;;
      *pane_tty*)
        if [ -n "$list_target" ]; then
          printf '%s\n' "$list_target" > "$fake_dir/.pane-list-$$"
          pane_list="$fake_dir/.pane-list-$$"
        else
          pane_list=$state
        fi
        while IFS= read -r s; do
          [ -n "$s" ] || continue
          tty=""
          if [ -f "$tty_map_file" ]; then
            tty=$(awk -F '\t' -v want="$s" '$1 == want { print $2; exit }' "$tty_map_file")
          fi
          if [ -z "$tty" ] && [ -n "${MX_FAKE_PANE_TTY:-}" ]; then
            if [ "$MX_FAKE_PANE_TTY" != 1 ]; then
              tty=$MX_FAKE_PANE_TTY
            else
              st=$(cat /proc/self/stat)
              rest=${st##*) }
              set -- $rest
              tn=$5
              if [ "$tn" != 0 ]; then
                maj=$(( (tn >> 8) & 0xfff ))
                min=$(( (tn & 0xff) | ((tn >> 12) & 0xfff00) ))
                if [ "$maj" = 136 ]; then tty="/dev/pts/$min"; fi
              fi
            fi
          fi
          if [ -n "$tty" ]; then printf '%s %s\n' "$tty" "$s"; fi
        done < "$pane_list"
        if [ -n "$list_target" ]; then rm -f "$pane_list"; fi
        ;;
      *pane_current_command*)
        cmd=${MX_FAKE_CMD:-omp}
        act=${MX_FAKE_ACTIVITY:-$(date +%s)}
        if [ -n "$list_target" ]; then
          if [ "$truncated" = 1 ]; then
            printf '%s\n' "$list_target"
          elif session_exists "$list_target"; then
            pid=$(pane_id_for "$list_target")
            if [ "$MX_FAKE_NO_PANE_ID" = 1 ]; then pid=""; fi
            printf '%s\t%s\t%s\t%s\t%s\n' "$list_target" "$dead_val" "$cmd" "$act" "$pid"
          else
            printf '%s\t1\t%s\t%s\n' "$list_target" "$cmd" "$act"
          fi
        else
          while IFS= read -r s; do
            [ -n "$s" ] || continue
            if [ "$truncated" = 1 ]; then
              printf '%s\n' "$s"
            else
              pid=$(pane_id_for "$s")
              if [ -z "$pid" ]; then assign_pane_id "$s"; pid=$(pane_id_for "$s"); fi
              if [ "$MX_FAKE_NO_PANE_ID" = 1 ]; then pid=""; fi
              printf '%s\t%s\t%s\t%s\t%s\n' "$s" "$dead_val" "$cmd" "$act" "$pid"
            fi
          done < "$state"
        fi
        ;;
      *pane_dead*)
        if [ -n "$list_target" ]; then
          if session_exists "$list_target"; then
            printf '%s\n' "$dead_val"
          else
            printf '1\n'
          fi
        else
          while IFS= read -r s; do
            [ -n "$s" ] || continue
            printf '%s\t%s\n' "$s" "$dead_val"
          done < "$state"
        fi
        ;;
      *)
        ;;
    esac
    exit 0
    ;;
  capture-pane)
    if token_present -a "$@"; then
      fake_fail CAPTURE_ALT "fake tmux: capture-pane -a failed"
    else
      fake_fail CAPTURE_PLAIN "fake tmux: capture-pane failed"
    fi
    target_session "$@"
    if [ -n "$found_target" ] && ! session_exists "$found_target"; then
      printf "can't find session: %s\n" "$found_target" >&2
      exit 1
    fi
    if token_present -a "$@"; then
      printf '%s\n' "${MX_FAKE_ALT-${MX_FAKE_PANE-hello from fake pane}}"
    else
      if [ -n "${MX_FAKE_COMPOSER:-}" ]; then
        printf '%s%s\n' "$MX_FAKE_COMPOSER" "$(cat "$fake_dir/composer" 2>/dev/null)"
      fi
      printf '%s\n' "${MX_FAKE_PANE-hello from fake pane}"
      if [ -n "${MX_FAKE_PANE_MOVES:-}" ]; then date +%s%N; fi
    fi
    exit 0
    ;;
  display-message)
    fake_fail DISPLAY_MESSAGE "fake tmux: display-message failed"
    for a in "$@"; do
      case $a in
        '#S'|'#{session_name}')
          tail -n 1 "$state" 2>/dev/null
          ;;
        '#{client_tty}')
          printf '%s\n' "${MX_FAKE_CLIENT_TTY:-}"
          ;;
      esac
    done
    exit 0
    ;;
  send-keys)
    fake_fail SEND_KEYS "fake tmux: send-keys failed"
    target_session "$@"
    if [ -n "$found_target" ] && ! session_exists "$found_target"; then
      printf "can't find session: %s\n" "$found_target" >&2
      exit 1
    fi
    printf '%s %s\n' "$(date +%s%N)" "$argv_quoted" >> "$stamps_file"
    if [ -n "${MX_FAKE_COMPOSER:-}" ] && token_present -l "$@"; then
      for typed in "$@"; do :; done
      printf '%s' "$typed" >> "$fake_dir/composer"
    fi
    exit 0
    ;;
  paste-buffer)
    fake_fail PASTE_BUFFER "fake tmux: paste-buffer failed"
    target_session "$@"
    if [ -n "$found_target" ] && ! session_exists "$found_target"; then
      printf "can't find session: %s\n" "$found_target" >&2
      exit 1
    fi
    printf '%s %s\n' "$(date +%s%N)" "$argv_quoted" >> "$stamps_file"
    exit 0
    ;;
  load-buffer)
    lb_val=${MX_FAKE_LOAD_BUFFER_FAIL:-}
    payload=$(cat)
    case $lb_val in
      ''|0) ;;
      *)
        if [ "$lb_val" != 1 ]; then lb_msg=$lb_val; else lb_msg="fake tmux: load-buffer failed"; fi
        lb_code=${MX_FAKE_LOAD_BUFFER_EXIT:-}
        case $lb_code in ''|*[!0-9]*) lb_code=1 ;; esac
        printf '%s\n' "$lb_msg" >&2
        exit "$lb_code"
        ;;
    esac
    printf '%s\n' "$payload" >> "$buffers_file"
    if [ -n "${MX_FAKE_COMPOSER:-}" ]; then printf '%s' "$payload" >> "$fake_dir/composer"; fi
    exit 0
    ;;
  delete-buffer)
    fake_fail DELETE_BUFFER "fake tmux: delete-buffer failed"
    exit 0
    ;;
  kill-session)
    fake_fail KILL_SESSION "fake tmux: kill-session failed"
    target_session "$@"
    if ! session_exists "$found_target"; then
      printf "can't find session: %s\n" "$found_target" >&2
      exit 1
    fi
    grep -vxF -- "$found_target" "$state" > "$state.tmp.$$" 2>/dev/null || true
    mv "$state.tmp.$$" "$state"
    awk -v n="$found_target" '$1 != n' "$pane_ids_file" > "$pane_ids_file.tmp.$$" 2>/dev/null || true
    mv "$pane_ids_file.tmp.$$" "$pane_ids_file" 2>/dev/null || true
    exit 0
    ;;
  kill-server)
    fake_fail KILL_SERVER "fake tmux: kill-server failed"
    : > "$state"
    : > "$pane_ids_file"
    exit 0
    ;;
  respawn-pane)
    fake_fail RESPAWN_PANE "fake tmux: respawn-pane failed"
    target_session "$@"
    if [ -n "$found_target" ] && ! session_exists "$found_target"; then
      printf "can't find session: %s\n" "$found_target" >&2
      exit 1
    fi
    assign_pane_id "$found_target"
    exit 0
    ;;
  set-option|set-environment|bind-key|switch-client|attach-session)
    target_session "$@"
    if [ -n "$found_target" ] && ! session_exists "$found_target"; then
      printf "can't find session: %s\n" "$found_target" >&2
      exit 1
    fi
    exit 0
    ;;
  *)
    printf 'unknown command: %s\n' "$verb" >&2
    exit 1
    ;;
esac"#;

/// Per-project state directory under the global store layout:
/// `<project>/state-home/projects/<name>-<hash>` (same key derivation as
/// `util::project_key`). Tests that write fixtures or read records use this.
pub(crate) fn state_dir(dir: &Path) -> PathBuf {
    state_dir_in(&dir.join("state-home"), dir)
}

/// Per-project state directory for `root` under an explicit global state home.
pub(crate) fn state_dir_in(state_home: &Path, dir: &Path) -> PathBuf {
    let abs = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in abs.to_string_lossy().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let name = abs
        .file_name()
        .map_or_default(|n| n.to_string_lossy().to_string());
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    let key = if slug == "worker" || slug.is_empty() {
        format!("{hash:016x}")
    } else {
        format!("{slug}-{hash:016x}")
    };
    state_home.join("projects").join(key)
}

pub(crate) struct Project {
    pub dir: PathBuf,
    pub logs: PathBuf,
}

impl Project {
    pub(crate) fn new(tag: &str) -> Project {
        let dir =
            std::env::temp_dir().join(format!("mx-it-{}-{}-{}", tag, std::process::id(), stamp()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        let logs = dir.join("tmux.log");
        let fake = dir.join("tmux");
        let script =
            FAKE_TMUX_SCRIPT.replace("__MX_FAKE_DIR__", &shell_quote(&dir.display().to_string()));
        fs::write(&fake, script).unwrap();
        let mut perms = fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake, perms).unwrap();
        Project { dir, logs }
    }

    /// Put a do-nothing executable called `name` first on the test `PATH`.
    /// The spawn preflight looks the harness binary up, so a test that
    /// launches a built-in harness must not depend on it being installed.
    pub(crate) fn fake_bin(&self, name: &str) {
        let bin = self.dir.join(name);
        fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub(crate) fn run(&self, args: &[&str]) -> (bool, String, String) {
        self.run_env(args, &[])
    }

    /// Start mx without waiting for it, its output captured.
    pub(crate) fn start(&self, args: &[&str]) -> std::process::Child {
        mx_command(&self.dir, args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    pub(crate) fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        let mut command = mx_command(&self.dir, args);
        for (key, value) in envs {
            command.env(key, value);
        }
        let out = command.output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    /// Like `run_env`, but with an explicit state home (keyed by the project
    /// path) instead of `dir/state-home`.
    /// Used to prove the store survives the project folder being deleted.
    pub(crate) fn run_global(
        &self,
        args: &[&str],
        state_home: &Path,
        envs: &[(&str, &str)],
    ) -> (bool, String, String) {
        let mut command = mx_command(&self.dir, args);
        command.env("MX_STATE_HOME", state_home);
        // Global mode loads the global config from the home, so the isolated
        // one carries a harmless `echo` harness and spawn preflight succeeds;
        // an explicit env entry still wins over these defaults.
        let home = state_home.join("test-home");
        let xdg = home.join(".config");
        let config = xdg.join("mx/config.toml");
        if !config.exists() {
            fs::create_dir_all(config.parent().unwrap()).unwrap();
            fs::write(
                &config,
                r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = false

[harnesses.claude]
command = "echo"
prompt = "{task}"
"#,
            )
            .unwrap();
        }
        command.env("HOME", &home);
        command.env("XDG_CONFIG_HOME", &xdg);
        for (key, value) in envs {
            command.env(key, value);
        }
        let out = command.output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    pub(crate) fn logged(&self) -> String {
        fs::read_to_string(&self.logs).unwrap_or_default()
    }

    /// Socket names passed through `tmux -L`, one entry per tmux
    /// invocation and aligned with `logged()` line for line; empty entries
    /// are calls to the default server (no `-L`). Lets tests prove which
    /// server a lifecycle command targeted, default calls included.
    pub(crate) fn socket_log(&self) -> String {
        fs::read_to_string(self.dir.join("sockets")).unwrap_or_default()
    }

    /// Every session name the fake tmux currently holds, across the legacy
    /// default-server file and every per-socket state file, deduplicated.
    /// Tests assert on this instead of reading a state file directly: the
    /// file a spawn wrote to depends on the socket mx resolved.
    pub(crate) fn fake_sessions(&self) -> String {
        fake_sessions_at(&self.dir)
    }

    /// Replace the fake tmux session state on every server: the legacy
    /// default file, the seed copied into newly-seen named sockets, and
    /// every per-socket file that already exists. Use this to simulate a
    /// reboot (`""`) or a survivor (`"mx-alive\n"`).
    pub(crate) fn set_fake_sessions(&self, contents: &str) {
        set_fake_sessions_at(&self.dir, contents);
    }

    /// Record the tty `list-panes -a -F '#{pane_tty} ...'` reports for one
    /// session, in the `pane-ttys` state file (`<session>\t<tty>` per
    /// line). Per-session entries win over `MX_FAKE_PANE_TTY`.
    pub(crate) fn set_pane_tty(&self, session: &str, tty: &str) {
        let path = self.dir.join("pane-ttys");
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<String> = existing
            .lines()
            .filter(|line| line.split('\t').next() != Some(session))
            .map(str::to_string)
            .collect();
        lines.push(format!("{session}\t{tty}"));
        fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    /// Run mx with `input` on stdin and read it to EOF: the commands that
    /// take a document (a task, a report, a team spec) read it whole, so
    /// this exercises the real dispatch instead of a stubbed helper.
    pub(crate) fn run_stdin(
        &self,
        args: &[&str],
        input: &str,
        envs: &[(&str, &str)],
    ) -> (bool, String, String) {
        use std::io::Write;
        let mut command = mx_command(&self.dir, args);
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().unwrap();
        // A child that refuses its arguments exits without reading stdin (the
        // refusal this helper exists to observe), so a broken pipe is expected
        // there. Any other write error is still a failure.
        if let Err(e) = child.stdin.as_mut().unwrap().write_all(input.as_bytes()) {
            assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
        }
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    pub(crate) fn timeline(&self) -> String {
        fs::read_to_string(self.dir.join("timeline.log")).unwrap_or_default()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Per-socket fake state files under `dir`: the legacy default-server
/// `sessions` plus every `sessions-<key>`, excluding the seed fixture.
fn fake_state_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = vec![dir.join("sessions")];
    if let Ok(entries) = fs::read_dir(dir) {
        let mut named: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("sessions-"))
                    && path.file_name().is_some_and(|name| name != "sessions-seed")
            })
            .collect();
        named.sort();
        files.extend(named);
    }
    files
}

/// Session names across every fake server state file, deduplicated in
/// first-seen order. See `Project::fake_sessions`.
pub(crate) fn fake_sessions_at(dir: &Path) -> String {
    let mut seen: Vec<String> = Vec::new();
    for file in fake_state_files(dir) {
        if let Ok(contents) = fs::read_to_string(&file) {
            for line in contents.lines().filter(|line| !line.is_empty()) {
                if !seen.iter().any(|name| name == line) {
                    seen.push(line.to_string());
                }
            }
        }
    }
    if seen.is_empty() {
        String::new()
    } else {
        seen.join("\n") + "\n"
    }
}

/// Write `contents` to the legacy file, the seed, and every existing
/// per-socket state file. See `Project::set_fake_sessions`.
pub(crate) fn set_fake_sessions_at(dir: &Path, contents: &str) {
    fs::write(dir.join("sessions"), contents).unwrap();
    fs::write(dir.join("sessions-seed"), contents).unwrap();
    for file in fake_state_files(dir).into_iter().skip(1) {
        fs::write(file, contents).unwrap();
    }
}

/// Append one session name to every fake server state file that exists
/// (creating the legacy one), for a fixture that lands while mx is already
/// running -- e.g. a late spawn appearing under `worker wait`.
pub(crate) fn append_fake_session(dir: &Path, name: &str) {
    use std::io::Write as _;
    let line = if name.ends_with('\n') {
        name.to_string()
    } else {
        format!("{name}\n")
    };
    for file in fake_state_files(dir) {
        let mut handle = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        handle.write_all(line.as_bytes()).unwrap();
    }
}

pub(crate) fn stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

/// Current unix time in seconds, the unit `window_activity` reports. A test
/// passes `epoch_secs() - 400` as `MX_FAKE_ACTIVITY` to make a live worker
/// look wedged without waiting four minutes.
pub(crate) fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The `wait` grace period for an unknown name, in whole seconds. The
/// integration tests drive the shipped binary, so they cannot import
/// `worker::UNKNOWN_NAME_GRACE_SECS`; this is the one place the two are tied
/// together, and a test derives its late-spawn delay from it.
pub(crate) const UNKNOWN_NAME_GRACE_SECS: u64 = 2;

pub(crate) fn write_config(dir: &Path) {
    fs::create_dir_all(state_dir(dir)).unwrap();
    fs::write(
        state_dir(dir).join("config.toml"),
        r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = false

[harnesses.claude]
label = "Claude Code"
command = "echo"
args = ["--fake"]
prompt = "{task}"

[harnesses.codex]
label = "Codex"
command = "echo"
prompt = ""
"#,
    )
    .unwrap();
}

pub(crate) fn write_omp_config(dir: &Path) {
    fs::create_dir_all(state_dir(dir)).unwrap();
    fs::write(
        state_dir(dir).join("config.toml"),
        r#"
[general]
default_harness = "omp"
session_prefix = "mx-"
status_hint = false
brief = false

[harnesses.omp]
label = "OMP"
command = "echo"
args = []
prompt = "{task}"
"#,
    )
    .unwrap();
}

pub(crate) fn respawn_commands(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.starts_with("respawn-pane "))
        .map(str::to_string)
        .collect()
}

/// Encode a string as a JSON string literal, escaping control bytes the way
/// `registry::to_json` does, so a record fixture can carry the OSC and BEL
/// sequences a hostile harness would write.
pub(crate) fn json_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Quote a value for the config parser, which decodes `\n` but not `\uXXXX`
/// (see `config::unescape`): a real newline becomes the two characters `\n` so
/// the parsed value holds a real LF while the file stays one line per entry.
pub(crate) fn toml_escape_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Write a worker record straight to disk. A record written by anything other
/// than mx can hold any bytes in any field, so every string field is a
/// candidate injection point.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the CLI argv the test drives"
)]
pub(crate) fn write_record(
    dir: &Path,
    file: &str,
    name: &str,
    session: &str,
    harness: &str,
    status: &str,
    task: &str,
    parent: &str,
) {
    fs::create_dir_all(state_dir(dir).join("workers")).unwrap();
    let record = format!(
        "{{\"name\":{},\"harness\":{},\"task\":{},\"dir\":{},\"session\":{},\"version\":1,\"created\":1,\"updated\":1,\"status\":{},\"orchestrator\":\"\",\"parent\":{},\"depth\":0,\"socket\":\"\"}}",
        json_lit(name),
        json_lit(harness),
        json_lit(task),
        json_lit(&dir.display().to_string()),
        json_lit(session),
        json_lit(status),
        json_lit(parent),
    );
    fs::write(state_dir(dir).join("workers").join(file), record).unwrap();
}

pub(crate) fn assert_no_escapes(stream: &str, what: &str) {
    assert!(
        !stream.contains('\x1b'),
        "{what} leaked a raw ESC byte: {stream:?}"
    );
    assert!(
        !stream.contains('\x07'),
        "{what} leaked a raw BEL byte: {stream:?}"
    );
}
/// Append raw bytes to a worker's outbox, creating `sandbox/<name>/` the way
/// a worker writes it.
pub(crate) fn outbox_append(project: &Project, name: &str, text: &str) {
    use std::io::Write;
    let dir = project.dir.join("sandbox").join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("OUTBOX.jsonl"))
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

/// The `$TMUX` of a client attached to the server `name` lives on, for a run
/// with `TMUX_TMPDIR` empty.
pub(crate) fn client_of(p: &Project, name: &str) -> String {
    use std::os::unix::fs::MetadataExt as _;
    let (ok, out, err) = p.run(&["worker", "open", name, "--print"]);
    assert!(ok, "{err}");
    let socket = out.lines().nth(1).expect("the second line is the socket");
    let uid = fs::metadata("/proc/self").unwrap().uid();
    format!("/tmp/tmux-{uid}/{socket},1,0")
}

pub(crate) fn spawn_one(p: &Project, name: &str) {
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
    assert!(ok, "{err}");
}
/// True when any `send-keys` line targeted this worker's session.
pub(crate) fn sent_any(log: &str, name: &str) -> bool {
    log.lines()
        .any(|l| l.starts_with("send-keys") && l.contains(&format!("=mx-{name}:")))
}
/// Pane-aware variant: since S1 sends target the located `%N` pane id
/// instead of `=mx-<name>:`, a typed send is found here through the fake
/// tmux pane-id map (`sessions*.pane-ids`, lines `mx-<name>\t%N`) as well
/// as through the legacy session target. Use this for every assertion
/// about whether worker `name` was typed into.
pub(crate) fn sent_any_to(p: &Project, log: &str, name: &str) -> bool {
    if sent_any(log, name) {
        return true;
    }
    let session = format!("mx-{name}");
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&p.dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let fname = path.file_name().unwrap_or_default().to_string_lossy();
            if !fname.starts_with("sessions") || !fname.ends_with(".pane-ids") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                for line in text.lines() {
                    let mut fields = line.split('\t');
                    if fields.next() == Some(session.as_str()) {
                        if let Some(id) = fields.next() {
                            ids.push(id.to_string());
                        }
                    }
                }
            }
        }
    }
    log.lines().any(|l| {
        l.starts_with("send-keys")
            && ids
                .iter()
                .any(|id| l.contains(&format!("-t {id}")) || l.contains(&format!("-t '{id}'")))
    })
}
/// `sent_any_to` narrowed to one payload: `text` is matched verbatim in
/// the logged argv (callers pass the quoted form, e.g. `'sync now'`).
pub(crate) fn sent_text_to(p: &Project, log: &str, name: &str, text: &str) -> bool {
    if log
        .lines()
        .any(|l| l.contains(&format!("=mx-{name}:")) && l.contains(text))
    {
        return true;
    }
    log.lines()
        .any(|l| l.contains(text) && sent_any_to(p, l, name))
}
/// The two "free" harnesses reject a positional prompt on their command line,
/// so mx types the task into the pane. These tests pin both halves: the launch
/// argv carries no task, and the send does. Multiline sends travel through a
/// tmux buffer, so the payload is read from the file the fake tmux recorded.
pub(crate) fn sent_texts(p: &Project) -> String {
    let stamps = fs::read_to_string(p.dir.join("stamps.log")).unwrap_or_default();
    let buffers = fs::read_to_string(p.dir.join("buffers.log")).unwrap_or_default();
    format!("{stamps}\n{buffers}")
}

/// Assert that `text` is one well-formed JSON value, and fail with the offset
/// where it stops being one.
///
/// Substring assertions (`out.contains("\"name\":\"x\"")`) survive a key moving
/// somewhere it does not belong, an unescaped quote inside a task string, or a
/// trailing comma that makes every consumer of `--json` break; a structural
/// check does not. This is a parser, not a schema: it says the bytes are JSON,
/// which is the floor every `--json` output owes its callers.
pub(crate) fn assert_json_wellformed(what: &str, text: &str) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    skip_ws(bytes, &mut i);
    if let Err(e) = json_value(bytes, &mut i, 0) {
        panic!("{what}: not well-formed JSON at byte {i}: {e}\n---\n{text}\n---");
    }
    skip_ws(bytes, &mut i);
    assert!(
        i == bytes.len(),
        "{what}: trailing bytes after the JSON value at {i}\n---\n{text}\n---"
    );
}

fn skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
}

fn json_value(bytes: &[u8], i: &mut usize, depth: usize) -> Result<(), String> {
    if depth > 64 {
        return Err("nested too deeply".to_string());
    }
    match bytes.get(*i) {
        None => Err("unexpected end".to_string()),
        Some(b'{') => {
            *i += 1;
            skip_ws(bytes, i);
            if bytes.get(*i) == Some(&b'}') {
                *i += 1;
                return Ok(());
            }
            loop {
                skip_ws(bytes, i);
                if bytes.get(*i) != Some(&b'"') {
                    return Err("object key is not a string".to_string());
                }
                json_string(bytes, i)?;
                skip_ws(bytes, i);
                if bytes.get(*i) != Some(&b':') {
                    return Err("missing `:` after object key".to_string());
                }
                *i += 1;
                skip_ws(bytes, i);
                json_value(bytes, i, depth + 1)?;
                skip_ws(bytes, i);
                match bytes.get(*i) {
                    Some(b',') => *i += 1,
                    Some(b'}') => {
                        *i += 1;
                        return Ok(());
                    }
                    _ => return Err("expected `,` or `}` in object".to_string()),
                }
            }
        }
        Some(b'[') => {
            *i += 1;
            skip_ws(bytes, i);
            if bytes.get(*i) == Some(&b']') {
                *i += 1;
                return Ok(());
            }
            loop {
                skip_ws(bytes, i);
                json_value(bytes, i, depth + 1)?;
                skip_ws(bytes, i);
                match bytes.get(*i) {
                    Some(b',') => *i += 1,
                    Some(b']') => {
                        *i += 1;
                        return Ok(());
                    }
                    _ => return Err("expected `,` or `]` in array".to_string()),
                }
            }
        }
        Some(b'"') => json_string(bytes, i),
        Some(b't') => literal(bytes, i, "true"),
        Some(b'f') => literal(bytes, i, "false"),
        Some(b'n') => literal(bytes, i, "null"),
        Some(b'-' | b'0'..=b'9') => json_number(bytes, i),
        Some(c) => Err(format!("unexpected byte {:?}", *c as char)),
    }
}

fn literal(bytes: &[u8], i: &mut usize, word: &str) -> Result<(), String> {
    if bytes[*i..].starts_with(word.as_bytes()) {
        *i += word.len();
        Ok(())
    } else {
        Err(format!("expected `{word}`"))
    }
}

fn json_string(bytes: &[u8], i: &mut usize) -> Result<(), String> {
    if bytes.get(*i) != Some(&b'"') {
        return Err("expected a string".to_string());
    }
    *i += 1;
    loop {
        match bytes.get(*i) {
            None => return Err("unterminated string".to_string()),
            Some(b'"') => {
                *i += 1;
                return Ok(());
            }
            Some(b'\\') => {
                *i += 1;
                match bytes.get(*i) {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => *i += 1,
                    Some(b'u') => {
                        *i += 1;
                        for _ in 0..4 {
                            match bytes.get(*i) {
                                Some(c) if c.is_ascii_hexdigit() => *i += 1,
                                _ => return Err("bad \\u escape".to_string()),
                            }
                        }
                    }
                    _ => return Err("bad escape".to_string()),
                }
            }
            Some(c) if *c < 0x20 => return Err("raw control character in a string".to_string()),
            Some(_) => *i += 1,
        }
    }
}

fn json_number(bytes: &[u8], i: &mut usize) -> Result<(), String> {
    if bytes.get(*i) == Some(&b'-') {
        *i += 1;
    }
    let start = *i;
    while matches!(bytes.get(*i), Some(b'0'..=b'9')) {
        *i += 1;
    }
    if *i == start {
        return Err("a minus with no digits".to_string());
    }
    if bytes.get(*i) == Some(&b'.') {
        *i += 1;
        let frac = *i;
        while matches!(bytes.get(*i), Some(b'0'..=b'9')) {
            *i += 1;
        }
        if *i == frac {
            return Err("a `.` with no digits".to_string());
        }
    }
    if matches!(bytes.get(*i), Some(b'e' | b'E')) {
        *i += 1;
        if matches!(bytes.get(*i), Some(b'+' | b'-')) {
            *i += 1;
        }
        let exp = *i;
        while matches!(bytes.get(*i), Some(b'0'..=b'9')) {
            *i += 1;
        }
        if *i == exp {
            return Err("an exponent with no digits".to_string());
        }
    }
    Ok(())
}
