# A2A legacy compatibility contracts

These contracts freeze the observable behavior of the A2A Python harness v2.4.1
(`a2a.py`, `ticket_scheduler.py`) so the future Rust core demonstrates parity
without a silent `.a2a` format regression. The live harness is the single source
of truth (the oracle); the golden files under `golden/` are the frozen expected
outputs. A divergence between the live harness and a golden is a compatibility
regression (see `test_parity.py` and `test_divergence.py`).

References: Backend sections 9, 10 and 13; Topologie section 7. The harness is
kept as the compatibility reference during the migration (decision D2).

## Historical fields observed (binding on the Rust core)

The following are produced or consumed by the current harness and are frozen as
the parity reference.

### 1. `.a2a` configuration

- Loader accepts JSON or YAML (`a2a.load_config`); JSON is parsed as valid YAML.
  The top level must be a mapping (RB-01).
- Resolution order: workspace defaults, then project, then workflow/role defaults,
  then explicit run overrides; an incompatible override is refused with detail.
- Credentials are referenced (`credentials_file`, `token_env`), never inlined.

### 2. Identity and resolution

- US identifiers match `([A-Z][A-Z0-9-]*)-US-...` and are upper-cased (RB-02).
- A project is resolved from its `us_prefix`; an unknown prefix yields a
  diagnostic listing the registered prefixes and creates nothing (RB-03).
- An Outline document link is reduced to its slug; non-HTTPS, foreign host and
  anchored links are refused; the supplied URL is never fetched (RB-04).
- A document title must carry exactly one recognized US id, else resolution is
  ambiguous and refused (RB-05).

### 3. Sessions and launch topology

- Herdr terminal names are validated per mode; the two rules differ and the Rust
  core must keep both:
  - Single / historical names (`a2a.terminal_name`) match
    `[a-z0-9][a-z0-9_.-]{0,31}`; the dot is accepted (RB-06, case `a2a-us-003.x`).
  - Multi-mode names built by `review_topology` match the stricter
    `[a-z0-9][a-z0-9_-]{0,31}`; a dot is refused (RB-07, case
    `multi_dotted_name_rejected`).
- Single mode keeps the historical names `<us>-<engine>`, with `-impl`/`-audit`
  suffixes only when both engines are identical (RB-07, case
  `single_identical_engines`). Multi mode uses `{us_id_lower}-{role}-{agent}` for
  every role. A single-mode `--auditor` flag combined with multi mode is refused
  (RB-07, case `multi_with_single_auditor_flag`).
- A model or reasoning-effort override never inherits another engine's value;
  codex effort is carried as `-c model_reasoning_effort=...`, claude as
  `--effort`; existing options are replaced, not duplicated (RB-08).

### 4. Run directory layout and artifacts

- Runs live at `<a2a_root>/<project>/<us_id>/` (RB-09); ticket runs add a
  `tickets/<ticket_id>/` subtree.
- Artifacts: `requirements.md`/`requirements.json`, `launcher.json`, `state.json`,
  `events.jsonl`, `plan.md`, `audits/` by revision, and completion records.

### 5. Launcher manifest (`launcher.json`)

- Preflight (dry-run) prints the context with `schema_version`, `user_story`,
  `project`, `outline`, `repository`, `base_branch`, `run_directory`, `agents`,
  `review_mode`, `agent_roles`, `outline_auto_writeback`, `workflow_directory`,
  `config_file`, `decomposition`; no `run_id` or `created_at` yet (RB-10).
- The persisted manifest additionally carries `run_id`, `created_at`,
  `launcher_status` and `ready_agents`, is written atomically (temp file then
  replace) and is private (`0o600`) (RB-13). `run_id` has the form
  `<us-id-lowercased>-<12 hex>` (here `a2a-us-003-<12 hex>`, derived from the US
  id) and `created_at` must parse as an ISO 8601 UTC instant
  (the harness emits `datetime.now(timezone.utc).isoformat()`); parity checks both
  before normalizing them, so a dropped or malformed value (for example
  `2026-99-99T+`) stays a divergence rather than being recreated.

### 6. Workflow state and messages

- `state.json` required keys and their JSON types, plus the state machine
  (INITIALIZING, PLANNING, PLAN_REVIEW, IMPLEMENTING, REVIEWING, FIXING,
  OUTLINE_UPDATING, COMPLETED, BLOCKED) (RB-14). A boolean is distinct from a
  number, so `state_version` must be a number and `outline_auto_writeback` a
  boolean, never interchangeable.
- A2A envelope keys and types on every message (`protocol`, `event_id`, `type`,
  `run_id`, `user_story`, `from`, `to`, `timestamp`, `in_reply_to`,
  `requirements_sha256`, `plan_revision`, `plan_sha256`, `iteration`, `base_sha`,
  `commit_sha`, `artifact`, `summary`) (RB-12). A response correlates with its
  request: `in_reply_to` equals the request `event_id`, and `run_id`,
  `requirements_sha256`, `plan_sha256`, `base_sha`, `commit_sha`, `plan_revision`
  and `iteration` are echoed unchanged (RB-14).
- A `REVIEWING` state is bound to its own pending request: `pending_event_id`
  names that request, and `run_id`, `user_story`, the plan revision and digest,
  the iteration, the base SHA and the submitted SHA read from the state's nested
  objects all agree with it, so a state carrying another review's values is a
  divergence (RB-14).

### 7. Ticket graph

- `tickets/plan.json` ticket ids match `T[0-9]{2,}`, conditions `[DE][0-9]{2,}`;
  the graph must be acyclic, free of missing/self dependencies, and expose a
  parallel wave (a strictly sequential plan is refused). Validation returns the
  topological waves (RB-11).

## Proposed design targets (not historical; not binding here)

Backend proposes, and the Rust core will add, a private `/api/v1` HTTP/SSE API,
the `a2ad` daemon, an optional derivable SQLite index, and provider adapters.
These are design targets, not behaviors of the current harness; they are out of
scope for the parity reference and are listed here only to keep the boundary
explicit.

## Running the suite

See `README.md`. Nominal run must be green on the current harness (CA-01); the
divergence demonstration must turn the parity check red and name the offending
field (CA-02).
