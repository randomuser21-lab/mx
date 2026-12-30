//! Which conversation a launch opens: a new one that gets the task, or the
//! worker's own, continued.

use super::SpawnRequest;
use crate::config::Harness;
use crate::harness::{HarnessCtx, Saved};
use crate::registry::{new_conversation_id, Worker};
use crate::util::display_safe;
use std::path::Path;

/// First message of a continued conversation, which already holds the task.
const RESUMED: &str = "mx restarted your session. If your task is not finished, continue it from where you stopped. If it is finished, report its result again.";

/// How a launch opens the harness's conversation.
pub(crate) struct Opening {
    /// Goes in the record.
    pub conversation: Box<str>,
    /// Continue that conversation instead of starting it.
    pub resume: bool,
    /// Continue it with the configured `resume_args`, which take the place of
    /// the prompt.
    pub by_resume_args: bool,
    /// What the harness is told first. The record keeps the task itself.
    pub prompt: String,
    /// Why a relaunch could not continue the conversation.
    pub started_over: Option<String>,
}

impl Opening {
    fn new_conversation(task: &str, started_over: Option<String>) -> Opening {
        Opening {
            conversation: new_conversation_id(),
            resume: false,
            by_resume_args: false,
            prompt: task.to_string(),
            started_over,
        }
    }

    /// The id a driver may put on the command line: none when the configured
    /// `resume_args` already choose the conversation.
    pub(crate) fn driver_id(&self) -> &str {
        if self.by_resume_args {
            ""
        } else {
            &self.conversation
        }
    }
}

/// Decide how `request` opens its conversation. `previous` is the record a
/// relaunch replaces, `existing` every record of the project.
pub(crate) fn opening(
    root: &Path,
    harness: &Harness,
    dir: &Path,
    session: &str,
    request: &SpawnRequest,
    previous: Option<&Worker>,
    existing: &[Worker],
) -> Opening {
    let kind = crate::harness::from_name(&harness.name);
    let task = request.task.trim();
    let Some(previous) = previous.filter(|_| request.resume && !request.fresh) else {
        return Opening::new_conversation(task, None);
    };
    let start_over = |why: &str| {
        Opening::new_conversation(
            task,
            Some(format!(
                "worker `{}` starts over with its original task: {why}",
                display_safe(&previous.name, false)
            )),
        )
    };
    if previous.launch.undelivered {
        return start_over("its last launch ended before the task was typed");
    }
    let resumed = |by_resume_args: bool, prompt: String| Opening {
        conversation: previous.launch.conversation.clone(),
        resume: true,
        by_resume_args,
        prompt,
        started_over: None,
    };
    if !harness.resume_args.is_empty() {
        // A record with a prompt to deliver is `running`, one that resumes this
        // way is `waiting`: this launch never got to deliver its task.
        if previous.launch.starting.is_some() && &*previous.status == "running" {
            return start_over("its last launch was interrupted");
        }
        let bare = harness.resume_args == kind.spec.resume_args;
        let shared = |other: &&Worker| {
            !(other.name == previous.name && other.same_incarnation(previous))
                && std::ptr::eq(crate::harness::from_name(&other.harness), kind)
                && kind.driver.shares_conversations(dir, &other.dir)
        };
        if let Some(other) = existing.iter().find(shared).filter(|_| bare) {
            return start_over(&format!(
                "`{}` can only resume the latest conversation of a folder, and worker `{}` uses the same one",
                display_safe(&harness.name, false),
                display_safe(&other.name, false)
            ));
        }
        return resumed(true, String::new());
    }
    let ctx = HarnessCtx {
        worker: &previous.name,
        root,
        dir,
        session,
        command: &harness.command,
        args: &harness.args,
        conversation: &previous.launch.conversation,
        resume: true,
    };
    let note = if task.is_empty() { "" } else { RESUMED };
    match kind.driver.saved_conversation(&ctx) {
        Saved::Yes => resumed(false, note.to_string()),
        Saved::Unknown if task.is_empty() => resumed(false, String::new()),
        Saved::Unknown => resumed(false, format!("{note}\n\nYour task was:\n{task}")),
        Saved::No(why) => start_over(why),
    }
}
