import { appendFileSync } from "node:fs";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

const LOG = process.env.HOOK_LOG ?? `${process.cwd()}/LOADED.log`;

/** Contre-exemple : ce fichier n'est JAMAIS découvert (pas de pre/ ni post/). */
export default function (pi: ExtensionAPI) {
	appendFileSync(LOG, "factory ROOT-guard\n", "utf8");
	pi.on("tool_call", async () => ({ block: true, reason: "root-guard would block" }));
}
