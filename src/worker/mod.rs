use crate::registry::Worker;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct SpawnRequest {
    pub name: String,
    pub harness: String,
    pub task: String,
    pub dir: Option<PathBuf>,
    /// Resume the previous conversation in the worker's session directory,
    /// for any harness that declares `resume_args`. New workers always start
    /// fresh; restart and restore resume.
    pub resume: bool,
    /// Start a new conversation instead of resuming. Used by
    /// `mx worker restart --fresh`.
    pub fresh: bool,
    /// Preserve the original creation time when restarting.
    pub created: Option<u64>,
    /// Preserve the original incarnation token when relaunching the SAME
    /// incarnation (restore after a reboot, approve of a pending record).
    /// `None` -- a fresh spawn, and every restart -- mints a new token in
    /// `build_record`. An empty `Some` is treated like `None` (a legacy
    /// record has no token to preserve).
    pub incarnation: Option<String>,
    /// Preserve the original orchestrator when restarting.
    pub orchestrator: Option<String>,
    /// Preserve the original parent when restarting.
    pub parent: Option<String>,
    /// Requested mx tool policy. `None` means "inherit from the parent"; for
    /// an orchestrator that resolves to every tool.
    pub mx_tools: Option<String>,
    /// Shared objective slug this worker belongs to. Empty means none.
    pub objective: String,
    /// Model pinned on the harness command line. Empty means the harness
    /// default; a non-empty value requires `model_args` in the harness config
    /// and fails the spawn otherwise instead of being dropped.
    pub model: String,
    /// Declared memory footprint in MB. `None` means "undeclared": a team
    /// with a memory budget then assumes an even share of it. The field is
    /// consumed only by the streaming budget; no per-worker memory limit
    /// reads it.
    pub memory_mb: Option<u64>,
    /// Write the record and stop: the harness is not launched until
    /// `mx worker approve NAME`. Set by `spawn --approve` and by
    /// `general.default_approve`.
    pub pending: bool,
    /// Seconds the pending worker may wait for approval. 0 means no deadline;
    /// the config default applies when this is left at 0.
    pub approve_timeout_secs: u64,
}

pub(crate) struct Spawned {
    pub agent: Worker,
    pub warnings: Vec<String>,
}

/// The one record read behind a spawn's tool-policy decision.
///
/// Counted per thread under `cfg(test)` so a test can prove a decision costs
/// one read instead of one read per branch (the refusal used to look the
/// caller up a second time just to describe it).
fn find_record(root: &Path, name: &str) -> Result<Option<Worker>, String> {
    #[cfg(test)]
    RECORD_READS.with(|c| c.set(c.get() + 1));
    crate::registry::find(root, name)
}

#[cfg(test)]
thread_local! {
    /// Record reads on this thread, reset by the `inherited_tools` tests.
    static RECORD_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_reads() -> u64 {
    RECORD_READS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_record_reads() {
    RECORD_READS.with(|c| c.set(0));
}

fn inherited_tools(root: &Path, parent: &str) -> Result<crate::policy::ToolPolicy, String> {
    if parent.is_empty() {
        // Defense in depth (ID-01, SPEC-02 §7): an empty parent inherits
        // `all()` only for a resolved orchestrator or the warned no-tty
        // unresolved caller. The spawn surfaces already pass an explicit
        // `Some(caller.spawn_parent(..))`, so an empty parent reaching here
        // under a restricted pane caller, a record-less pane, or a claimed
        // name with no (or a restricted) record must not widen to `all()`.
        // An unrestricted worker keeps `all()` for a root parent, which is
        // what restarting a root worker under it needs.
        return inherited_root_tools(root, &resolve_caller(root));
    }
    Ok(find_record(root, parent)?
        .and_then(|record| record.mx_tools).map_or_else(crate::policy::ToolPolicy::all, crate::policy::ToolPolicy::from_names))
}

/// The tool policy a root spawn inherits from the caller itself.
///
/// One read of the caller's record answers both the decision and the allowed
/// set the refusal prints: the message never re-reads the record it just
/// judged. A registry that cannot be read is an error, not a policy refusal,
/// so `find_record`'s `Err` comes back unchanged.
fn inherited_root_tools(
    root: &Path,
    caller: &Caller,
) -> Result<crate::policy::ToolPolicy, String> {
    match caller {
        Caller::Orchestrator | Caller::NoTty { env_name: None } => {
            Ok(crate::policy::ToolPolicy::all())
        }
        Caller::Worker { name, .. } => match find_record(root, name)? {
            Some(record) if record.mx_tools.is_none() => Ok(crate::policy::ToolPolicy::all()),
            Some(record) => Err(format!(
                "tool policy `all` widens what this caller allows (allowed: {}): a root spawn needs a resolved orchestrator",
                crate::policy::ToolPolicy::from_names(record.mx_tools.unwrap_or_default()).describe()
            )),
            None => Err(format!(
                "tool policy `all` widens what this caller allows (allowed: {}): a root spawn needs a resolved orchestrator",
                crate::policy::ToolPolicy::from_names(Vec::<String>::new()).describe()
            )),
        },
        Caller::NoTty { env_name: Some(name) } => match find_record(root, name)? {
            Some(record) if record.mx_tools.is_none() => Ok(crate::policy::ToolPolicy::all()),
            _ => Err(format!(
                "tool policy `all` widens what worker `{}` allows: a root spawn needs a resolved orchestrator",
                crate::util::display_safe(name, false)
            )),
        },
        Caller::PaneWithoutRecord { .. } => Err(
            "tool policy `all` widens what this caller allows (allowed: no tools): a pane without a worker record is restricted to nothing"
                .to_string(),
        ),
    }
}

fn policy_for_record(worker: &Worker) -> crate::policy::ToolPolicy {
    worker
        .mx_tools
        .as_ref().map_or_else(crate::policy::ToolPolicy::all, |names| crate::policy::ToolPolicy::from_names(names.iter().cloned()))
}

mod approve;
mod broadcast;
mod diagnose;
mod health;
mod identity;
mod kill;
mod refresh;
mod restart;
mod session;
mod spawn;
mod spawn_support;
mod status;
mod team;
mod team_spawn;
mod tree;
mod wait;

pub(crate) use approve::*;
pub(crate) use broadcast::*;
pub(crate) use diagnose::*;
pub(crate) use health::*;
pub(crate) use identity::*;
pub(crate) use kill::*;
pub(crate) use refresh::*;
pub(crate) use restart::*;
pub(crate) use session::*;
pub(crate) use spawn::*;
pub(crate) use spawn_support::*;
pub(crate) use status::*;
pub(crate) use team::*;
pub(crate) use team_spawn::*;
pub(crate) use tree::*;
pub(crate) use wait::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{Caller, CallerVia};

    /// A project root holding the given `name -> mx_tools` records, laid out
    /// the way the registry reads them under `cfg(test)` (local state mode).
    fn fixture(tag: &str, records: &[(&str, Option<&str>)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "mx-inherit-{tag}-{}",
            crate::util::random_id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
        for (name, mx_tools) in records {
            let tools = match mx_tools {
                Some(spec) => {
                    let names: Vec<String> = spec
                        .split(',')
                        .map(|n| format!("\"{}\"", n.trim()))
                        .collect();
                    format!("[{}]", names.join(","))
                }
                None => "null".to_string(),
            };
            std::fs::write(
                root.join(format!(".mx/workers/{name}.json")),
                format!(
                    r#"{{"name":"{name}","harness":"omp","task":"x","dir":"/tmp","session":"mx-{name}","created":1,"updated":1,"status":"running","orchestrator":"","parent":"","depth":0,"socket":"","mx_tools":{tools}}}"#
                ),
            )
            .unwrap();
        }
        root
    }

    /// A restricted worker under a parent that exists inherits the parent's
    /// policy, and the decision costs exactly one record read.
    #[test]
    fn a_restricted_child_inherits_its_parents_policy_from_one_read() {
        let root = fixture("child", &[("lead", Some("message_parent"))]);
        reset_record_reads();
        let policy = inherited_tools(&root, "lead").expect("a live parent inherits");
        assert_eq!(record_reads(), 1, "one parent record, one read");
        assert!(policy.allows("message_parent"), "{}", policy.describe());
        assert!(!policy.allows("list_workers"), "{}", policy.describe());

        // An absent parent still inherits `all()`: the historical behaviour of
        // a parent record deleted under a live child.
        reset_record_reads();
        assert!(inherited_tools(&root, "gone")
            .expect("a missing parent record keeps `all()`")
            .is_unrestricted());
        assert_eq!(record_reads(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The refusal for a root spawn names the allowed policy from the same
    /// single read that judged the caller: the `allowed:` list is never the
    /// product of a second lookup.
    #[test]
    fn a_root_spawn_refusal_names_the_allowed_policy_from_one_read() {
        let root = fixture(
            "refusal",
            &[
                ("restricted", Some("message_parent")),
                ("free", None),
            ],
        );

        // A pane caller with a restricted record: refused, and the message
        // carries the record's allowed set.
        reset_record_reads();
        let err = inherited_root_tools(
            &root,
            &Caller::Worker {
                name: "restricted".to_string(),
                via: CallerVia::Pane,
            },
        )
        .expect_err("a restricted pane caller must not widen to `all`");
        assert_eq!(record_reads(), 1, "the message reuses the read");
        assert!(
            err.contains("widens what this caller allows (allowed: message_parent)"),
            "{err}"
        );
        assert!(err.contains("a root spawn needs a resolved orchestrator"), "{err}");

        // A claimed no-tty name backed by a restricted record: refused, and
        // named.
        reset_record_reads();
        let err = inherited_root_tools(
            &root,
            &Caller::NoTty {
                env_name: Some("restricted".to_string()),
            },
        )
        .expect_err("a restricted env claim must not widen to `all`");
        assert_eq!(record_reads(), 1);
        assert!(
            err.contains("widens what worker `restricted` allows"),
            "{err}"
        );

        // A record that exists with no `mx_tools` keeps `all()`.
        reset_record_reads();
        assert!(inherited_root_tools(
            &root,
            &Caller::Worker {
                name: "free".to_string(),
                via: CallerVia::Pane,
            },
        )
        .expect("an unrestricted record keeps `all()`")
        .is_unrestricted());
        assert_eq!(record_reads(), 1);

        // The orchestrator and the warned no-tty caller read nothing at all.
        reset_record_reads();
        for caller in [Caller::Orchestrator, Caller::NoTty { env_name: None }] {
            assert!(inherited_root_tools(&root, &caller)
                .expect("the orchestrator keeps `all()`")
                .is_unrestricted());
        }
        // A pane without a record is a hard refusal with no lookup either.
        let err = inherited_root_tools(
            &root,
            &Caller::PaneWithoutRecord {
                tty: "/dev/pts/9".to_string(),
                session: "mx-gone".to_string(),
            },
        )
        .expect_err("a pane without a record is restricted to nothing");
        assert_eq!(
            err,
            "tool policy `all` widens what this caller allows (allowed: no tools): a pane without a worker record is restricted to nothing"
        );
        assert_eq!(record_reads(), 0, "no record is read for these callers");

        let _ = std::fs::remove_dir_all(&root);
    }
}
