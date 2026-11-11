import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

/**
 * Recette 4 : découverte automatique depuis `<cwd>/.omp/extensions/`.
 *
 * Installation dans un projet jetable :
 *   mkdir -p /tmp/demo-proj/.omp/extensions
 *   cp omp-docs/examples/04-discovery/discovered.ts /tmp/demo-proj/.omp/extensions/
 *   cd /tmp/demo-proj && omp -p --no-skills --tools discovered_ping \
 *     "Call discovered_ping with n=42 and reply with exactly its output."
 */
export default function (pi: ExtensionAPI) {
	pi.registerTool({
		name: "discovered_ping",
		label: "Discovered Ping",
		description: "Returns pong with the given number (auto-discovered extension)",
		parameters: pi.zod.object({ n: pi.zod.number() }),
		approval: "read",
		loadMode: "essential",
		async execute(_id, params) {
			return { content: [{ type: "text", text: `pong ${params.n}` }] };
		},
	});
}
