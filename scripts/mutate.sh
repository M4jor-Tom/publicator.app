#!/usr/bin/env bash
# Mutation testing. `diff` mutates changed Rust, `full` mutates the whole code base.
# Fails under THRESHOLD (percent of mutants killed) and prints each surviving mutant as `survivor file:line`.
set -euo pipefail

mode="${1:-diff}"
threshold="${THRESHOLD:-80}"
out=reports/mutation
mkdir -p "$out"

# Branch runs can cancel each other, so always test the whole branch. On master
# origin/master already points to HEAD: use the previous tip, or the PR base on PRs.
base=""
branch=${BASE:-main}
if [ "$mode" = diff ]; then
	if [[ ${GITHUB_REF:-} == "refs/heads/$branch" || ${GITHUB_EVENT_NAME:-} == pull_request ]]; then
		base=$(git rev-parse --verify --quiet --end-of-options "$MUTATION_BASE^{commit}" || true)
	elif git rev-parse --verify --quiet HEAD^ >/dev/null; then
		base=$(git merge-base "origin/$branch" HEAD 2>/dev/null || git merge-base "$branch" HEAD 2>/dev/null || true)
	fi
fi
[ -n "$base" ] || echo "mutation: full run"

gate() { # <killed> <total>
	if [ "$2" -eq 0 ]; then
		echo "mutation: nothing to mutate"
		exit 0
	fi
	score=$(($1 * 100 / $2))
	echo "mutation score: $score% ($1/$2 mutants killed, threshold $threshold%)"
	if [ "$score" -lt "$threshold" ]; then
		echo "mutation: below the threshold, kill the survivors listed above with tests" >&2
		exit 1
	fi
}

# shellcheck shell=bash disable=SC2154
outcomes="$out/mutants.out/outcomes.json"
args=(--output "$out")
if [ -n "$base" ]; then
	diff_file="$out/in.diff"
	# cargo-mutants reads a/ and b/ prefixes only; a user's diff.mnemonicPrefix or diff.noprefix would change them.
	prefixes=(--src-prefix=a/ --dst-prefix=b/)
	git diff "${prefixes[@]}" "$base" -- '*.rs' >"$diff_file"
	git ls-files --others --exclude-standard -- '*.rs' | while IFS= read -r f; do
		git diff "${prefixes[@]}" --no-index -- /dev/null "$f" >>"$diff_file" || true
	done
	[ -s "$diff_file" ] || gate 0 0
	args+=(--in-diff "$diff_file")
fi
# A stale report must not be read as this run's result.
[ ! -f "$outcomes" ] || : >"$outcomes"
rc=0
cargo mutants "${args[@]}" >"$out/cargo-mutants.log" 2>&1 || rc=$?
# 2 and 3 mean missed mutants and timeouts: the gate below decides. Anything else is a broken run.
case "$rc" in 0 | 2 | 3) ;; *)
	tail -n 30 "$out/cargo-mutants.log" >&2
	exit 1
	;;
esac
[ -s "$outcomes" ] || gate 0 0
sed 's/^/survivor /' "$out/mutants.out/missed.txt"
gate "$(jq '.caught' "$outcomes")" "$(jq '.caught + .missed' "$outcomes")"
