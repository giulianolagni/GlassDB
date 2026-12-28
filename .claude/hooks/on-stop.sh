#!/usr/bin/env bash
# Stop hook: in cloud sessions, Claude cannot finish while scripts/check.sh fails.
# Exit code 2 sends stderr back to Claude and keeps it working.

[ "$CLAUDE_CODE_REMOTE" = "true" ] || exit 0
cd "$CLAUDE_PROJECT_DIR" || exit 2

if bash scripts/check.sh > /tmp/check.log 2>&1 < /dev/null; then rm -f /tmp/check.tries; exit 0; fi

# After three failures in a row, let Claude stop instead of looping forever.
tries=$(($(cat /tmp/check.tries 2> /dev/null || echo 0) + 1))
echo "$tries" > /tmp/check.tries
if [ "$tries" -gt 3 ]; then
  echo "Checks still fail after 3 tries; stopping anyway. See /tmp/check.log" >&2
  exit 0
fi

tail -n 80 /tmp/check.log | tail -c 8000 >&2
echo "Checks failed" >&2
exit 2
