#!/usr/bin/env bash
# After-edit hook of every harness: formats the Rust file it is given as `cargo fmt` does, which is
# what `quality` checks. Nothing else has a format check, so every other file is left alone.
set -euo pipefail
[ -n "${1-}" ] || exit 0
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
file=$(realpath -m -- "$1")
[[ $file == "$root"/*.rs && -f $file ]] || exit 0
# rustfmt on a single file does not read the edition from Cargo.toml.
edition=$(sed -n 's/^edition *= *"\([0-9]*\)".*/\1/p' "$root/Cargo.toml" | head -1)
# The dev shell's rustfmt, from the flake's own nixpkgs: `nix develop` re-evaluates the whole flake
# on a dirty tree, which takes longer than the hook's timeout.
exec nix shell --inputs-from "$root" nixpkgs#rustfmt --command rustfmt --edition "$edition" "$file"
