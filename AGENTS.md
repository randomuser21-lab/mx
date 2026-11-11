<!-- mx:begin -->
## mx workers

This project uses `mx` to run workers: isolated tmux sessions, each with its own
harness. The native tools are `spawn_worker`, `list_workers`, `read_worker`,
`message_worker`, `message_parent`, `message_children` and `set_worker_status`.

- Use `spawn_worker` for parallel work that should keep running in its own
  session. Your built-in subagents still work and remain appropriate for quick
  in-process tasks.
- Use `list_workers` and `read_worker` to follow them.
- Each worker records its parent, so the dashboard shows the tree.
- If the tools are unavailable, use the CLI: `mx worker spawn --name NAME --task "..."`.
<!-- mx:end -->











































