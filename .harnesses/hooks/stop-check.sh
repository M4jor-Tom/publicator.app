#!/usr/bin/env bash
# End-of-turn hook of every harness: runs `quality lint` (format check and Clippy) once per state of
# the Rust and Cargo files. Exit 2 hands the failure back to the agent.
[ "$(jq -r '.stop_hook_active // false' 2>/dev/null)" = true ] && exit 0
cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)" || exit 0
# Only these files can change the result: a turn that left them as committed is let through.
inputs=('*.rs' '*.toml' '*.lock')
[ -n "$(git status --porcelain -- "${inputs[@]}")" ] || exit 0
stamp="$(git rev-parse --git-dir)/bootstrap-stop-check"
state=$({
	git diff HEAD -- "${inputs[@]}"
	git ls-files --others --exclude-standard -z -- "${inputs[@]}" | xargs -0r git hash-object --
} | git hash-object --stdin)
[ "$state" != "$(cat "$stamp" 2>/dev/null)" ] || exit 0
echo "$state" >"$stamp"
log=$(nix develop --no-update-lock-file . --command quality lint 2>&1 </dev/null) && exit 0
printf '%s\n' "quality lint failed:" "$log" | tail -n 50 >&2
exit 2
