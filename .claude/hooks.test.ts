// Claude Code's settings, run from an unrelated directory: a Rust edit is formatted, and the
// end-of-turn check they name runs once per state of the Rust files and hands a failure back.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";

const root = realpathSync(join(import.meta.dirname, ".."));
const { hooks } = JSON.parse(readFileSync(join(root, ".claude/settings.json"), "utf-8"));

function sh(script: string, dir: string, input = "", env: object = {}) {
	return spawnSync("sh", ["-c", script], {
		env: { ...process.env, CLAUDE_PROJECT_DIR: dir, ...env },
		cwd: tmpdir(),
		input,
		encoding: "utf-8",
	});
}

test("the after-edit hook formats a Rust edit", (t) => {
	mkdirSync(join(root, "target"), { recursive: true });
	const dir = mkdtempSync(join(root, "target/hooks-"));
	t.after(() => rmSync(dir, { recursive: true }));
	const file = join(dir, "ugly.rs");
	writeFileSync(file, "fn  f( ) {}\n");
	sh(hooks.PostToolUse[0].hooks[0].command, root, JSON.stringify({ tool_input: { file_path: file } }));
	assert.equal(readFileSync(file, "utf-8"), "fn f() {}\n");
});

test("the instructions and the recorded answers match the settings", () => {
	assert.equal(realpathSync(join(root, "CLAUDE.md")), join(root, "AGENTS.md"));
	const answers = JSON.parse(readFileSync(join(root, ".claude/bootstrap.json"), "utf-8"));
	assert.equal(Boolean(hooks.Stop), answers.stop_hook);
});

test("the end-of-turn check runs once per state of a Rust change", (t) => {
	// A checkout holding only the hook, and beside it a `nix` that records its calls and fails.
	const tmp = mkdtempSync(join(tmpdir(), "stop-check-"));
	t.after(() => rmSync(tmp, { recursive: true }));
	const dir = join(tmp, "checkout");
	for (const path of [".harnesses/hooks/stop-check.sh", ".claude/hooks/stop-check.sh"]) {
		mkdirSync(dirname(join(dir, path)), { recursive: true });
		cpSync(join(root, path), join(dir, path), { verbatimSymlinks: true });
	}
	writeFileSync(join(tmp, "nix"), '#!/bin/sh\necho "$*" >> "$CALLS"\necho boom >&2\nexit "${RESULT:-1}"\n', {
		mode: 0o755,
	});
	const calls = join(tmp, "calls");
	const env = { PATH: `${tmp}:${process.env.PATH}`, CALLS: calls };
	const git = (...args: string[]) => assert.equal(spawnSync("git", args, { cwd: dir }).status, 0);
	git("init", "-q");
	git("add", ".");
	git("-c", "user.name=Hook Test", "-c", "user.email=hook@example.invalid", "-c", "commit.gpgsign=false",
		"-c", "core.hooksPath=/dev/null", "commit", "-qm", "hook");
	const stop = (input = "{}", extra = {}) => sh(hooks.Stop[0].hooks[0].command, dir, input, { ...env, ...extra });
	const called = () => readFileSync(calls, "utf-8").trim().split("\n").length;

	writeFileSync(join(dir, "notes.md"), "prose\n");
	assert.equal(stop().status, 0);
	writeFileSync(join(dir, "a.rs"), "fn a() {}\n");
	const failed = stop();
	assert.equal(failed.status, 2);
	assert.match(failed.stderr, /boom/);
	assert.equal(readFileSync(calls, "utf-8"), "develop --no-update-lock-file . --command quality lint\n");
	assert.equal(stop().status, 0, "the same state was checked twice");
	writeFileSync(join(dir, "a.rs"), "fn b() {}\n");
	assert.equal(stop('{"stop_hook_active":true}').status, 0);
	assert.equal(called(), 1);
	assert.equal(stop("{}", { RESULT: "0" }).status, 0);
	assert.equal(called(), 2);
});
