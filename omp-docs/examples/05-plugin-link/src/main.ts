import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	const z = pi.zod;
	pi.registerTool({
		name: "plugin_ping",
		label: "Plugin Ping",
		description: "Returns plugin-pong with the given number",
		parameters: z.object({ n: z.number() }),
		async execute(_id, params) {
			return { content: [{ type: "text", text: `plugin-pong ${params.n}` }], details: { n: params.n } };
		},
	});
}
