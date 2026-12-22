#!/usr/bin/env bash
# PostToolUse(Edit|Write|NotebookEdit): hands the edited file to the format hook every harness
# shares. Silent, never blocks.
f=$(jq -r '.tool_input.file_path // empty' 2>/dev/null)
"$(dirname "$0")/../../.harnesses/hooks/format.sh" "$f" >/dev/null 2>&1
exit 0
