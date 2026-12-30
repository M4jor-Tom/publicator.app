#!/usr/bin/env bash
# The repo's checks. Exit 0 only when the branch is fit to review.
#
# The gate runs this script from the main checkout with the job's worktree as
# the working directory. Nix provides every dependency. CI additionally runs
# all-feature Rust tests and mutation testing (.github/workflows/quality.yml).
# Run all three gates even after a failure, failing with the first status.
set -euo pipefail
# A caller's Git paths would point the worktree's commands at another checkout.
# shellcheck disable=SC2046 # one variable name per line
unset $(git rev-parse --local-env-vars)

status=0
for cmd in "nix flake check -L" "nix develop -c quality" "nix develop -c native-acceptance"; do
    printf '\n=== %s ===\n' "$cmd"
    $cmd || { code=$?; echo "checks.sh: $cmd failed ($code)"; ((status)) || status=$code; }
done
exit "$status"
