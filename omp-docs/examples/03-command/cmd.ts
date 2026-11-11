import { writeFileSync } from "node:fs";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

/**
 * Preuve 3 : slash commands.
 *
 * - `/mark <texte>` : effet de bord observable en mode print (le texte tapé en -p
 *   est bien dispatché au handler, mais `sendMessage` n'est pas rendu en print).
 * - `/greet <nom>` : message custom, visible en RPC via `get_messages`.
 */
export default function (pi: ExtensionAPI) {
	pi.registerCommand("mark", {
		description: "Write the raw arguments to CMD_RAN.txt (print-mode probe)",
		handler: async (args, ctx) => {
			writeFileSync(
				`${ctx.cwd}/CMD_RAN.txt`,
				`args=${args.trim()}|cwd=${ctx.cwd}|mode=${ctx.mode}|hasUI=${ctx.hasUI}\n`,
				"utf8",
			);
		},
	});

	pi.registerCommand("greet", {
		description: "Send a greeting into the conversation",
		handler: async (args, ctx) => {
			const name = args.trim() || "world";
			pi.sendMessage(
				{
					customType: "greeting",
					content: `CMD-RAN: Hello, ${name}!`,
					display: true,
					attribution: "user",
				},
				{ triggerTurn: false },
			);
			ctx.ui.notify(`Greeted ${name}`, "info");
		},
	});
}
