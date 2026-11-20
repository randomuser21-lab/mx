/**
 * Native Pi extension: expose mx workers as MCP tools for this session.
 *
 * mx loads this file with `pi -e <path>` and sets MX_PROJECT, MX_AGENT and
 * MX_PARENT in the worker environment. Registering the server here, rather
 * than relying only on the shared `.pi/mcp.json`, keeps `--self` and
 * `--parent` exact even when Pi runs from a subdirectory of the project or
 * when the project has not been trusted yet.
 *
 * Pi merges this registration with the project `mcp.json`; a project entry
 * named `mx` takes precedence, which is fine because that entry also inherits
 * MX_AGENT/MX_PARENT from the stdio transport.
 */

// mx rewrites the placeholder with the absolute path of the binary when it
// installs the extension. MX_BIN still wins, so a worker launched by mx uses
// the binary that spawned it.
const MX_BIN = "__MX_BIN__";

const TOOL_TIMEOUT_SEC = 130;

export default function mxPiExtension(pi) {
  const root = process.env.MX_PROJECT || process.cwd();
  const configured = process.env.MX_BIN;
  const command = configured || (MX_BIN === "__MX_BIN__" ? "mx" : MX_BIN);

  const args = ["mcp", "--root", root];
  const self = process.env.MX_AGENT;
  const parent = process.env.MX_PARENT;
  if (self) args.push("--self", self);
  if (parent) args.push("--parent", parent);

  pi.registerMcpServer("mx", {
    command,
    args,
    cwd: root,
    // Small, frequently used tool set: declare the tools directly instead of
    // making the model discover them through codemode or tool_search.
    exposure: "direct",
    // Outlive the longest server-side wait_workers request (120 s).
    timeout: TOOL_TIMEOUT_SEC,
    description:
      "mx workers: spawn, wait for, list, read, message and update persistent " +
      "tmux sessions that run their own coding harness; report_feedback saves " +
      "a problem report to the machine and is always available",
  });
}
