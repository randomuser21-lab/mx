use super::{SpawnRequest, Spawned};
use std::path::PathBuf;

/// Fields a `spawn-team` member may carry (`workers[i]` in the spec). The
/// top-level keys live in [`SPAWN_TEAM_ARGS`]; `team_spec_from_json` refuses
/// anything outside either list, so an unknown key is reported at the level
/// that carries it instead of vanishing.
const SPAWN_TEAM_MEMBER_ARGS: &[&str] = &["name", "task", "harness", "model", "memory_mb"];

/// The fields a `spawn-team` specification may carry at the top level.
const SPAWN_TEAM_ARGS: &[&str] = &[
    "objective",
    "directory",
    "harness",
    "max_in_flight",
    "memory_budget_mb",
    "stream_timeout_secs",
    "close_done",
    "workers",
];

/// Reject the first key outside `allowed`, naming the offending field as
/// `display(key)` renders it and suggesting the closest allowed field when
/// one is plausibly the word the caller meant. Only names are checked: an
/// explicit null on a known key stays an absent optional.
fn check_unknown_fields<'a>(
    keys: impl Iterator<Item = &'a str>,
    allowed: &[&str],
    context: &str,
    display: impl Fn(&str) -> String,
) -> Result<(), String> {
    for key in keys {
        if allowed.contains(&key) {
            continue;
        }
        let suggestion = crate::util::did_you_mean(key, allowed)
            .map_or_else(String::new, |candidate| {
                format!("; did you mean `{}`?", display(candidate))
            });
        return Err(format!(
            "unknown argument `{}` {context}{suggestion}",
            display(key)
        ));
    }
    Ok(())
}

/// One team spawn: the workers created, the ones that failed, and — when a
/// streaming budget stopped the batch early — the ones that never started.
#[derive(Default)]
pub(crate) struct TeamSpawned {
    pub created: Vec<Spawned>,
    pub failed: Vec<(String, String)>,
    /// Members the stream did not reach before it stopped. They were never
    /// started, so they are not failures; a caller that wants them replays the
    /// spec without the others.
    pub deferred: Vec<String>,
    /// Why the stream stopped, when it deferred members.
    pub stopped: Option<String>,
}

impl TeamSpawned {
    /// The report `mx worker spawn-team` returns; the JSON shape is part of
    /// the CLI contract callers parse.
    pub(crate) fn to_json(&self) -> String {
        let created: Vec<String> = self
            .created
            .iter()
            .map(|spawned| {
                format!(
                    "{{\"name\":{},\"session\":{},\"harness\":{}}}",
                    crate::registry::json_string(&spawned.agent.name),
                    crate::registry::json_string(&spawned.agent.session),
                    crate::registry::json_string(&spawned.agent.harness)
                )
            })
            .collect();
        let failed: Vec<String> = self
            .failed
            .iter()
            .map(|(name, error)| {
                format!(
                    "{{\"name\":{},\"error\":{}}}",
                    crate::registry::json_string(name),
                    crate::registry::json_string(error)
                )
            })
            .collect();
        // Warnings were invisible before: a team reported as created even
        // when every member failed to get its return key bound.
        let warnings: Vec<String> = self
            .created
            .iter()
            .flat_map(|spawned| {
                spawned.warnings.iter().map(|warning| {
                    format!(
                        "{{\"name\":{},\"warning\":{}}}",
                        crate::registry::json_string(&spawned.agent.name),
                        crate::registry::json_string(warning)
                    )
                })
            })
            .collect();
        // `deferred` is appended only when it is non-empty: a team that
        // started everyone keeps the exact report shape callers already parse.
        let deferred = if self.deferred.is_empty() {
            String::new()
        } else {
            format!(
                ",\"deferred\":[{}]",
                self.deferred
                    .iter()
                    .map(|name| crate::registry::json_string(name))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        // The same rule for the members that run without their task: they are
        // in `created`, and the reason is in `warnings`.
        let undelivered: Vec<String> = self
            .created
            .iter()
            .filter(|spawned| spawned.undelivered.is_some())
            .map(|spawned| crate::registry::json_string(&spawned.agent.name))
            .collect();
        let undelivered = if undelivered.is_empty() {
            String::new()
        } else {
            format!(",\"undelivered\":[{}]", undelivered.join(","))
        };
        format!(
            "{{\"created\":[{}],\"failed\":[{}],\"warnings\":[{}]{}{}}}",
            created.join(","),
            failed.join(","),
            warnings.join(","),
            deferred,
            undelivered
        )
    }
}

/// The streaming budget for one team: how many members may run at once, and
/// how much memory they may declare between them. Both are optional, and a
/// team with neither starts every member without waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StreamBudget {
    /// `--max-in-flight`: at most this many members running at once.
    pub max_in_flight: Option<usize>,
    /// `--memory-budget`: what the declared memory of the members may add up
    /// to, in MB. A member counts until its process ends, not until it
    /// reports: a finished harness that waits at its prompt still uses it.
    pub memory_mb: Option<u64>,
    /// How long the whole stream may take before it stops and reports the
    /// members it never started. Zero means "use the surface default".
    pub settle_secs: u64,
    /// `--close-done`: close the session of a member that reported `done`
    /// while others wait for their turn.
    pub close_done: bool,
}

impl StreamBudget {
    /// Read the optional budget fields out of a spec object. Absent, null and
    /// zero mean "no budget": a zero limit would deadlock the stream, and a
    /// caller that writes one means "unset". Any other value that is not a
    /// whole number is refused: a cap of `"4"` or `4.0` read as "unset" starts
    /// the whole team, which is what the caller asked mx not to do.
    fn from_json(object: &[(String, crate::registry::Json)]) -> Result<Self, String> {
        use crate::registry::Json;
        let field = |key: &str| object.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let number = |key: &str| -> Result<Option<u64>, String> {
            match field(key) {
                None | Some(Json::Null) => Ok(None),
                Some(value) => value.as_u64().map(|n| (n > 0).then_some(n)).ok_or_else(|| {
                    format!(
                        "`{key}` must be a whole number, 0 or more, not {}",
                        value.to_json()
                    )
                }),
            }
        };
        Ok(StreamBudget {
            max_in_flight: number("max_in_flight")?.map(|n| n as usize),
            memory_mb: number("memory_budget_mb")?,
            settle_secs: number("stream_timeout_secs")?.unwrap_or(0),
            close_done: match field("close_done") {
                None | Some(Json::Null) => false,
                Some(value) => value.as_bool().ok_or_else(|| {
                    format!(
                        "`close_done` must be true or false, not {}",
                        value.to_json()
                    )
                })?,
            },
        })
    }
}

/// What the stream is allowed to do, decided once from the budget and the
/// members' own declarations. Pure arithmetic: the whole batching policy is
/// here, so it is testable without a tmux server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamPlan {
    /// How many members may be in flight at once.
    pub cap: usize,
    /// Assumed cost of each member, in MB, in spec order. Zero means "the
    /// budget does not constrain this member".
    pub estimates: Vec<u64>,
    /// The ceiling the estimates add up to, when there is one.
    pub budget: Option<u64>,
}

impl StreamPlan {
    pub(crate) fn is_streaming(&self) -> bool {
        self.cap != usize::MAX || self.budget.is_some()
    }
}

/// Build the streaming plan for `declared` (one entry per member, in spec
/// order) under `budget`.
///
/// The per-member estimate is the member's own declaration, or an even share
/// of the budget across the members that could run at once. Without
/// `--max-in-flight` the budget alone decides the cap: the biggest declared
/// member is assumed to be the one that sets the room, and a team where nobody
/// declares anything is assumed to cost the whole budget per member, so it
/// runs one at a time. That is the safe reading of a budget with no other
/// information, and it is what makes `--memory-budget` alone useful.
pub(crate) fn plan_stream(declared: &[Option<u64>], budget: StreamBudget) -> StreamPlan {
    let cap = match budget.max_in_flight {
        Some(cap) => cap.max(1),
        None if budget.memory_mb.is_some() => {
            let biggest = declared.iter().flatten().copied().max();
            match (budget.memory_mb, biggest) {
                (Some(total), Some(biggest)) => (total / biggest.max(1)).max(1) as usize,
                _ => 1,
            }
        }
        None => usize::MAX,
    };
    let share = budget.memory_mb.map(|total| total / (cap.max(1) as u64));
    let estimates = declared
        .iter()
        .map(|declared| declared.unwrap_or(share.unwrap_or(0)))
        .collect();
    StreamPlan {
        cap,
        estimates,
        budget: budget.memory_mb,
    }
}

/// Which members may start now, in spec order, given the members still working
/// (`running`), the finished ones whose process is still there (`idle`), and
/// the first index not started yet.
///
/// A member starts while there is room in the cap, which counts the running
/// members, and in the budget, which counts the idle ones too. A member whose
/// own estimate is bigger than the whole budget still starts,
/// alone: an estimate is a scheduling hint, not a refusal, and refusing it
/// would make the team unstartable. Nothing else starts with it.
pub(crate) fn ready_to_start(
    plan: &StreamPlan,
    running: &[usize],
    idle: &[usize],
    next: usize,
) -> Vec<usize> {
    let mut chosen: Vec<usize> = Vec::new();
    let mut used: u64 = running
        .iter()
        .chain(idle)
        .fold(0, |sum, index| sum.saturating_add(plan.estimates[*index]));
    for index in next..plan.estimates.len() {
        if running.len() + chosen.len() >= plan.cap {
            break;
        }
        let cost = plan.estimates[index];
        let over = plan
            .budget
            .is_some_and(|budget| used.saturating_add(cost) > budget);
        // Over the budget: wait for the room, unless this member would run
        // alone anyway (nothing in memory and nothing chosen yet).
        if over && !(chosen.is_empty() && running.is_empty() && idle.is_empty()) {
            break;
        }
        chosen.push(index);
        used = used.saturating_add(cost);
        if over {
            break;
        }
    }
    chosen
}
/// One member of a team specification, before it becomes a `SpawnRequest`.
pub(crate) struct TeamMember {
    pub name: String,
    pub task: String,
    pub harness: Option<String>,
    pub model: Option<String>,
    /// Declared memory footprint in MB, used by the streaming budget. A
    /// member that declares none is assumed to cost an even share of the
    /// budget.
    pub memory_mb: Option<u64>,
}

/// A parsed `spawn-team` specification: the fields shared by every member,
/// plus one entry per worker.
pub(crate) struct TeamSpec {
    pub objective: String,
    pub directory: Option<PathBuf>,
    /// Harness for every member that names none. A team usually runs one
    /// harness, and repeating it in twelve members is how a spec drifts.
    pub harness: Option<String>,
    /// Streaming budget for the whole team. The default starts every member
    /// at once, which is what a team did before there was a budget.
    pub budget: StreamBudget,
    pub members: Vec<TeamMember>,
}

impl TeamSpec {
    /// Turn the specification into spawn requests for one parent.
    pub(crate) fn requests(self, parent: Option<&str>, default_harness: &str) -> Vec<SpawnRequest> {
        self.members
            .into_iter()
            .map(|member| SpawnRequest {
                name: member.name,
                harness: member
                    .harness
                    .or_else(|| self.harness.clone())
                    .unwrap_or_else(|| default_harness.to_string()),
                task: member.task,
                dir: self.directory.clone(),
                parent: parent.map(str::to_string),
                objective: self.objective.clone(),
                model: member.model.unwrap_or_default(),
                memory_mb: member.memory_mb,
                ..SpawnRequest::default()
            })
            .collect()
    }
}

/// Read a team specification from the JSON shape `mx worker spawn-team`
/// accepts: `{"objective":…,"directory":…,"harness":…,"max_in_flight":…,
/// "memory_budget_mb":…,"stream_timeout_secs":…,"close_done":…,"workers":[…]}` where each
/// worker is `{"name":…,"task":…,"harness":…,"model":…,"memory_mb":…}`.
/// Unknown fields are refused at both levels — a member error names
/// `workers[i].field` — because this parser backs the CLI `spawn-team --file`
/// surface, where a typo would otherwise vanish.
pub(crate) fn team_spec_from_json(spec: &crate::registry::Json) -> Result<TeamSpec, String> {
    let object = spec
        .as_object()
        .ok_or("the team spec must be a JSON object")?;
    // Strict top level: the spec's own keys, budget keys included.
    check_unknown_fields(
        object.iter().map(|(key, _)| key.as_str()),
        SPAWN_TEAM_ARGS,
        "in the team spec",
        std::string::ToString::to_string,
    )?;
    let field = |key: &str| object.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let text = |key: &str| match field(key) {
        None | Some(crate::registry::Json::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| format!("`{key}` must be a string")),
    };
    let Some(crate::registry::Json::Array(members_json)) = field("workers") else {
        return Err("the team spec needs a `workers` array".to_string());
    };
    if members_json.is_empty() {
        return Err("the team spec needs at least one worker".to_string());
    }
    let mut members = Vec::new();
    for (i, item) in members_json.iter().enumerate() {
        let member = item
            .as_object()
            .ok_or_else(|| format!("`workers[{i}]` must be an object"))?;
        check_unknown_fields(
            member.iter().map(|(key, _)| key.as_str()),
            SPAWN_TEAM_MEMBER_ARGS,
            "in the team spec",
            |field| format!("workers[{i}].{field}"),
        )?;
        let pick = |key: &str| member.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let name = pick("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("`workers[{i}].name` is required"))?;
        let task = pick("task")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("`workers[{i}].task` is required"))?;
        let optional = |key: &str| match pick(key) {
            None | Some(crate::registry::Json::Null) => Ok(None),
            Some(value) => value
                .as_str()
                .map(|s| Some(s.to_string()))
                .ok_or_else(|| format!("`workers[{i}].{key}` must be a string")),
        };
        let memory_mb =
            match pick("memory_mb") {
                None | Some(crate::registry::Json::Null) => None,
                Some(value) => Some(value.as_u64().filter(|mb| *mb > 0).ok_or_else(|| {
                    format!("`workers[{i}].memory_mb` must be a positive integer")
                })?),
            };
        members.push(TeamMember {
            name: name.to_string(),
            task: task.to_string(),
            harness: optional("harness")?,
            model: optional("model")?,
            memory_mb,
        });
    }
    Ok(TeamSpec {
        objective: text("objective")?.unwrap_or_default(),
        directory: text("directory")?.map(PathBuf::from),
        harness: text("harness")?,
        budget: StreamBudget::from_json(object)?,
        members,
    })
}
/// Upper bound on one `spawn_team` call. Large enough for a 100-agent swarm
/// with a streaming budget, while still bounding one call's report.
pub(crate) const MAX_TEAM: usize = 512;

#[cfg(test)]
mod tests {
    use super::*;
    /// The batching policy, without a tmux server: the plan decides the cap
    /// and each member's assumed cost, and `ready_to_start` is the only thing
    /// that says who may run now.
    fn plan(cap: Option<usize>, budget: Option<u64>, declared: &[Option<u64>]) -> StreamPlan {
        plan_stream(
            declared,
            StreamBudget {
                max_in_flight: cap,
                memory_mb: budget,
                ..StreamBudget::default()
            },
        )
    }

    /// A budget field of the wrong type is a typo in the spec, not "unset":
    /// reading `"max_in_flight": "4"` as no cap starts every member at once.
    #[test]
    fn a_budget_of_the_wrong_type_is_refused_not_ignored() {
        let spec = |key: &str, value: crate::registry::Json| {
            vec![(
                "workers".to_string(),
                crate::registry::Json::Array(Vec::new()),
            )]
            .into_iter()
            .chain(std::iter::once((key.to_string(), value)))
            .collect::<Vec<_>>()
        };
        for key in ["max_in_flight", "memory_budget_mb", "stream_timeout_secs"] {
            let err =
                StreamBudget::from_json(&spec(key, crate::registry::Json::String("4".into())))
                    .expect_err("a string budget must be refused");
            assert!(err.contains(key), "the error must name the field: {err}");
        }
        // P1-17: a number that is not a whole one is no better.
        for raw in ["4.0", "-1", "1e3", "99999999999999999999"] {
            let err = StreamBudget::from_json(&spec(
                "max_in_flight",
                crate::registry::Json::Number(raw.into()),
            ))
            .expect_err("a budget must be a whole number");
            assert!(err.contains("max_in_flight") && err.contains(raw), "{err}");
        }
        // A number is still read, and zero stays "unset" (a zero cap would
        // deadlock the stream).
        let ok = StreamBudget::from_json(&spec(
            "max_in_flight",
            crate::registry::Json::Number("4".into()),
        ))
        .expect("a number is valid");
        assert_eq!(ok.max_in_flight, Some(4));
        let zero = StreamBudget::from_json(&spec(
            "max_in_flight",
            crate::registry::Json::Number("0".into()),
        ))
        .expect("zero is not a type error");
        assert_eq!(zero.max_in_flight, None);
    }

    #[test]
    fn no_budget_starts_everyone_at_once() {
        let plan = plan(None, None, &[None, None, None]);
        assert_eq!(plan.cap, usize::MAX);
        assert_eq!(plan.estimates, vec![0, 0, 0]);
        assert!(!plan.is_streaming());
        // One call, every member, in spec order: the pre-budget behaviour.
        assert_eq!(ready_to_start(&plan, &[], &[], 0), vec![0, 1, 2]);
    }

    #[test]
    fn max_in_flight_lets_the_next_member_in_as_one_settles() {
        let plan = plan(Some(2), None, &[None, None, None, None]);
        assert_eq!(plan.cap, 2);
        assert_eq!(ready_to_start(&plan, &[], &[], 0), vec![0, 1]);
        // Both slots busy: nothing starts even though members remain.
        assert!(ready_to_start(&plan, &[0, 1], &[], 2).is_empty());
        // One settled: exactly one more starts, not the whole rest.
        assert_eq!(ready_to_start(&plan, &[0], &[], 2), vec![2]);
        assert_eq!(ready_to_start(&plan, &[1], &[], 2), vec![2]);
        assert_eq!(ready_to_start(&plan, &[], &[], 2), vec![2, 3]);
    }

    #[test]
    fn memory_budget_batches_members_by_their_declared_cost() {
        // 15 runs on 15.8 GB, three at a time: the wave script's arithmetic.
        let declared: Vec<Option<u64>> = std::iter::repeat_n(Some(5_200), 15).collect();
        let plan = plan(Some(3), Some(15_800), &declared);
        assert_eq!(plan.cap, 3);
        assert_eq!(plan.estimates, vec![5_200; 15]);
        // 5200 * 3 = 15600 fits; a fourth would be 20800.
        assert_eq!(ready_to_start(&plan, &[], &[], 0), vec![0, 1, 2]);
        assert!(ready_to_start(&plan, &[0, 1, 2], &[], 3).is_empty());
        assert_eq!(ready_to_start(&plan, &[0, 1], &[], 3), vec![3]);
    }

    /// P1-19: a finished member frees its slot, and its memory only when its
    /// process ends.
    #[test]
    fn a_finished_member_holds_its_memory_until_its_process_ends() {
        let tight = plan(Some(2), Some(8_000), &[Some(4_000); 3]);
        assert_eq!(ready_to_start(&tight, &[], &[], 0), vec![0, 1]);
        assert!(ready_to_start(&tight, &[1], &[0], 2).is_empty());
        assert!(ready_to_start(&tight, &[], &[0, 1], 2).is_empty());
        assert_eq!(ready_to_start(&tight, &[1], &[], 2), vec![2]);
        // Not even a member over the whole budget starts next to one.
        let big = plan(None, Some(1_000), &[Some(10), Some(4_000)]);
        assert!(ready_to_start(&big, &[], &[0], 1).is_empty());
        // Without a memory budget, only the slots count.
        let capped = plan(Some(1), None, &[Some(4_000); 2]);
        assert_eq!(ready_to_start(&capped, &[], &[0], 1), vec![1]);
    }

    #[test]
    fn an_undeclared_member_costs_an_even_share_of_the_budget() {
        let plan = plan(Some(4), Some(8_000), &[None, None, None, None, None]);
        assert_eq!(plan.estimates, vec![2_000; 5]);
        assert_eq!(ready_to_start(&plan, &[], &[], 0), vec![0, 1, 2, 3]);
        assert!(ready_to_start(&plan, &[0, 1, 2, 3], &[], 4).is_empty());
    }

    #[test]
    fn a_budget_without_a_cap_runs_one_member_at_a_time() {
        // Nobody declared a footprint, so the only safe reading of the budget
        // is one member at a time.
        let solo = plan(None, Some(9_000), &[None, None, None]);
        assert_eq!(solo.cap, 1);
        assert_eq!(ready_to_start(&solo, &[], &[], 0), vec![0]);
        assert!(ready_to_start(&solo, &[0], &[], 1).is_empty());
        // With declarations the budget alone still decides the cap: the
        // biggest member sets the room.
        let declared = plan(None, Some(9_000), &[Some(3_000), Some(1_000), Some(3_000)]);
        assert_eq!(declared.cap, 3);
        assert_eq!(ready_to_start(&declared, &[], &[], 0), vec![0, 1, 2]);
    }

    #[test]
    fn a_member_bigger_than_the_budget_still_starts_alone() {
        let plan = plan(Some(3), Some(1_000), &[Some(4_000), Some(10)]);
        assert_eq!(ready_to_start(&plan, &[], &[], 0), vec![0]);
        // It is over the budget on its own, so nothing joins it.
        assert!(ready_to_start(&plan, &[0], &[], 1).is_empty());
        // Once it settles the small member runs.
        assert_eq!(ready_to_start(&plan, &[], &[], 1), vec![1]);
    }
}
