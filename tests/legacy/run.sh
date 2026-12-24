#!/usr/bin/env bash
# Legacy-compatibility suite launcher.
# Nominal:    bash tests/legacy/run.sh
# CA-02 demo: bash tests/legacy/run.sh --demo-divergence
#
# A2A_PY selects the Python interpreter the suite runs under (default: the
# installed harness venv, which provides PyYAML). A2A_HARNESS_DIR locates the
# reference harness oracle. Missing prerequisites or a format divergence return
# a non-zero exit code, so this works as a pre-push validation gate.
set -u

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../.." && pwd)"

# Prefer the harness venv interpreter (ships PyYAML); fall back to python3.
A2A_PY="${A2A_PY:-$HOME/.local/share/a2a/venv/bin/python}"
if [ ! -x "$A2A_PY" ]; then
  A2A_PY="$(command -v python3 || true)"
fi
[ -n "$A2A_PY" ] || { echo "No Python interpreter available." >&2; exit 3; }

# Reference oracle and YAML support are mandatory; their absence is a hard fail.
HARNESS_DIR="${A2A_HARNESS_DIR:-$HOME/.local/share/a2a}"
if [ ! -f "$HARNESS_DIR/a2a.py" ]; then
  echo "Reference harness not found at $HARNESS_DIR/a2a.py; set A2A_HARNESS_DIR." >&2
  exit 3
fi
if ! "$A2A_PY" -c 'import yaml' >/dev/null 2>&1; then
  echo "PyYAML is required to parse the reference .a2a configuration." >&2
  exit 3
fi

cd "$REPO_ROOT"

if [ "${1:-}" = "--demo-divergence" ]; then
  echo "== CA-02 demonstration: injecting a .a2a format divergence =="
  "$A2A_PY" tests/legacy/parity.py --demo-divergence
  exit $?
fi

exec "$A2A_PY" -m unittest discover -s tests/legacy -p 'test_*.py' -v
