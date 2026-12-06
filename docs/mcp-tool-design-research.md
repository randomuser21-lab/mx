# MCP Tool Design — Recommendations (2026)

> Research, December 2026. Sources: MCP specification **2026-07-28** (current) +
> **2025-06-18** (introduced structured output / annotations) + Anthropic's
> "Writing effective tools for agents" (11 Sep 2025). Target: mx's 12 served
> tools (11 gated + `report_feedback`; snake_case, text + `isError`).

## Verdict

mx is already conformant on the essentials (snake_case names, `isError` for
business errors, `-32602` for malformed requests). Priority gains: **(1)**
behaviour annotations, **(2)** a `description` on every parameter + `enum` /
`default` + `outputSchema` / `structuredContent`, **(3)** actionable errors,
**(4)** bounded and signalled truncation.

## 1. Names

- **Do** snake_case verb+object, 1–128 chars, `[A-Za-z0-9_.-]`, no spaces,
  unique per server. [spec §Tool Names](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **Do** namespace by resource/service across multiple servers (`asana_search`).
  [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **Don't** mix camelCase/snake_case. Prefix vs suffix = measure on your evals.
- **mx**: do not rename (contract pinned in `tests/`).

## 2. Descriptions

- **Do** describe "as to a new hire": spell out jargon, formats, relations.
  Precise descriptions = measured SOTA gains.
  [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **Do** keep descriptions/specs self-consistent (all loaded into context).
- **Don't** be vague/ambiguous; no normative length limit → aim dense+complete.
- **mx**: the description must say *when* to use it, not just *what* it does.

## 3. Input schema

- **Do** JSON Schema 2020-12; name unambiguously (`user_id` not `user`).
  [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **Do** a `description` per property, `enum` for closed sets, explicit
  `default`, examples.
- **Do** a tool with no params → `{"type":"object","additionalProperties":false}`.
  [spec](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **Do** keep `required` minimal.
- **mx**: `enum` on `set_worker_status.status` (`spawn_worker.harness` stays open: custom `[harnesses.*]` are valid).

## 4. Result

- **Do** `outputSchema` + `structuredContent` (JSON) **in addition** to the
  serialized text (retro-compatible).
  [spec §Structured/Output Schema](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **Do** a strong signal: avoid raw UUID/`mime_type`, prefer `name`/readable
  labels. [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **Do** `enum response_format: concise|detailed` (concise ≈ ⅓ fewer tokens).
- **Do** `resource_link` to point at big content instead of inlining it.
- **mx**: `list_workers`/`list_models`/`spawn_team` → `outputSchema` +
 structured; `read_worker` keep text + `{lines, truncated}`.

## 5. Count / consolidation

- **Do** few targeted tools > 1:1 wrappers; consolidate frequent chains
  (`get_customer_context`).
  [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **Don't** `list_*` that returns everything → targeted `search_*`.
- **mx**: 12 served tools is sober; do not merge the `message_*` (distinct scopes).

## 6. Annotations (hints, **defaults**)

| Hint | Meaning | Default |
|---|---|---|
| `readOnlyHint` | does not modify the environment | `false` |
| `destructiveHint` | destructive updates (if `readOnly==false`) | `true` |
| `idempotentHint` | repeated calls = no extra effect (if `readOnly==false`) | `false` |
| `openWorldHint` | open external world | `true` |

- **Do** always set them; **never** rely on them for security (hints are not
  trustworthy). [schema](https://modelcontextprotocol.io/specification/2026-07-28/schema)
- **mx**: `readOnlyHint:true`+`openWorldHint:false` on
  `list_workers`/`read_worker`/`wait_workers` (`list_models` is `openWorldHint:true`,
  it may run a network `models_command`); `destructiveHint:true` on
  `spawn_*`/`message_*`/`set_worker_status`; `idempotentHint:true` on
  `set_worker_status`.

## 7. Security

- **Do (server MUST)** validate inputs, access control, rate-limit, sanitize
  outputs. [spec §Security](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **Do** least privilege per scope (minimal + incremental elevation, no
  wildcard).
  [security_best_practices](https://modelcontextprotocol.io/specification/2026-07-28/basic/security_best_practices)
- **Do** state handles = opaque UUIDv4 bound to the principal
  (`<user_id>:<handle>`), never an authentication.
- **mx**: `mx_tools` = per-tool gating; keep `name`/`task` validation.

## 8. Errors

- **Do** 2 channels: protocol `-32602` (not fixable by the model) vs
  `isError:true` (fixable).
  [spec §Error Handling](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- **Do** **actionable** messages (what to fix, expected value), no opaque
  code/traceback.
  [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **mx**: already conformant; verify `spawn_worker`/`set_worker_status` messages.

## 9. Pagination / truncation

- **Do** pagination + range + filter + truncation, sane defaults (Claude Code =
  25k tokens).
  [Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents)
- **Do** `tools/list` paginated by cursor; signal truncation.
- **mx**: `read_worker` (80 lines) bounded; `list_*` → filter/cursor +
 `truncated` indicator.

## 10. New 2025→2026

`outputSchema`/`structuredContent`, annotations (hints), `resource_link`,
elicitation/`InputRequiredResult` (`resultType:"input_required"`),
statelessness (explicit handle), deterministic tool order (prompt cache),
`x-mcp-header` (no secrets).
[spec tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)

## Sources

- [Understanding MCP servers](https://modelcontextprotocol.io/docs/learn/server-concepts) (official)
- [Tools spec 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools) / [2025-06-18](https://modelcontextprotocol.io/specification/2025-06-18/server/tools) (official)
- [Schema Reference (ToolAnnotations)](https://modelcontextprotocol.io/specification/2026-07-28/schema) (official)
- [Security Best Practices](https://modelcontextprotocol.io/specification/2026-07-28/basic/security_best_practices) (official)
- [Writing effective tools for agents — Anthropic](https://www.anthropic.com/engineering/writing-tools-for-agents) (11 Sep 2025, official)

## Not verified

- Prefix vs suffix namespacing: no universal rule (measure on your evals).
- No normative length limit for `description`.

## Applied to mx

- **Annotations** added to all 12 tools (`readOnlyHint`, `destructiveHint`,
  `idempotentHint`, `openWorldHint`), pinned by
  `mcp::tests::every_tool_carries_behaviour_annotations`.
- **`additionalProperties:false`** on every input schema (including
  `spawn_team.workers[]` items).
- **Per-property `description`, `enum`, `default`, `examples`, and bounds**
  (`maxLength`/`minLength`) on the high-friction params.
- **`outputSchema` + `structuredContent`** on the JSON data tools
  (`list_workers`, `list_models`, `spawn_team`) and on `read_worker`
  (`{name, harness, status, task, truncated, lines, channel, cursor}`); the text block stays for
  old clients.
- **`response_format: concise|detailed`** on `read_worker` (20 vs 80 lines).
- **Bounded responses**: `list_workers` caps at `limit` (default 200) and
  reports `count`/`truncated`; `read_worker` signals the 80/20-line cap.
- **Actionable errors**: an unknown worker points at `list_workers`.
- Deferred (speculative for 12 tools): `tools/list` cursor pagination.