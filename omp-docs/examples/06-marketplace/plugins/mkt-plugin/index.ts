import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
export default function (pi: ExtensionAPI) {
	pi.registerTool({
		name: "mkt_ping", label: "Marketplace Ping", description: "Returns marketplace-pong with the number",
		parameters: pi.zod.object({ n: pi.zod.number() }),
		async execute(_id, p) { return { content: [{ type: "text", text: `marketplace-pong ${p.n}` }], details: {} }; },
	});
}
