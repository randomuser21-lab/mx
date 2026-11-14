// mx-extension-schema: e75b869a8ef0693f
/**
 * Native OMP extension: exposes mx workers as first-class tools.
 *
 * Load with: omp -e /path/to/tools/mx-omp.ts
 * Scheduled: a `start` beside it, or `omp -e mx-omp` after installation.
 */
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

// mx rewrites the placeholder below with the absolute path of the binary when
// installing the extension, so it works even when mx is not on PATH.
const MX_BIN = "__MX_BIN__";
// mx may also rewrite the worker name below when it installs one extension per
// worker. The sentinel means "not installed for a specific worker".
const MX_WORKER = "__MX_WORKER__";
// mx replaces the quoted literal below with the canonical rule from
// src/mcpconfig.rs, so the tool description a model reads while deciding
// between a worker and a built-in subagent cannot drift from the brief. A copy
// loaded straight from tools/ keeps the sentinel and omits the sentence rather
// than printing it.
const MX_CAPABILITY_RULE = "A subagent is your harness's own helper: the harness runs it for a task and hands you the result. Use one for exploration, search, mechanical edits and fan-out. A worker is an isolated tmux session with its own harness, context window and terminal: it keeps running after your turn, mx tracks it and the user can watch or steer it in the dashboard, and `--harness` can run a different harness. Use one when the work must outlive this turn, when the user should watch or steer it, or when it needs its own context window.";
const capabilityRule =
  MX_CAPABILITY_RULE === "__MX_CAPABILITY_RULE__" ? "" : MX_CAPABILITY_RULE;

function mxBinary(): string {
  const fromEnv = process.env.MX_BIN;
  if (fromEnv) return fromEnv;
  return MX_BIN === "__MX_BIN__" ? "mx" : MX_BIN;
}

function workerName(): string {
  const fromEnv = process.env.MX_AGENT || process.env.MX_WORKER;
  if (fromEnv && fromEnv.trim()) return fromEnv.trim();
  return MX_WORKER === "__MX_WORKER__" ? "" : MX_WORKER;
}

async function runMx(
  args: string[],
  cwd: string,
  signal: AbortSignal | undefined,
): Promise<{ code: number; output: string; stderr: string }> {
  let proc: ReturnType<typeof Bun.spawn>;
  try {
    proc = Bun.spawn([mxBinary(), ...args], {
      cwd,
      stdout: "pipe",
      stderr: "pipe",
      signal,
    });
  } catch (e: any) {
    // Without this, a moved or uninstalled mx surfaces as an uncaught
    // exception and every mx tool appears broken.
    return {
      code: 127,
      output:
        `cannot run mx (${mxBinary()}): ${e?.message ?? e}\n` +
        "set MX_BIN to the mx binary, or reinstall the extension",
      stderr: "",
    };
  }
  const [stdout, stderr] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);
  const code = await proc.exited;
  // stderr is diagnostics, not payload: `mx worker list --json` writes a
  // valid array to stdout and a Prime roster warning to stderr, and merging
  // them made the JSON unparseable for message_children.
  const output = code === 0 ? stdout.trim() : `${stdout}${stderr}`.trim();
  return { code, output, stderr: stderr.trim() };
}

export default function mxExtension(pi: ExtensionAPI) {
  const z = pi.zod;

  // No global registration guard: omp already dedupes by realpath, and
  // factories are deliberately re-run for each child session. A global flag
  // would silently hide every mx tool from sub-agents.
  const project = process.env.MX_PROJECT;
  const worker = workerName();
  const base = project || process.cwd();
  const rootArgs = (root?: string) => ["--root", root || base];

  // `MX_TOOLS` carries the worker's policy. Registering a tool the policy
  // forbids would leak it into the model's tool list even though mx would
  // refuse the call, so the extension filters at registration time.
  const policySpec = process.env.MX_TOOLS;
  const allowed = (policySpec ?? "")
    .split(",")
    .map(name => name.trim())
    .filter(Boolean);
  // Unset means a standalone install with no mx policy. `none` is an explicit
  // empty allowlist and must register nothing; an empty value is also treated
  // as deny-all now that worker.rs serializes an empty policy as `none`.
  const unrestricted = policySpec === undefined || allowed.includes("all");
  // `navigate` is a CLI verb, not a tool, and `set_worker_status:self` is the
  // same registration narrowed to the caller: mirror `policy.rs`, which stores
  // the plain tool name and enforces the scope server-side.
  const allowedTools = new Set(allowed.filter(name => name !== "navigate"));
  if (allowed.includes("set_worker_status:self")) allowedTools.add("set_worker_status");
  // What this session can really call: `navigate` and `set_worker_status:self`
  // are policy names, not registrations, so the prompt must be built from what
  // `registerTool` actually accepted.
  const registered: string[] = [];
  const registerTool = (tool: Parameters<ExtensionAPI["registerTool"]>[0]) => {
    if (!unrestricted && !allowedTools.has(tool.name)) return;
    registered.push(tool.name);
    pi.registerTool(tool);
  };

  registerTool({
    name: "spawn_worker",
    label: "Spawn mx worker",
    description: capabilityRule
      ? `Start an mx worker. ${capabilityRule}`
      : // No injected rule (a copy loaded straight from tools/). State the
        // structural rule itself: the help pages list flags, they do not
        // answer when a worker beats a built-in subagent.
        "Start an mx worker: an isolated tmux session with its own harness and " +
        "context window that keeps running after your turn; use one when the " +
        "work must outlive this turn or the user should watch or steer it. " +
        "`mx worker spawn --help` lists the spawn options.",
    parameters: z.object({
      name: z.string().describe("Short unique name, for example auth-review"),
      harness: z
        // mx defines the harnesses; a fixed enum here rejected valid
        // configured aliases and the built-in Prime harness outright.
        .string()
        .optional()
        .describe("Harness to run in the worker (defaults to general.default_harness)"),
      task: z.string().describe("Self-contained work for the worker"),
      directory: z.string().optional().describe("Working directory"),
      sandbox: z
        .string()
        .optional()
        .describe(
          "Run inside this [sandboxes.NAME] profile from .multiplexeur/config.toml, " +
            "or none to disable the default",
        ),
      mx_tools: z
        .string()
        .optional()
        .describe(
          "Which mx tools the worker may call: all, parent-only, none, or a comma-separated " +
            "list. A child can only narrow its parent policy.",
        ),
    }),
    // `policy: "allow"` keeps the tool usable in a headless worker even with
    // tools.approvalMode: always-ask. The tier stays exec so the tool is still
    // classified as a mutation, but mx itself is the trusted dispatcher here.
    approval: { tier: "exec", policy: "allow" },
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const args = [
        ...rootArgs(),
        "worker",
        "spawn",
        "--name",
        params.name,
        "--task",
        params.task,
      ];
      // Let mx apply general.default_harness when the caller omits it, so
      // OMP and Codex behave identically.
      if (params.harness) args.push("--harness", params.harness);
      if (params.directory) args.push("--dir", params.directory);
      if (params.sandbox) args.push("--sandbox", params.sandbox);
      if (params.mx_tools) args.push("--mx-tools", params.mx_tools);
      const result = await runMx(args, ctx.cwd || base, signal);
      return {
        content: [
          {
            type: "text",
            text:
              result.output ||
              (result.code === 0 ? "worker started" : `mx exited with ${result.code}`),
          },
        ],
        isError: result.code !== 0,
      };
    },
  });

  registerTool({
    name: "list_workers",
    label: "List mx workers",
    description: "List mx workers with status, harness and parent, as JSON.",
    parameters: z.object({}),
    approval: "read",
    loadMode: "essential",
    async execute(_id, _params, signal, _onUpdate, ctx) {
      const result = await runMx(
        [...rootArgs(), "worker", "list", "--json"],
        ctx.cwd || base,
        signal,
      );
      return {
        content: [{ type: "text", text: result.output }],
        isError: result.code !== 0,
      };
    },
  });

  registerTool({
    name: "read_worker",
    label: "Read mx worker",
    description: "Read the current terminal output of an mx worker.",
    parameters: z.object({ name: z.string().describe("Worker name") }),
    approval: "read",
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const result = await runMx(
        [...rootArgs(), "worker", "capture", params.name],
        ctx.cwd || base,
        signal,
      );
      return {
        content: [{ type: "text", text: result.output }],
        isError: result.code !== 0,
      };
    },
  });

  registerTool({
    name: "message_worker",
    label: "Message mx worker",
    description: "Send a message to a running mx worker session.",
    parameters: z.object({
      name: z.string().describe("Worker name"),
      message: z.string().describe("Text to send"),
    }),
    approval: { tier: "exec", policy: "allow" },
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const result = await runMx(
        [...rootArgs(), "worker", "send", params.name, params.message],
        ctx.cwd || base,
        signal,
      );
      return {
        content: [{ type: "text", text: result.output || "sent" }],
        isError: result.code !== 0,
      };
    },
  });

  registerTool({
    name: "message_parent",
    label: "Message parent worker",
    description:
      "Send a message to the worker that spawned this session. Use it to " +
      "report progress or ask a question.",
    parameters: z.object({ message: z.string() }),
    approval: { tier: "exec", policy: "allow" },
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const parent = (process.env.MX_PARENT || "").trim();
      if (!parent) {
        return {
          content: [{ type: "text", text: "this worker has no parent" }],
          isError: true,
        };
      }
      const r = await runMx(
        [...rootArgs(), "worker", "send", parent, params.message],
        ctx.cwd || base,
        signal,
      );
      return {
        content: [{ type: "text", text: r.output || "sent" }],
        isError: r.code !== 0,
      };
    },
  });

  registerTool({
    name: "message_children",
    label: "Message child workers",
    description: "Send one message to all direct child workers of this session.",
    parameters: z.object({ message: z.string() }),
    approval: { tier: "exec", policy: "allow" },
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const children = await runMx(
        [...rootArgs(), "worker", "children", "--json"],
        ctx.cwd || base,
        signal,
      );
      // The CLI prints a bare array and the MCP tool wraps it in
      // `{workers: [...]}`; accept both instead of silently seeing none.
      type Row = { name: string; parent?: string };
      let rows: Row[] = [];
      try {
        const raw = JSON.parse(children.output);
        rows = Array.isArray(raw) ? (raw as Row[]) : ((raw.workers ?? []) as Row[]);
      } catch {
        return {
          content: [{ type: "text", text: children.output || "cannot list workers" }],
          isError: true,
        };
      }
      const me = workerName();
      if (!me) {
        return {
          content: [
            {
              type: "text",
              text:
                "this session has no mx worker name (MX_AGENT and MX_WORKER are unset); " +
                "start it through mx worker spawn, or install the extension for this worker",
            },
          ],
          isError: true,
        };
      }
      const kids = rows.filter(w => w.parent === me).map(w => w.name);
      if (kids.length === 0) {
        return { content: [{ type: "text", text: "no children" }] };
      }
      const results = [];
      let delivered = 0;
      for (const name of kids) {
        const r = await runMx(
          [...rootArgs(), "worker", "send", name, params.message],
          ctx.cwd || base,
          signal,
        );
        if (r.code === 0) delivered += 1;
        results.push(`${name}:${r.code === 0 ? "ok" : "fail"}`);
      }
      // A child whose session died makes send fail. Reporting a successful
      // tool result in that case hides that nothing was delivered.
      return {
        content: [{ type: "text", text: results.join(", ") }],
        isError: delivered === 0,
      };
    },
  });

  registerTool({
    name: "wait_workers",
    label: "Wait for mx workers",
    description:
      "Wait for workers to finish, server-side, up to timeout_seconds. " +
      "Use this instead of calling list_workers in a loop.",
    parameters: z.object({
      names: z.array(z.string()).optional(),
      timeout_seconds: z.number().int().min(1).max(120).optional(),
    }),
    approval: "read",
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const args = [...rootArgs(), "worker", "wait"];
      if (params.timeout_seconds !== undefined) {
        args.push("--timeout", String(params.timeout_seconds));
      }
      if (params.names?.length) args.push(...params.names);
      const r = await runMx(args, ctx.cwd || base, signal);
      return {
        content: [{ type: "text", text: r.output || "done" }],
        isError: r.code !== 0,
      };
    },
  });

  registerTool({
    name: "set_worker_status",
    label: "Set mx worker status",
    description:
      "Set a worker status: running, waiting, done, error, paused or killed.",
    parameters: z.object({
      name: z.string(),
      status: z.enum(["running", "waiting", "done", "error", "paused", "killed"]),
    }),
    approval: { tier: "write", policy: "allow" },
    loadMode: "essential",
    async execute(_id, params, signal, _onUpdate, ctx) {
      const result = await runMx(
        [...rootArgs(), "worker", "status", params.name, params.status],
        ctx.cwd || base,
        signal,
      );
      return {
        content: [{ type: "text", text: result.output || "updated" }],
        isError: result.code !== 0,
      };
    },
  });

  // Inject the mx capability into the system prompt itself, so the model knows
  // about these tools even when the project has no AGENTS.md or CLAUDE.md.
  //
  // The rule ("when is a worker better than a built-in subagent") is not
  // repeated here: mx's brief already states it in full, and in a standalone
  // session the project context file written by `mx install` does. Writing a
  // third copy in TypeScript is what let the wording drift apart. What only
  // this extension knows is the *effective* tool subset, because a restricted
  // worker registers fewer tools than the brief's inventory names.
  pi.on("before_agent_start", async event => {
    const identity = worker ? ` This session is mx worker ${worker}.` : "";
    const names = registered.join(", ") || "none";
    const brief = (process.env.MX_BRIEF || "").trim();
    const note = brief
      ? `Your registered mx tools in this session: ${names}.${identity}`
      : // No brief and no project context: stay short, but still state the
        // structural rule. The help pages list flags, they do not answer when
        // a worker beats a built-in subagent.
        `You have the mx worker tools: ${names}. A worker is a separate tmux ` +
        `session with its own harness and context window that keeps running ` +
        `after this turn; use one when the work must outlive the turn or the ` +
        `user should watch or steer it.${identity}`;
    return {
      systemPrompt: brief
        ? [...event.systemPrompt, note, brief]
        : [...event.systemPrompt, note],
    };
  });
}
