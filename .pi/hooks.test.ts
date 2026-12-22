// pi's adapter runs the shared formatter after a write or an edit, and turns a failed end-of-turn
// check into one continuation per run. The formatter itself is tested through Claude Code's hook.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { accessSync, constants, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";
import adapter from "./extensions/hooks.ts";

const root = join(import.meta.dirname, "..");

// The adapter's handlers, registered on a pi whose exec is the given one.
function wired(exec: (command: string, args: string[]) => Promise<object>) {
	const handlers: Record<string, (event: object, ctx: object) => unknown> = {};
	adapter({ on: (name: string, handler: never) => (handlers[name] = handler), exec } as never);
	return (name: string, event: object) => handlers[name](event, { cwd: "/work" });
}

test("a write or an edit formats the file it names", async () => {
	const calls: string[][] = [];
	const emit = wired(async (command, args) => {
		calls.push([command, ...args]);
		return { code: 0, stderr: "" };
	});
	await emit("tool_result", { toolName: "bash", input: { command: "ls" }, isError: false });
	await emit("tool_result", { toolName: "write", input: { path: "src/lib.rs" }, isError: true });
	assert.deepEqual(calls, []);
	await emit("tool_result", { toolName: "write", input: { path: "src/lib.rs" }, isError: false });
	await emit("tool_result", { toolName: "edit", input: { path: "/abs/store.rs" }, isError: false });
	assert.deepEqual(calls, [
		[calls[0][0], "/work/src/lib.rs"],
		[calls[0][0], "/abs/store.rs"],
	]);
	accessSync(calls[0][0], constants.X_OK);
});

test("a failed end-of-turn check sends the agent back once per run", async () => {
	const calls: string[] = [];
	let code = 0;
	const emit = wired(async (command) => {
		calls.push(command);
		return { code, stderr: "clippy failed: boom\n" };
	});
	const earlier = { type: "custom", customType: "earlier" };
	const settle = (outcome = "completed") => emit("agent_before_settle", { entries: [earlier], outcome });
	const failure = { type: "custom_message", customType: "stop-check", content: "clippy failed: boom\n", display: true };
	const sentBack = { entries: [earlier, failure], continue: true };

	assert.equal(await settle("error"), undefined);
	assert.equal(calls.length, 0);
	assert.equal(await settle(), undefined);
	code = 2;
	assert.deepEqual(await settle(), sentBack);
	assert.equal(await settle(), undefined);
	assert.equal(calls.length, 2);
	await emit("agent_settled", {});
	assert.deepEqual(await settle(), sentBack);
	accessSync(calls[0], constants.X_OK);
});

const run = promisify(execFile);

test("a file of another kind or outside the checkout never reaches nix", async (t) => {
	// In the checkout's ignored build directory, with a `nix` that fails.
	mkdirSync(join(root, "target"), { recursive: true });
	const dir = mkdtempSync(join(root, "target/hooks-"));
	t.after(() => rmSync(dir, { recursive: true }));
	writeFileSync(join(dir, "nix"), "#!/bin/sh\nexit 97\n", { mode: 0o755 });
	const env = { ...process.env, PATH: `${dir}:${process.env.PATH}` };
	const emit = wired((command, args) => run(command, args, { env }));
	const outside = mkdtempSync(join(tmpdir(), "hooks-"));
	t.after(() => rmSync(outside, { recursive: true }));
	writeFileSync(join(outside, "ugly.rs"), "fn  f( ) {}\n");
	writeFileSync(join(dir, "notes.md"), "notes\n");
	await emit("tool_result", { toolName: "write", input: { path: join(dir, "notes.md") }, isError: false });
	await emit("tool_result", { toolName: "write", input: { path: join(outside, "ugly.rs") }, isError: false });
});
