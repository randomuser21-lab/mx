# Surface audits

Five reviews of the command surface, run in parallel by `mx` workers at commit
`a999fb6` (one slice each). They named the redundant verbs, the misleading
messages and the untested corners the later fix waves worked from.

| Report | Slice |
|---|---|
| [`lifecycle.md`](lifecycle.md) | `init`, `install`, `restore`, `doctor`, `models`, `config`, `log`, `history`, `master`, `tui`, `back`, `help` |
| [`spawnops.md`](spawnops.md) | `worker spawn`, `spawn-team`, `restart`, `kill`, `prune`, `approve`, `deny` |
| [`observe.md`](observe.md) | `worker list`, `children`, `status`, `wait`, `capture`, `open` |
| [`talk.md`](talk.md) | `worker send`, `broadcast`, `inbox`, `messages`, `submit-result` |
| [`admin.md`](admin.md) | `objective`, `feedback`, `lock`, `orchestrator-prompt`, `orchestrator-skill` |

Every finding that was a bug is closed in `a999fb6`, `bda06b7` and later (see
`docs/archive/README.md`). What is still open from these five: the read boundary
(`children` scopes to a subtree, `list`/`find_agent` do not), the parser↔table
test (needs a dispatch dry-run seam), `mx feedback` never being advertised to
workers, and a run of behavioural tests (`log --json`, `cmd_back`).
