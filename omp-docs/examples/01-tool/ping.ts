import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

/**
 * Preuve 1 : un outil enregistré par une extension, appelé par le modèle.
 *
 *   omp -p --no-extensions --no-skills --tools demo_ping \
 *     -e ./examples/01-tool/ping.ts \
 *     "Call demo_ping with n=7 and reply with exactly its output."
 */
export default function (pi: ExtensionAPI) {
	pi.registerTool({
		name: "demo_ping",
		label: "Demo Ping",
		description: "Returns pong with the given number",
		parameters: pi.zod.object({ n: pi.zod.number().describe("Number to echo") }),
		approval: "read",
		loadMode: "essential",
		async execute(_toolCallId, params) {
			return {
				content: [{ type: "text", text: `pong ${params.n}` }],
				details: { n: params.n },
			};
		},
	});
}
