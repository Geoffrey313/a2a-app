# Legacy compatibility suite

Golden tests that replay reference behaviors of the installed A2A Python harness
(the oracle) and detect any `.a2a` format regression. The future Rust core must
keep these contracts (see `COMPATIBILITY.md`).

## Layout

- `reference_behaviors.json`: inventory RB-01..RB-14 (the frozen parity reference).
- `parity.py`: imports the live harness, runs each scenario, compares against goldens.
- `support.py`: shared test support (the per-test execution bound).
- `test_parity.py`: CA-01, every behavior matches its golden on the current harness.
- `test_divergence.py`: CA-02, an introduced divergence fails the parity check.
- `fixtures/`: frozen inputs (reference config, resolved document, ticket graphs, a sample run).
- `golden/`: frozen expected outputs, one per scenario.
- `COMPATIBILITY.md`: the compatibility contracts.
- `run.sh`: launcher used locally and in CI.

## Requirements

- The reference harness at `A2A_HARNESS_DIR` (default `~/.local/share/a2a`),
  providing `a2a.py` and `ticket_scheduler.py`.
- `PyYAML`. The default interpreter is the harness venv, which ships it; override
  with `A2A_PY`.

Missing prerequisites exit non-zero (3) with an actionable message; they are
never reported as a pass.

## Commands

Nominal suite (CA-01), expected green:

    timeout --signal=TERM --kill-after=15s 20m bash tests/legacy/run.sh

CA-02 demonstration, expected non-zero from the parity failure, naming the field:

    timeout --signal=TERM --kill-after=15s 60s bash tests/legacy/run.sh --demo-divergence

`A2A_PY` selects the Python interpreter that `run.sh` invokes; it is not used to
execute the shell script itself.

## Recorded evidence (current harness, A2A v2.4.1)

- Nominal: `Ran 25 tests ... OK`, exit 0.
- Divergence demo: parity red, exit 1, naming `manifest.review_mode` and
  `manifest.outline_auto_writeback`.
- Prerequisite guard (harness absent): exit 3 with an actionable message.

## Regenerating goldens

Only after a confirmed, intended change to the harness contracts, re-baseline:

    "$A2A_PY" tests/legacy/parity.py --generate

Review the diff before committing; an unexpected change is the regression CA-02
is meant to surface.

## CI

`.github/workflows/legacy-compat.yml` runs `bash tests/legacy/run.sh` on a
self-hosted runner that has the reference harness and PyYAML. GitHub-hosted
runners do not carry the harness oracle. Final wiring into the A2A-US-001 CI
pipeline is pending that story (the job is provided and reconciled on merge).
