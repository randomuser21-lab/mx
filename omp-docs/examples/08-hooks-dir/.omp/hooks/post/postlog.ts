import { appendFileSync } from "node:fs";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

const LOG = process.env.HOOK_LOG ?? `${process.cwd()}/LOADED.log`;

/** Hook `post` : reçoit `tool_result`, jamais `tool_call`. */
export default function (pi: ExtensionAPI) {
	appendFileSync(LOG, "factory post/postlog\n", "utf8");
	pi.on("tool_result", async event => {
		appendFileSync(LOG, `tool_result ${event.toolName}\n`, "utf8");
	});
}
