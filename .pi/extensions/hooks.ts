// pi's wiring of the hooks every harness shares: the formatter after a write or an edit, and the
// end-of-turn check before the agent settles.
import { join, resolve } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const shared = join(import.meta.dirname, "../../.harnesses/hooks");

export default function hooks(pi: ExtensionAPI): void {
	pi.on("tool_result", async (event, ctx) => {
		if (event.isError || (event.toolName !== "write" && event.toolName !== "edit")) return;
		const file = resolve(ctx.cwd, String(event.input.path));
		await pi.exec(join(shared, "format.sh"), [file], { signal: ctx.signal, timeout: 10_000 });
	});

	// One send-back per run: after answering a failed check the agent may stop.
	let sentBack = false;
	pi.on("agent_settled", () => {
		sentBack = false;
	});
	pi.on("agent_before_settle", async (event, ctx) => {
		if (sentBack || event.outcome !== "completed") return;
		const check = join(shared, "stop-check.sh");
		const { code, stderr } = await pi.exec(check, [], { signal: ctx.signal, timeout: 120_000 });
		if (code !== 2) return;
		sentBack = true;
		const failure = { type: "custom_message" as const, customType: "stop-check", content: stderr, display: true };
		return { entries: [...event.entries, failure], continue: true };
	});
}
