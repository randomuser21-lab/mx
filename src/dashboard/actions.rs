//! The key-to-action bridge: turn one buffered read into a lifecycle call
//! without ever blocking the UI thread on tmux or the registry (DB-06).
//!
//! Lifecycle actions (spawn, restart, kill, delete, status, open-log) run
//! on ONE dedicated worker thread fed by a bounded channel; keystrokes
//! forwarded to a worker pane run on a second bounded input thread, so a
//! slow spawn (the harness launch sleeps in `worker::session`) never stops
//! the dashboard from drawing or reading the next key. Each job yields
//! exactly one completion on a shared channel, which the UI thread drains
//! in [`ActionJobs::poll`] and applies to `App` in memory only: the fresh
//! worker list, pane activity and log text are all produced on the worker
//! thread, so applying a completion touches no filesystem and forks
//! nothing. The refresh thread and its channel (DB-01..05) are untouched:
//! a separate completion channel is used because a refresh `Outcome`
//! carries a pass generation for the recycler, semantics an action
//! completion must not fake, and `refresh.rs` needs no additive hook for
//! this change.
//!
//! Two things deliberately stay synchronous, and neither is a lifecycle
//! filesystem/tmux job in disguise:
//!
//! - `Open` (attach): it suspends the dashboard terminal and hands the tty
//!   to `tmux attach`. A worker thread cannot own the terminal while the
//!   UI loop keeps drawing, and while attached the user is driving the
//!   worker pane, not the dashboard, so no key processing is expected.
//! - The confirm screens (`y` for kill/restart/delete) live in `tui` key
//!   handling, which is pure in-memory state: the confirmation gate stays
//!   synchronous, and only the confirmed lifecycle call goes async.
//!
//! Input coalescing: printable characters typed into a pane are buffered
//! and sent as ONE `type_text` (one `send-keys -l`) per burst — a burst is
//! one terminal read batch, flushed at batch end, before any non-character
//! key, before leaving input mode, and before any lifecycle/attach/quit
//! action. One tmux fork per typed character becomes one fork per burst.
//!
//! What a completion may touch is bound to what asked for it, never to the
//! current selection: a spawn closes and selects only from the form it was
//! sent from, and a failed send stops only the typing mode it belongs to.

use super::refresh_statuses;
use crate::config::Config;
use crate::log;
use crate::registry::{self, Worker};
use crate::term::{Key, Terminal};
use crate::tmux::Tmux;
use crate::tui::{self, Action, App, Screen};
use crate::util::{now_secs, sanitize_terminal_text};
use crate::worker::{self, SpawnRequest};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Outstanding lifecycle jobs (queued + running) are capped: the channel
/// holds this many, plus the one running. Past the cap a new lifecycle
/// action is refused with a toast instead of blocking or growing memory.
const LIFECYCLE_QUEUE: usize = 4;
/// Outstanding pane-input jobs are capped likewise. One coalesced burst is
/// one job, so this is sixty-four bursts of slack behind a stuck tmux,
/// not sixty-four characters.
const INPUT_QUEUE: usize = 64;
/// Characters buffered before a forced flush even mid-burst, so a paste
/// with no following key still goes out in bounded-size sends.
const INPUT_FLUSH_CHARS: usize = 1024;
/// How often the loop wakes while a job is outstanding, so a completion
/// (or the busy toast's re-stamp) is applied promptly instead of at the
/// next refresh cadence. Aggregation only: the loop keeps handling keys
/// between these wakes.
const BUSY_POLL: Duration = Duration::from_millis(25);
/// How long an interrupt waits for its turn in the input queue. Past that the
/// input ahead of it is stuck behind the pane lock, and it goes out directly.
const INTERRUPT_GRACE: Duration = Duration::from_millis(200);
/// Shown on the first quit while jobs are outstanding. The quit goes through
/// while this very toast is up, so it is also the armed state.
const QUIT_WARNING: &str = "an action is still running - again to abandon it";

/// Turn one buffered read into actions. Returns whether the action replaced
/// `app.workers` *on this call*: with lifecycle jobs off-thread that is
/// always `false` here — the list is replaced when the completion is
/// applied in [`ActionJobs::poll`], which reports the replacement then.
pub(super) fn dispatch_key(
    app: &mut App,
    root: &Path,
    tmux: &Tmux,
    terminal: &mut Terminal,
    jobs: &mut ActionJobs,
    key: Key,
) -> bool {
    let Some(action) = tui::handle_key(app, key) else {
        // No dashboard action (navigation, filter edit, or Esc leaving
        // pane-input mode): a buffered input burst must still go out,
        // intact and in order, before whatever the user does next.
        jobs.flush_pending_input(app, root);
        return false;
    };
    match handle_action(app, root, tmux, terminal, jobs, action) {
        ActionFlow::Continue => {}
        ActionFlow::Quit => app.quit = true,
    }
    false
}

enum ActionFlow {
    Continue,
    Quit,
}

/// One unit of lifecycle work. The closure runs entirely on the lifecycle
/// worker thread — tmux forks, registry locks, sleeps and reads included —
/// and returns the outcome distilled to what the UI thread may apply.
struct LifecycleJob {
    run: Box<dyn FnOnce() -> LifecycleOutcome + Send + 'static>,
}

/// What a finished lifecycle job hands back. Every variant carries the
/// same worker list the old synchronous handler read inline (spawn and
/// restart/status from `registry::list`, kill/delete after a
/// `refresh_statuses` sweep), produced off-thread so the UI apply is a
/// plain assignment. Errors are the strings the old handler toasted or
/// recorded, in the same order it applied them.
enum LifecycleOutcome {
    Spawn {
        /// The form that asked for it, see [`tui::NewAgentForm::id`].
        form: u64,
        name: String,
        outcome: Result<Vec<String>, String>,
        /// `Some` exactly when the spawn itself succeeded: the list read
        /// that followed it, as the old handler did inline.
        list: Option<Result<Vec<Worker>, String>>,
    },
    Restart {
        outcome: Result<String, String>,
        list: Result<Vec<Worker>, String>,
    },
    Kill {
        name: String,
        outcome: Result<(), String>,
        list: Result<RefreshedList, String>,
    },
    Delete {
        name: String,
        outcome: Result<(), String>,
        list: Result<RefreshedList, String>,
    },
    Status {
        name: String,
        status: String,
        outcome: Result<(), String>,
        list: Result<Vec<Worker>, String>,
    },
    OpenLog {
        lines: Vec<String>,
    },
}

/// The post-kill/delete list as the old inline handler built it: registry
/// list after a full `refresh_statuses` sweep, with its warning to install
/// alongside.
struct RefreshedList {
    workers: Vec<Worker>,
    warning: Option<String>,
}

/// One coalesced unit of pane input: a burst of printable characters sent
/// as a single `type_text`, or one non-character key sent as before.
/// Both run under the same per-pane flock the message path holds
/// (`worker::acquire_pane_send_lock`, keyed by socket + session), so a
/// dashboard keystroke can never merge into a concurrent CLI/dashboard send's
/// composer line, nor a typed Enter submit it half-written.
#[derive(Clone)]
struct InputJob {
    root: PathBuf,
    target: Tmux,
    session: String,
    payload: InputPayload,
}

#[derive(Clone)]
enum InputPayload {
    Text(String),
    Key(Key),
    /// A key that stops the harness. It takes no pane lock: the send holding
    /// it may be exactly what the user wants to stop. The flag is set by
    /// whichever thread sends it, see [`ActionJobs::enqueue_interrupt`].
    Interrupt(Key, Arc<AtomicBool>),
}

/// What either worker thread sends back. The completion channel itself is
/// unbounded but in-flight completions are bounded by the job queues:
/// every admitted job yields exactly one completion, and admission is
/// capped, so the channel can never grow past the outstanding count.
enum Completion {
    Lifecycle(LifecycleOutcome),
    Input {
        session: String,
        result: Result<(), String>,
    },
}

/// How many queued input jobs the input thread has finished, so an interrupt
/// can tell whether its turn is coming.
#[derive(Default)]
struct InputProgress {
    done: Mutex<u64>,
    moved: Condvar,
}

impl InputProgress {
    fn advance(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.moved.notify_all();
    }

    /// Wait until `target` jobs are done, at most `limit`. Returns whether they
    /// are.
    fn reaches(&self, target: u64, limit: Duration) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        self.moved
            .wait_timeout_while(done, limit, |done| *done < target)
            .is_ok_and(|(done, _)| *done >= target)
    }
}

/// The outcome of one [`ActionJobs::poll`] on the UI thread.
pub(super) struct PollOutcome {
    /// A completion replaced `app.workers`: its generation is unknown to
    /// the refresher's recycler, exactly as an inline replacement was.
    pub replaced: bool,
    /// Something visible changed (completion applied, busy toast shown or
    /// re-stamped): the loop should repaint.
    pub dirty: bool,
}

/// A printable burst typed into a pane but not yet sent. The target is
/// snapshotted from the typed-into worker when the burst starts, so a list
/// replacement landing mid-burst cannot retarget typed characters.
struct PendingInput {
    target: Tmux,
    session: String,
    text: String,
}

/// Owns the bounded job channels, the worker threads behind them and the
/// UI-side bookkeeping (outstanding counts, the busy toast text, the
/// unflushed input burst). Constructed once per dashboard run; dropping
/// it closes both job channels and *detaches* the threads on purpose —
/// joining a lifecycle thread could park `q` inside the very spawn sleeps
/// this type exists to keep off the UI thread, and a process exit ends
/// the detached threads anyway.
pub(super) struct ActionJobs {
    lifecycle_tx: Option<SyncSender<LifecycleJob>>,
    input_tx: Option<SyncSender<InputJob>>,
    completions: Receiver<Completion>,
    input_progress: Arc<InputProgress>,
    /// Jobs admitted to the input queue so far, against `input_progress`.
    input_queued: u64,
    lifecycle_outstanding: usize,
    input_outstanding: usize,
    /// Full text of the busy toast for the newest lifecycle job, kept so
    /// the loop can re-stamp it past its 4 s TTL while the job runs
    /// without clobbering an unrelated toast (a refresh warning wins).
    busy_toast: Option<String>,
    pending_input: Option<PendingInput>,
}

impl ActionJobs {
    pub(super) fn new() -> Self {
        // Before any worker thread exists, for the same reason the
        // refresh thread does it (see `refresh::spawn_helper`).
        crate::util::limit_malloc_arenas();
        let (lifecycle_tx, lifecycle_rx) = std::sync::mpsc::sync_channel(LIFECYCLE_QUEUE);
        let (input_tx, input_rx) = std::sync::mpsc::sync_channel(INPUT_QUEUE);
        let (completion_tx, completions) = std::sync::mpsc::channel::<Completion>();
        let lifecycle_completion_tx = completion_tx.clone();
        let lifecycle_started = spawn_worker("mx-dashboard-actions", move || {
            lifecycle_loop(lifecycle_rx, lifecycle_completion_tx);
        })
        .is_some();
        let input_progress = Arc::new(InputProgress::default());
        let progress = Arc::clone(&input_progress);
        let input_started = spawn_worker("mx-dashboard-input", move || {
            input_loop(input_rx, completion_tx, &progress);
        })
        .is_some();
        let lifecycle_tx = lifecycle_started.then_some(lifecycle_tx);
        let input_tx = input_started.then_some(input_tx);
        ActionJobs {
            lifecycle_tx,
            input_tx,
            completions,
            input_progress,
            input_queued: 0,
            lifecycle_outstanding: 0,
            input_outstanding: 0,
            busy_toast: None,
            pending_input: None,
        }
    }

    /// Whether leaving now must wait for a second request. The threads are
    /// detached, so quitting ends a spawn, a kill or a restart half way: the
    /// first request says so, and the next one leaves without waiting.
    fn holds_quit(&self, app: &mut App) -> bool {
        let armed = matches!(&app.toast, Some((text, _)) if text == QUIT_WARNING);
        if armed || self.poll_wait().is_none() {
            return false;
        }
        app.toast = Some((QUIT_WARNING.to_string(), now_secs()));
        true
    }

    /// How long the loop should cap its wait, if at all, while work is
    /// outstanding. `None` keeps the loop's normal cadence (refresh due
    /// time, toast deadline, 1 s resize cap).
    pub(super) fn poll_wait(&self) -> Option<Duration> {
        if self.lifecycle_outstanding > 0 || self.input_outstanding > 0 {
            Some(BUSY_POLL)
        } else {
            None
        }
    }

    /// Queue one lifecycle job without ever blocking: a full queue (or a
    /// stopped worker) refuses the action with a toast and returns
    /// `false`, so the key that asked for it is never paid for in latency.
    /// On admission the busy toast becomes the visible state.
    fn enqueue_lifecycle(
        &mut self,
        app: &mut App,
        label: &str,
        run: impl FnOnce() -> LifecycleOutcome + Send + 'static,
    ) -> bool {
        let Some(tx) = self.lifecycle_tx.as_ref() else {
            app.toast = Some((
                format!("busy: {label} not started (action worker stopped)"),
                now_secs(),
            ));
            return false;
        };
        let job = LifecycleJob { run: Box::new(run) };
        match tx.try_send(job) {
            Ok(()) => {
                self.lifecycle_outstanding += 1;
                let busy = format!("{label}...");
                app.toast = Some((busy.clone(), now_secs()));
                self.busy_toast = Some(busy);
                true
            }
            Err(TrySendError::Full(_)) => {
                app.toast = Some((
                    format!("busy: {label} not started (action queue full)"),
                    now_secs(),
                ));
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                app.toast = Some((
                    format!("busy: {label} not started (action worker stopped)"),
                    now_secs(),
                ));
                false
            }
        }
    }

    /// Queue one coalesced input job without blocking. A full queue drops
    /// the burst with a toast and stops the typing mode, like a failed send.
    fn enqueue_input(&mut self, app: &mut App, job: InputJob) -> bool {
        let Some(tx) = self.input_tx.as_ref() else {
            log::error("dashboard input", "input worker stopped");
            app.toast = Some(("input: worker stopped".to_string(), now_secs()));
            stop_typing(app, &job.session);
            return false;
        };
        let session = job.session.clone();
        match tx.try_send(job) {
            Ok(()) => {
                self.input_outstanding += 1;
                self.input_queued += 1;
                true
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                log::error(
                    "dashboard input",
                    "input queue full; dropping buffered keys",
                );
                app.toast = Some(("input: queue full".to_string(), now_secs()));
                stop_typing(app, &session);
                false
            }
        }
    }

    /// Queue an interrupt in its place, so it follows what was typed before it.
    /// Input ahead of it can wait out the pane lock (10 s), and an interrupt
    /// must not: a thread of its own sends it once its turn is late, and the
    /// queue then skips it.
    fn enqueue_interrupt(&mut self, app: &mut App, job: InputJob) {
        if self.input_outstanding > 0 {
            let progress = Arc::clone(&self.input_progress);
            let ahead = self.input_queued;
            let direct = job.clone();
            spawn_worker("mx-dashboard-interrupt", move || {
                if !progress.reaches(ahead, INTERRUPT_GRACE) {
                    if let Err(e) = run_input(&direct) {
                        log::error("dashboard input", &e);
                    }
                }
            });
        }
        self.enqueue_input(app, job);
    }

    /// Fold one forwarded key into the pending burst. Printable
    /// characters accumulate; any other key flushes the burst first and
    /// then goes out itself, preserving the exact key order the pane
    /// would have seen one character at a time.
    fn buffer_input_key(
        &mut self,
        app: &mut App,
        root: &Path,
        target: Tmux,
        session: String,
        key: Key,
    ) {
        match key {
            Key::Char(ch) => {
                let retarget = matches!(
                    &self.pending_input,
                    Some(p) if p.session != session
                );
                if retarget {
                    self.flush_pending_input(app, root);
                }
                let full = {
                    let pending = self.pending_input.get_or_insert_with(|| PendingInput {
                        target,
                        session,
                        text: String::new(),
                    });
                    pending.text.push(ch);
                    pending.text.len() >= INPUT_FLUSH_CHARS
                };
                if full {
                    self.flush_pending_input(app, root);
                }
            }
            other => {
                self.flush_pending_input(app, root);
                let job = |payload| InputJob {
                    root: root.to_path_buf(),
                    target,
                    session,
                    payload,
                };
                if matches!(other, Key::CtrlC | Key::Esc) {
                    let payload = InputPayload::Interrupt(other, Arc::default());
                    self.enqueue_interrupt(app, job(payload));
                } else {
                    self.enqueue_input(app, job(InputPayload::Key(other)));
                }
            }
        }
    }

    /// Send the buffered burst, if any, as one input job. Called at every
    /// point where ordering or visibility demands it: batch end, before a
    /// non-character key, on leaving input mode, and before any
    /// lifecycle, attach or quit action.
    pub(super) fn flush_pending_input(&mut self, app: &mut App, root: &Path) {
        let Some(pending) = self.pending_input.take() else {
            return;
        };
        if pending.text.is_empty() {
            return;
        }
        self.enqueue_input(
            app,
            InputJob {
                root: root.to_path_buf(),
                target: pending.target,
                session: pending.session,
                payload: InputPayload::Text(pending.text),
            },
        );
    }

    /// Drain every completion waiting right now and apply it in memory.
    /// Never blocks: an empty channel is the common case, and while a
    /// lifecycle job is outstanding this also keeps its busy toast alive
    /// (re-stamped when the stored busy text is showing or the toast slot
    /// is empty; an unrelated toast is never clobbered).
    pub(super) fn poll(&mut self, app: &mut App) -> PollOutcome {
        let mut replaced = false;
        let mut dirty = false;
        while let Ok(completion) = self.completions.try_recv() {
            dirty = true;
            match completion {
                Completion::Lifecycle(outcome) => {
                    self.lifecycle_outstanding = self.lifecycle_outstanding.saturating_sub(1);
                    // The busy toast belongs to the job that just ended.
                    // Clearing it by text match (not blindly) keeps a
                    // newer job's busy toast — enqueued after this one —
                    // from being erased by an older completion; the
                    // re-stamp below restores it if it was cleared.
                    if matches!(&app.toast, Some((text, _)) if self.busy_toast.as_ref() == Some(text))
                    {
                        app.toast = None;
                    }
                    replaced |= apply_lifecycle(app, outcome);
                }
                Completion::Input { session, result } => {
                    self.input_outstanding = self.input_outstanding.saturating_sub(1);
                    if let Err(e) = result {
                        log::error("dashboard input", &e);
                        app.toast = Some((format!("input: {e}"), now_secs()));
                        stop_typing(app, &session);
                    }
                }
            }
        }
        if self.lifecycle_outstanding > 0 {
            if let Some(busy) = self.busy_toast.clone() {
                let now = now_secs();
                let restamp = match &app.toast {
                    None => true,
                    Some((text, stamp)) => text == &busy && *stamp != now,
                };
                if restamp {
                    app.toast = Some((busy, now));
                    dirty = true;
                }
            }
        }
        PollOutcome { replaced, dirty }
    }
}

/// Stop the typing mode that sends to `session`. It is not left: the user may
/// be in the middle of a word, and the rest of it must not become commands.
fn stop_typing(app: &mut App, session: &str) {
    if let Some(typing) = app.input.as_mut().filter(|t| t.session() == session) {
        typing.stopped = true;
    }
}

/// Spawn a named worker thread, returning whether it started. A failed
/// spawn degrades to a stopped worker (actions refuse with a toast)
/// rather than panicking the dashboard. The handle is dropped: the
/// thread is detached and ends when its job channel closes.
fn spawn_worker(
    name: &str,
    f: impl FnOnce() + Send + 'static,
) -> Option<std::thread::JoinHandle<()>> {
    match std::thread::Builder::new().name(name.to_string()).spawn(f) {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::error("dashboard actions", &format!("cannot start {name}: {e}"));
            None
        }
    }
}

// The endpoints are owned, not borrowed: the thread must drop its
// receiver/sender to close the channels when the UI side goes away.
#[allow(clippy::needless_pass_by_value)]
fn lifecycle_loop(rx: Receiver<LifecycleJob>, tx: Sender<Completion>) {
    while let Ok(job) = rx.recv() {
        let outcome = (job.run)();
        if tx.send(Completion::Lifecycle(outcome)).is_err() {
            break;
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
fn input_loop(rx: Receiver<InputJob>, tx: Sender<Completion>, progress: &InputProgress) {
    while let Ok(job) = rx.recv() {
        let result = run_input(&job);
        progress.advance();
        let completion = Completion::Input {
            session: job.session,
            result,
        };
        if tx.send(completion).is_err() {
            break;
        }
    }
}

/// Send one input job. Same serialisation as the message path: take the
/// per-pane flock first. A lock failure is an honest `Err`; nothing is typed.
fn run_input(job: &InputJob) -> Result<(), String> {
    let lock = || worker::acquire_pane_send_lock(&job.root, &job.target.socket, &job.session);
    match &job.payload {
        InputPayload::Text(text) => {
            let _guard = lock()?;
            job.target.type_text(&job.session, text)
        }
        InputPayload::Key(key) => {
            let _guard = lock()?;
            job.target.send_key(&job.session, key.clone())
        }
        InputPayload::Interrupt(key, sent) => {
            if sent.swap(true, Ordering::SeqCst) {
                return Ok(());
            }
            job.target.send_key(&job.session, key.clone())
        }
    }
}

/// Replace `app.workers` with a completion's list (DB-07): preserve the
/// selection by worker identity (the selected *name* is re-located in the
/// new list, instead of the old index silently landing on whoever now
/// sits there), then rebuild the tree cache for the new generation.
/// Without the rebuild a same-length replacement kept serving the old
/// list's guides and objective count until the next refresh pass — the
/// length-only validity check in `tui` could not tell the lists apart
/// (it is now fingerprint-checked there as a second line of defence).
/// When the selected worker is gone the index is left for
/// `rebuild_tree_cache`'s snap/clamp to settle.
fn replace_workers(app: &mut App, list: Vec<Worker>) {
    let selected_name: Option<Box<str>> = app.workers.get(app.selected).map(|w| w.name.clone());
    app.workers = list;
    if let Some(name) = selected_name.as_deref() {
        if let Some(pos) = app.workers.iter().position(|w| &*w.name == name) {
            app.selected = pos;
        }
    }
    tui::rebuild_tree_cache(app);
}

/// Apply one lifecycle completion to `App`, in memory only, in the same
/// order the old synchronous handler applied its inline result (result
/// toast first, then the list read that followed it, then selection
/// fixups). Returns whether `app.workers` was replaced.
fn apply_lifecycle(app: &mut App, outcome: LifecycleOutcome) -> bool {
    match outcome {
        LifecycleOutcome::Spawn {
            form: form_id,
            name,
            outcome,
            list,
        } => match outcome {
            Ok(warnings) => {
                // Land on the new worker in Browse only from the form that
                // asked for it, untouched since. Anywhere else the user has
                // moved on: closing another form would lose its text, and a
                // jumping selection would turn the next key on the wrong
                // worker.
                let from_form = matches!(
                    &app.screen,
                    Screen::New(form) if form.id == form_id && form.sent
                );
                if from_form {
                    app.screen = Screen::Browse;
                }
                let mut replaced = false;
                if let Some(list) = list {
                    match list {
                        Ok(list) => {
                            replace_workers(app, list);
                            replaced = true;
                        }
                        Err(e) => {
                            // Already logged on the worker thread; the
                            // started toast below overwrites this one,
                            // exactly as the inline handler's did.
                            app.toast = Some((e, now_secs()));
                        }
                    }
                }
                if from_form {
                    app.selected = app
                        .workers
                        .iter()
                        .position(|a| a.name.as_ref() == name.as_str())
                        .unwrap_or(0);
                }
                let message = if warnings.is_empty() {
                    format!("{name} started")
                } else {
                    format!("{} started ({})", name, warnings.join("; "))
                };
                app.toast = Some((message, now_secs()));
                replaced
            }
            Err(e) => {
                // The form is where the error belongs while it is still
                // up; if the user already cancelled out of it, the toast
                // is the only place the failure can still be seen.
                match &mut app.screen {
                    Screen::New(form) if form.id == form_id => form.error = Some(e),
                    _ => app.toast = Some((e, now_secs())),
                }
                false
            }
        },
        LifecycleOutcome::Restart { outcome, list } => {
            match outcome {
                Ok(name) => app.toast = Some((format!("{name} restarted"), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            apply_plain_list(app, list)
        }
        LifecycleOutcome::Status {
            name,
            status,
            outcome,
            list,
        } => {
            match outcome {
                Ok(()) => app.toast = Some((format!("{name} {status}"), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            apply_plain_list(app, list)
        }
        LifecycleOutcome::Kill {
            name,
            outcome,
            list,
        } => {
            match outcome {
                Ok(()) => app.toast = Some((format!("{name} killed"), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            apply_refreshed_list(app, list, false)
        }
        LifecycleOutcome::Delete {
            name,
            outcome,
            list,
        } => {
            match outcome {
                Ok(()) => app.toast = Some((format!("{name} deleted"), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            apply_refreshed_list(app, list, true)
        }
        LifecycleOutcome::OpenLog { lines } => {
            app.log = lines;
            app.log_scroll = 0;
            // Open only over Browse: if the user navigated into another
            // overlay or the New form while the read ran, hijacking the
            // screen (and discarding the form) would lose their place, and
            // under a filter prompt or typing mode it would take their text
            // as its keys. The text is stored either way; pressing `L` in
            // Browse re-reads and opens it then.
            if matches!(app.screen, Screen::Browse) && !app.filtering && app.input.is_none() {
                app.screen = Screen::Log;
            }
            false
        }
    }
}

/// Restart/status list handling, as inline before: assign on success, or
/// let the list read's error replace the result toast.
fn apply_plain_list(app: &mut App, list: Result<Vec<Worker>, String>) -> bool {
    match list {
        Ok(list) => {
            replace_workers(app, list);
            true
        }
        Err(e) => {
            app.toast = Some((e, now_secs()));
            false
        }
    }
}

/// Kill/delete list handling, as inline before: on a list error nothing
/// is assigned; otherwise a sweep warning replaces the result toast, the
/// activity map installs with the list, and delete clamps the selection.
fn apply_refreshed_list(
    app: &mut App,
    list: Result<RefreshedList, String>,
    clamp_selection: bool,
) -> bool {
    let refreshed = match list {
        Ok(refreshed) => refreshed,
        Err(e) => {
            app.toast = Some((e, now_secs()));
            return false;
        }
    };
    if let Some(warning) = refreshed.warning {
        app.toast = Some((warning, now_secs()));
    }
    replace_workers(app, refreshed.workers);
    if clamp_selection && app.selected >= app.workers.len() && !app.workers.is_empty() {
        app.selected = app.workers.len() - 1;
    }
    true
}

fn handle_action(
    app: &mut App,
    root: &Path,
    tmux: &Tmux,
    terminal: &mut Terminal,
    jobs: &mut ActionJobs,
    action: Action,
) -> ActionFlow {
    match action {
        Action::None => {
            jobs.flush_pending_input(app, root);
            ActionFlow::Continue
        }
        Action::Quit => {
            jobs.flush_pending_input(app, root);
            if jobs.holds_quit(app) {
                return ActionFlow::Continue;
            }
            ActionFlow::Quit
        }
        Action::Open(session) => {
            // DB-06 boundary (see module doc): attach stays synchronous
            // because it owns the terminal. Buffered input goes out
            // first, on the input thread, before the tty is handed over.
            jobs.flush_pending_input(app, root);
            // Resolve the worker's own socket: a session created before the
            // move to per-project servers lives on the shared one.
            let worker = app
                .workers
                .iter()
                .find(|w| w.session.as_ref() == session.as_str())
                .cloned();
            let target = worker
                .as_ref()
                .map_or_else(|| tmux.clone(), crate::worker::tmux_for);
            if !target.session_live(&session) {
                app.toast = Some((
                    format!("{session} is not running - press r to restart it"),
                    now_secs(),
                ));
                return ActionFlow::Continue;
            }
            if target.holds_client() {
                // Switching leaves the dashboard, so it is a quit too.
                if jobs.holds_quit(app) {
                    return ActionFlow::Continue;
                }
                match target.switch_client(&session) {
                    Ok(()) => return ActionFlow::Quit,
                    Err(e) => {
                        log::error("dashboard switch_client", &e);
                        app.toast = Some((format!("switch: {e}"), now_secs()));
                        return ActionFlow::Continue;
                    }
                }
            }
            terminal.suspend();
            let attached = target.attach(&session);
            terminal.resume();
            // tmux leaves its own input behind (mouse reports, a paste
            // marker). Drop it before the dashboard reads keys again, or the
            // next read turns it into commands.
            terminal.flush_pending();
            if let Err(e) = attached {
                log::error("dashboard attach", &e);
                app.toast = Some((format!("attach: {e}"), now_secs()));
            } else if let Some(worker) = worker.as_ref() {
                // The preview is gone: attaching is the moment a worker counts
                // as read, so its unread badge clears here (keyed by record
                // name, which is what the feed and `seen` use).
                tui::mark_viewed(app, &worker.name);
            }
            ActionFlow::Continue
        }
        Action::Spawn {
            form,
            name,
            harness,
            task,
            model,
        } => {
            jobs.flush_pending_input(app, root);
            let job_root: PathBuf = root.to_path_buf();
            let job_cfg: Config = app.cfg.clone();
            let job_tmux = tmux.clone();
            let outcome_name = name.clone();
            let request = SpawnRequest {
                name: name.clone(),
                harness,
                task,
                dir: None,
                resume: false,
                fresh: false,
                created: None,
                incarnation: None,
                orchestrator: None,
                parent: None,
                objective: String::new(),
                model,
                memory_mb: None,
                // The dashboard is a supervisor over the same command layer, not
                // a second policy: `default_approve` decides for both, so a
                // project that wants every spawn gated gets it from `n` too
                // (audit commands §5.1 — the dashboard hardcoded `false`).
                pending: app.cfg.general.default_approve,
                approve_timeout_secs: 0,
            };
            jobs.enqueue_lifecycle(
                app,
                &format!("spawning {name}"),
                move || match worker::spawn(&job_root, &job_cfg, &job_tmux, &request) {
                    Ok(spawned) => {
                        let warnings = spawned.warnings;
                        let list = Some(match registry::list(&job_root) {
                            Ok(list) => Ok(list),
                            Err(e) => {
                                log::error("dashboard list", &e);
                                Err(e)
                            }
                        });
                        LifecycleOutcome::Spawn {
                            form,
                            name: outcome_name,
                            outcome: Ok(warnings),
                            list,
                        }
                    }
                    Err(e) => {
                        log::error("dashboard spawn", &e);
                        LifecycleOutcome::Spawn {
                            form,
                            name: outcome_name,
                            outcome: Err(e),
                            list: None,
                        }
                    }
                },
            );
            ActionFlow::Continue
        }
        Action::Restart(name) => {
            jobs.flush_pending_input(app, root);
            let job_root: PathBuf = root.to_path_buf();
            let job_cfg: Config = app.cfg.clone();
            // The confirm screen already gated this keypress
            // synchronously in `tui`; the restart itself is a registry +
            // tmux sequence (with launch sleeps) and goes async.
            jobs.enqueue_lifecycle(app, &format!("restarting {name}"), move || {
                let outcome = match worker::restart(&job_root, &job_cfg, &name, false) {
                    Ok(a) => Ok(a.name.to_string()),
                    Err(e) => {
                        log::error("dashboard restart", &e);
                        Err(e)
                    }
                };
                let list = match registry::list(&job_root) {
                    Ok(list) => Ok(list),
                    Err(e) => {
                        log::error("dashboard list", &e);
                        Err(e)
                    }
                };
                LifecycleOutcome::Restart { outcome, list }
            });
            ActionFlow::Continue
        }
        Action::Kill(name) => {
            jobs.flush_pending_input(app, root);
            let job_root: PathBuf = root.to_path_buf();
            let job_cfg: Config = app.cfg.clone();
            let job_tmux = tmux.clone();
            let outcome_name = name.clone();
            jobs.enqueue_lifecycle(app, &format!("killing {name}"), move || {
                let outcome = match worker::kill(&job_root, &job_tmux, &name, false, false) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        log::error("dashboard kill", &e);
                        Err(e)
                    }
                };
                LifecycleOutcome::Kill {
                    name: outcome_name,
                    outcome,
                    list: refreshed_list(&job_root, &job_cfg),
                }
            });
            ActionFlow::Continue
        }
        Action::Delete(name) => {
            jobs.flush_pending_input(app, root);
            // As restart: the delete confirmation already happened
            // synchronously in `tui` key handling; the kill-with-forget
            // plus registry re-read go async.
            let job_root: PathBuf = root.to_path_buf();
            let job_cfg: Config = app.cfg.clone();
            let job_tmux = tmux.clone();
            let outcome_name = name.clone();
            jobs.enqueue_lifecycle(app, &format!("deleting {name}"), move || {
                let outcome = match worker::kill(&job_root, &job_tmux, &name, true, false) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        log::error("dashboard delete", &e);
                        Err(e)
                    }
                };
                LifecycleOutcome::Delete {
                    name: outcome_name,
                    outcome,
                    list: refreshed_list(&job_root, &job_cfg),
                }
            });
            ActionFlow::Continue
        }
        Action::OpenLog => {
            jobs.flush_pending_input(app, root);
            // Read the tail once, off-thread, and hand the overlay text
            // that is already sanitized: `draw_log` and the scroll keys
            // work on a `Vec<String>` and never touch the file again.
            let job_root: PathBuf = root.to_path_buf();
            jobs.enqueue_lifecycle(app, "reading log", move || {
                let lines = match crate::log::candidate(&job_root) {
                    Some(path) if path.exists() => {
                        match crate::log::read_tail(&path, crate::tui::LOG_LINES) {
                            Ok(lines) => lines
                                .iter()
                                .map(|line| sanitize_terminal_text(line))
                                .collect(),
                            Err(e) => vec![format!("cannot read {}: {}", path.display(), e)],
                        }
                    }
                    _ => Vec::new(),
                };
                LifecycleOutcome::OpenLog { lines }
            });
            ActionFlow::Continue
        }
        Action::InputPaste(text) => {
            // TUI-03 (minimal hook, see submit-result): one paste goes
            // to the pane as text via `type_text` — multiline pastes
            // travel as a single bracketed block, nothing is submitted.
            // Routed through the input worker like any other paste so
            // the per-pane flock serialises it against a concurrent
            // send; the buffered burst goes out first, in order.
            let Some(worker) = app.typing_target().cloned() else {
                return ActionFlow::Continue;
            };
            jobs.flush_pending_input(app, root);
            let target = crate::worker::tmux_for(&worker);
            jobs.enqueue_input(
                app,
                InputJob {
                    root: root.to_path_buf(),
                    target,
                    session: worker.session.to_string(),
                    payload: InputPayload::Text(text),
                },
            );
            ActionFlow::Continue
        }
        Action::Input(key) => {
            // Coalesce, do not send: printable bursts accumulate here and
            // leave as one `type_text`; see `buffer_input_key`. The
            // target is the worker typing mode was opened on.
            let Some(worker) = app.typing_target().cloned() else {
                return ActionFlow::Continue;
            };
            let target = crate::worker::tmux_for(&worker);
            jobs.buffer_input_key(app, root, target, worker.session.to_string(), key);
            ActionFlow::Continue
        }
        Action::Status(name, status) => {
            jobs.flush_pending_input(app, root);
            let job_root: PathBuf = root.to_path_buf();
            let outcome_name = name.clone();
            let outcome_status = status.clone();
            jobs.enqueue_lifecycle(app, &format!("setting {name} {status}"), move || {
                let outcome = match worker::set_status(&job_root, &name, &status) {
                    Ok(_) => Ok(()),
                    Err(e) => {
                        log::error("dashboard status", &e);
                        Err(e)
                    }
                };
                let list = match registry::list(&job_root) {
                    Ok(list) => Ok(list),
                    Err(e) => {
                        log::error("dashboard list", &e);
                        Err(e)
                    }
                };
                LifecycleOutcome::Status {
                    name: outcome_name,
                    status: outcome_status,
                    outcome,
                    list,
                }
            });
            ActionFlow::Continue
        }
    }
}

/// The kill/delete tail the old handler ran inline after the kill call:
/// re-read the registry, and only on success sweep statuses into it.
/// Shared by both actions because only the kill's `forget` flag and the
/// log scope differ.
fn refreshed_list(root: &Path, cfg: &Config) -> Result<RefreshedList, String> {
    match registry::list(root) {
        Ok(mut list) => {
            let warning = refresh_statuses(root, Some(cfg), &mut list, true);
            Ok(RefreshedList {
                workers: list,
                warning,
            })
        }
        Err(e) => {
            log::error("dashboard list", &e);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Instant;

    fn worker_named(name: &str) -> Worker {
        Worker {
            incarnation: "".into(),
            name: name.into(),
            harness: "omp".into(),
            task: "task".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
            session: format!("mx-{name}").into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            model: "".into(),
            launch: crate::registry::Launch::default(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    fn test_app(workers: Vec<Worker>) -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: Config::default(),
            workers,
            selected: 0,
            screen: Screen::Browse,
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
            filter: crate::tui::Field::new(""),
            filtering: false,
            log: Vec::new(),
            log_scroll: 0,
            feed: HashMap::new(),
            seen: HashMap::new(),
            results: HashMap::new(),
            input: None,
            tree: crate::tui::TreeIndex::default(),
            objective_count: 0,
        }
    }

    /// Hand-built jobs on hand-held channels: no worker threads, so the
    /// test observes exactly what the UI-side queueing produced.
    fn test_jobs(
        lifecycle_cap: usize,
        input_cap: usize,
    ) -> (
        ActionJobs,
        Receiver<LifecycleJob>,
        Receiver<InputJob>,
        Sender<Completion>,
    ) {
        let (lifecycle_tx, lifecycle_rx) = std::sync::mpsc::sync_channel(lifecycle_cap);
        let (input_tx, input_rx) = std::sync::mpsc::sync_channel(input_cap);
        let (completion_tx, completions) = std::sync::mpsc::channel::<Completion>();
        (
            ActionJobs {
                lifecycle_tx: Some(lifecycle_tx),
                input_tx: Some(input_tx),
                completions,
                input_progress: Arc::default(),
                input_queued: 0,
                lifecycle_outstanding: 0,
                input_outstanding: 0,
                busy_toast: None,
                pending_input: None,
            },
            lifecycle_rx,
            input_rx,
            completion_tx,
        )
    }

    /// A form whose spawn was just sent, and its id.
    fn sent_form() -> (Screen, u64) {
        let mut form = crate::tui::NewAgentForm::new(&Config::default());
        form.sent = true;
        let id = form.id;
        (Screen::New(form), id)
    }

    fn dummy_status_outcome() -> LifecycleOutcome {
        LifecycleOutcome::Status {
            name: "w1".to_string(),
            status: "done".to_string(),
            outcome: Ok(()),
            list: Ok(vec![worker_named("w1")]),
        }
    }

    #[test]
    fn slow_lifecycle_job_does_not_block_key_handling() {
        // DB-06 core proof: a lifecycle job gated mid-flight (the thread
        // HAS started it and will not finish until released) — enqueue
        // and poll return at once, the busy toast is showing, and a
        // navigation key is processed, all before the release. A
        // synchronous regression would sit inside the gate (bounded by
        // its 10 s recv_timeout, then fail these orderings).
        let mut jobs = ActionJobs::new();
        let mut app = test_app(vec![worker_named("w1"), worker_named("w2")]);
        app.selected = 0;
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let began = Instant::now();
        jobs.enqueue_lifecycle(&mut app, "setting w1 done", move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
            LifecycleOutcome::Status {
                name: "w1".to_string(),
                status: "done".to_string(),
                outcome: Ok(()),
                list: Ok(vec![worker_named("w1")]),
            }
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("lifecycle worker must start the gated job");
        assert_eq!(jobs.lifecycle_outstanding, 1, "job runs in the background");

        jobs.poll(&mut app);
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("setting w1 done..."),
            "busy state is visible while the job runs"
        );
        // The UI thread is free: a key navigates NOW, job still gated.
        let action = tui::handle_key(&mut app, Key::Char('j'));
        assert!(action.is_none(), "navigation key is handled in-memory");
        assert_eq!(app.selected, 1, "selection moved during the slow action");
        assert_eq!(
            jobs.lifecycle_outstanding, 1,
            "job still gated after the key"
        );

        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            jobs.poll(&mut app);
            if app.toast.as_ref().map(|(text, _)| text.as_str()) == Some("w1 done") {
                break;
            }
            assert!(Instant::now() < deadline, "completion never applied");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(jobs.lifecycle_outstanding, 0, "busy clears on completion");
        assert_eq!(app.workers.len(), 1, "completion list applied");
        assert_eq!(&*app.workers[0].name, "w1");
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "enqueue+key both completed without waiting out the gate"
        );
    }

    #[test]
    fn input_chars_coalesce_into_one_text_job() {
        let (mut jobs, _lifecycle_rx, input_rx, _completion_tx) = test_jobs(4, 64);
        let mut app = test_app(vec![worker_named("w1")]);
        let target = Tmux::new("default");
        let root = std::path::PathBuf::from("test-root");
        for ch in ['l', 's'] {
            jobs.buffer_input_key(
                &mut app,
                &root,
                target.clone(),
                "mx-w1".to_string(),
                Key::Char(ch),
            );
        }
        assert!(
            input_rx.try_recv().is_err(),
            "nothing is sent per character"
        );
        jobs.flush_pending_input(&mut app, &root);
        let job = input_rx.try_recv().expect("one coalesced job on flush");
        assert_eq!(job.session, "mx-w1");
        match job.payload {
            InputPayload::Text(text) => assert_eq!(text, "ls"),
            _ => panic!("burst must travel as one text job"),
        }
        assert_eq!(jobs.input_outstanding, 1);
        assert!(
            input_rx.try_recv().is_err(),
            "exactly one tmux send for the whole burst"
        );
    }

    #[test]
    fn input_enter_flushes_burst_before_the_enter_key() {
        let (mut jobs, _lifecycle_rx, input_rx, _completion_tx) = test_jobs(4, 64);
        let mut app = test_app(vec![worker_named("w1")]);
        let target = Tmux::new("default");
        let root = std::path::PathBuf::from("test-root");
        for ch in ['a', 'b'] {
            jobs.buffer_input_key(
                &mut app,
                &root,
                target.clone(),
                "mx-w1".to_string(),
                Key::Char(ch),
            );
        }
        jobs.buffer_input_key(&mut app, &root, target, "mx-w1".to_string(), Key::Enter);
        let first = input_rx.try_recv().expect("burst first");
        match first.payload {
            InputPayload::Text(text) => assert_eq!(text, "ab"),
            _ => panic!("burst must flush before Enter"),
        }
        let second = input_rx.try_recv().expect("then the Enter key itself");
        match second.payload {
            InputPayload::Key(Key::Enter) => {}
            _ => panic!("Enter must follow the flushed burst, in order"),
        }
        assert!(input_rx.try_recv().is_err());
    }

    #[test]
    fn lifecycle_queue_is_bounded_and_rejects_with_a_toast() {
        let (mut jobs, _lifecycle_rx, _input_rx, _completion_tx) = test_jobs(1, 64);
        let mut app = test_app(Vec::new());
        assert!(jobs.enqueue_lifecycle(&mut app, "first", dummy_status_outcome));
        assert!(
            !jobs.enqueue_lifecycle(&mut app, "second", dummy_status_outcome),
            "a full bounded queue refuses instead of blocking"
        );
        assert_eq!(jobs.lifecycle_outstanding, 1);
        let toast = app.toast.as_ref().map_or("", |(text, _)| text.as_str());
        assert!(toast.contains("queue full"), "refusal is visible: {toast}");
    }

    #[test]
    fn spawn_completion_applies_list_selection_and_toast() {
        let (mut jobs, _lifecycle_rx, _input_rx, completion_tx) = test_jobs(4, 64);
        jobs.lifecycle_outstanding = 1;
        jobs.busy_toast = Some("spawning w2...".to_string());
        let mut app = test_app(vec![worker_named("w1")]);
        let (form, id) = sent_form();
        app.screen = form;
        app.toast = Some(("spawning w2...".to_string(), now_secs()));
        completion_tx
            .send(Completion::Lifecycle(LifecycleOutcome::Spawn {
                form: id,
                name: "w2".to_string(),
                outcome: Ok(vec!["note".to_string()]),
                list: Some(Ok(vec![worker_named("w1"), worker_named("w2")])),
            }))
            .unwrap();
        let polled = jobs.poll(&mut app);
        assert!(polled.replaced && polled.dirty);
        assert!(
            matches!(app.screen, Screen::Browse),
            "form dismissed on success"
        );
        assert_eq!(app.selected, 1, "new worker selected by name");
        assert_eq!(app.workers.len(), 2);
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("w2 started (note)"),
            "busy toast replaced by the result toast"
        );
        assert_eq!(jobs.lifecycle_outstanding, 0);
    }

    #[test]
    fn spawn_error_goes_to_the_form_or_the_toast() {
        let (mut jobs, _lifecycle_rx, _input_rx, completion_tx) = test_jobs(4, 64);
        // Still on the New form: the error lands in the form, as inline.
        jobs.lifecycle_outstanding = 1;
        let mut app = test_app(Vec::new());
        let (form, id) = sent_form();
        app.screen = form;
        completion_tx
            .send(Completion::Lifecycle(LifecycleOutcome::Spawn {
                form: id,
                name: "w1".to_string(),
                outcome: Err("already exists".to_string()),
                list: None,
            }))
            .unwrap();
        jobs.poll(&mut app);
        match &app.screen {
            Screen::New(form) => {
                assert_eq!(form.error.as_deref(), Some("already exists"));
            }
            _ => panic!("failed spawn must stay on the New form"),
        }
        // User already cancelled out of the form: the toast carries it.
        app.screen = Screen::Browse;
        app.toast = None;
        jobs.lifecycle_outstanding = 1;
        completion_tx
            .send(Completion::Lifecycle(LifecycleOutcome::Spawn {
                form: id,
                name: "w1".to_string(),
                outcome: Err("already exists".to_string()),
                list: None,
            }))
            .unwrap();
        jobs.poll(&mut app);
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("already exists")
        );
    }

    #[test]
    fn a_finished_spawn_leaves_what_the_user_moved_on_to() {
        let spawned = |form| LifecycleOutcome::Spawn {
            form,
            name: "a0".to_string(),
            outcome: Ok(Vec::new()),
            list: Some(Ok(vec![worker_named("a0"), worker_named("w1")])),
        };
        // Another form: its text and its error line are its own.
        let mut app = test_app(vec![worker_named("w1")]);
        let (_, first) = sent_form();
        app.screen = sent_form().0;
        apply_lifecycle(&mut app, spawned(first));
        assert!(
            matches!(app.screen, Screen::New(_)),
            "the wrong form closed"
        );
        let failed = LifecycleOutcome::Spawn {
            form: first,
            name: "a0".to_string(),
            outcome: Err("no tmux".to_string()),
            list: None,
        };
        apply_lifecycle(&mut app, failed);
        assert!(matches!(&app.screen, Screen::New(form) if form.error.is_none()));
        // The same form, edited since it was sent.
        let (form, id) = sent_form();
        app.screen = form;
        tui::handle_key(&mut app, Key::Char('d'));
        apply_lifecycle(&mut app, spawned(id));
        assert!(matches!(app.screen, Screen::New(_)), "the text was lost");
        // Typing: the keys and the selection stay on their worker.
        let mut app = test_app(vec![worker_named("w1")]);
        tui::handle_key(&mut app, Key::Char('i'));
        apply_lifecycle(&mut app, spawned(id));
        assert_eq!(&*app.workers[app.selected].name, "w1");
        assert_eq!(app.typing_target().map(|w| &*w.name), Some("w1"));
    }

    #[test]
    fn quitting_with_a_job_running_takes_a_second_request() {
        let (mut jobs, _lifecycle_rx, _input_rx, _completion_tx) = test_jobs(4, 64);
        let mut app = test_app(Vec::new());
        assert!(!jobs.holds_quit(&mut app), "nothing to abandon");
        jobs.lifecycle_outstanding = 1;
        assert!(jobs.holds_quit(&mut app));
        assert!(!jobs.holds_quit(&mut app), "the second request leaves");
        // Once the warning is gone, so is the consent.
        app.toast = None;
        assert!(jobs.holds_quit(&mut app));
    }

    #[test]
    fn only_interrupts_travel_without_the_pane_lock() {
        let (mut jobs, _lifecycle_rx, input_rx, _completion_tx) = test_jobs(4, 64);
        let mut app = test_app(vec![worker_named("w1")]);
        for key in [Key::CtrlC, Key::Enter] {
            jobs.input_outstanding = 0;
            jobs.buffer_input_key(
                &mut app,
                Path::new("test-root"),
                Tmux::new("default"),
                "mx-w1".to_string(),
                key,
            );
        }
        let first = input_rx.try_recv().unwrap().payload;
        assert!(matches!(first, InputPayload::Interrupt(Key::CtrlC, _)));
        let second = input_rx.try_recv().unwrap().payload;
        assert!(matches!(second, InputPayload::Key(Key::Enter)));
    }

    #[test]
    fn busy_toast_restamps_without_clobbering_another_toast() {
        let (mut jobs, _lifecycle_rx, _input_rx, _completion_tx) = test_jobs(4, 64);
        jobs.lifecycle_outstanding = 1;
        jobs.busy_toast = Some("spawning x...".to_string());
        let mut app = test_app(Vec::new());
        // Toast slot empty (e.g. the busy toast expired): show busy again.
        jobs.poll(&mut app);
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("spawning x...")
        );
        // An unrelated toast (a refresh warning) is never overwritten.
        app.toast = Some(("refresh warning".to_string(), now_secs()));
        jobs.poll(&mut app);
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("refresh warning")
        );
        // The same busy text with an old stamp is re-stamped past its TTL.
        app.toast = Some(("spawning x...".to_string(), 0));
        jobs.poll(&mut app);
        assert_ne!(app.toast.as_ref().unwrap().1, 0, "busy toast re-stamped");
    }

    #[test]
    fn input_error_completion_toasts_and_stops_typing_until_escape() {
        let (mut jobs, _lifecycle_rx, _input_rx, completion_tx) = test_jobs(4, 64);
        jobs.input_outstanding = 1;
        let mut app = test_app(vec![worker_named("w1")]);
        tui::handle_key(&mut app, Key::Char('i'));
        // A late failure from another session is not this one's.
        for (session, stopped) in [("mx-other", false), ("mx-w1", true)] {
            completion_tx
                .send(Completion::Input {
                    session: session.to_string(),
                    result: Err("no session".to_string()),
                })
                .unwrap();
            jobs.poll(&mut app);
            assert_eq!(app.input.as_ref().map(|t| t.stopped), Some(stopped));
        }
        // The rest of the sentence is dropped, not run as commands.
        assert!(tui::handle_key(&mut app, Key::Char('d')).is_none());
        assert!(app.input.is_some());
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("input: no session")
        );
        assert_eq!(jobs.input_outstanding, 0);
    }

    #[test]
    fn inline_list_replacement_rebuilds_cache_and_keeps_selection_by_name() {
        // DB-07: a lifecycle completion replaces the list inline, at the
        // same length. The tree cache/objective count must be rebuilt for
        // the new generation (guides reflect the new parents/objectives),
        // and the selection must follow the same worker by name, not stay
        // glued to the old index.
        let mut child = worker_named("child");
        child.parent = "root".into();
        let mut app = test_app(vec![worker_named("root"), child.clone()]);
        app.selected = 1;
        tui::rebuild_tree_cache(&mut app);
        let rows = tui::tree_rows(&app.tree, 0..2);
        assert_eq!(rows[1].depth, 1, "child starts nested");

        let mut reparented = worker_named("child");
        reparented.parent = "".into();
        reparented.objective = "team-b".into();
        // Reordered same-length replacement: child first, now a root.
        let replaced = apply_plain_list(&mut app, Ok(vec![reparented, worker_named("root")]));
        assert!(replaced);
        assert_eq!(
            app.selected, 0,
            "selection followed `child` to its new index"
        );
        assert_eq!(&*app.workers[app.selected].name, "child");
        let rows = tui::tree_rows(&app.tree, 0..2);
        assert_eq!(rows[0].depth, 0, "guides rebuilt for the reparented list");
        assert!(
            app.tree.is_valid_for(&app.workers),
            "cache rebuilt for the replacement generation"
        );
        assert_eq!(
            tui::objective_count(&app),
            1,
            "objective count rebuilt, not stale"
        );
    }
}
