import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

/**
 * Preuve 2 : hook de blocage. `tool_call` peut refuser une commande avant exécution.
 *
 *   omp -p --no-extensions --no-skills --tools bash \
 *     -e ./examples/02-hook-block/block.ts \
 *     "Run exactly this bash command: echo BLOCKME && echo SHOULD-NOT-PRINT"
 */
export default function (pi: ExtensionAPI) {
	pi.on("tool_call", async event => {
		if (event.toolName !== "bash") return;
		const input: unknown = event.input;
		if (input === null || typeof input !== "object" || !("command" in input)) return;
		const command = input.command;
		if (typeof command === "string" && command.includes("BLOCKME")) {
			return { block: true, reason: "blocked by block.ts policy (BLOCKME marker)" };
		}
	});
}
