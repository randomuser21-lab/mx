import { appendFileSync } from "node:fs";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

const LOG = process.env.HOOK_LOG ?? `${process.cwd()}/LOADED.log`;
const log = (line: string) => appendFileSync(LOG, `${line}\n`, "utf8");

/**
 * Hook `pre` : découvert uniquement via `<cwd>/.omp/hooks/pre/`.
 * Trace son chargement ET son passage, puis bloque le marqueur HOOKBLOCK.
 */
export default function (pi: ExtensionAPI) {
	log("factory pre/guard");

	pi.on("tool_call", async event => {
		log(`tool_call ${event.toolName}`);
		if (event.toolName !== "bash") return;
		const input: unknown = event.input;
		if (input === null || typeof input !== "object" || !("command" in input)) return;
		const command = input.command;
		if (typeof command === "string" && command.includes("HOOKBLOCK")) {
			return { block: true, reason: "blocked by .omp/hooks/pre/guard.ts" };
		}
	});
}
