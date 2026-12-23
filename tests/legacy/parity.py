"""Legacy A2A parity oracle: capture reference behaviors of the installed Python
harness and compare them against frozen golden outputs.

The live harness at A2A_HARNESS_DIR (default ~/.local/share/a2a) is the single
source of truth. Input fixtures and golden outputs are frozen in this directory.
A divergence between the live harness and a golden is a compatibility regression.
"""
from __future__ import annotations

import contextlib
import copy
import datetime
import io
import json
import os
import re
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
GOLDEN = HERE / "golden"

# Known workflow states, used to check that a sample run status is contractual.
WORKFLOW_STATES = {
    "INITIALIZING", "PLANNING", "PLAN_REVIEW", "IMPLEMENTING", "REVIEWING",
    "FIXING", "OUTLINE_UPDATING", "COMPLETED", "BLOCKED",
}

# A2A message envelope contract (protocol section 5): key -> accepted JSON types.
ENVELOPE_CONTRACT = {
    "protocol": {"string"}, "event_id": {"string"}, "type": {"string"},
    "run_id": {"string"}, "user_story": {"string"}, "from": {"string"},
    "to": {"string"}, "timestamp": {"string"}, "in_reply_to": {"string", "null"},
    "requirements_sha256": {"string"}, "plan_revision": {"number"},
    "plan_sha256": {"string"}, "iteration": {"number"}, "base_sha": {"string"},
    "commit_sha": {"string", "null"}, "artifact": {"string"}, "summary": {"string"},
}

# state.json contract (protocol section 4): key -> accepted JSON types.
STATE_CONTRACT = {
    "schema_version": {"number"}, "workflow": {"string"}, "run_id": {"string"},
    "user_story": {"string"}, "project": {"string"}, "status": {"string"},
    "previous_status": {"string", "null"}, "state_version": {"number"},
    "requirements": {"object"}, "git": {"object"}, "agents": {"object"},
    "plan": {"object"}, "code": {"object"}, "outline_auto_writeback": {"bool"},
    "pending_event_id": {"string", "null"}, "processed_event_ids": {"array"},
    "updated_at": {"string"},
}

# Correlation fields a response must echo from its request (protocol section 5).
CORRELATION_FIELDS = ("run_id", "requirements_sha256", "plan_sha256", "base_sha",
                      "commit_sha", "plan_revision", "iteration")

RUN_ID_FORM = re.compile(r"a2a-us-003-[0-9a-f]{12}")


def is_iso_utc_timestamp(value):
    """True when value is an ISO 8601 UTC timestamp in the harness's form.

    The harness emits datetime.now(timezone.utc).isoformat(), so a valid value
    parses and carries a zero UTC offset. A merely well-shaped string such as
    '2026-99-99T+' is rejected because it names no real instant.
    """
    if not isinstance(value, str) or "T" not in value:
        return False
    try:
        parsed = datetime.datetime.fromisoformat(value)
    except ValueError:
        return False
    return parsed.tzinfo is not None and parsed.utcoffset() == datetime.timedelta(0)


def harness_dir() -> Path:
    return Path(os.environ.get("A2A_HARNESS_DIR", str(Path.home() / ".local/share/a2a"))).expanduser()


def load_harness():
    """Import the installed harness modules (a2a, ticket_scheduler) read-only."""
    path = harness_dir()
    if not (path / "a2a.py").is_file():
        raise RuntimeError(f"A2A harness not found at {path}/a2a.py; set A2A_HARNESS_DIR.")
    if str(path) not in sys.path:
        sys.path.insert(0, str(path))
    import a2a
    import ticket_scheduler
    return a2a, ticket_scheduler


def reference_config():
    a2a, _ = load_harness()
    return a2a.load_config(FIXTURES / "config.reference.yaml")


def make_args(**overrides):
    """A launcher args namespace with every field the harness reads, defaulting off."""
    import types
    defaults = dict(
        tickets=False, tracker=None, tracker_project=None, assignee=None,
        max_parallel_tickets=None, implementer=None, auditor=None, auditors=None,
        arbitrator=None, review_mode=None, role_model=None, role_effort=None,
        dry_run=False, ready_timeout=180,
    )
    defaults.update(overrides)
    return types.SimpleNamespace(**defaults)


def attempt(fn):
    """Run fn and record either its value or the harness error message."""
    try:
        return {"ok": True, "value": fn()}
    except Exception as exc:  # harness raises A2AError and friends by contract
        return {"ok": False, "error": str(exc)}


def json_type(value):
    """The JSON type tag of a value; bool is distinct from number."""
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "bool"
    if isinstance(value, (int, float)):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return "other"


def same_value(left, right):
    """Equal only when the JSON types match too, so a boolean never equals 1."""
    return json_type(left) == json_type(right) and left == right


def validate_types(contract, obj):
    """Return (missing_keys, type_errors) of obj against a key -> JSON-types contract."""
    missing = [k for k in contract if k not in obj]
    type_errors = [{"key": k, "expected": sorted(contract[k]), "actual": json_type(obj[k])}
                   for k in contract if k in obj and json_type(obj[k]) not in contract[k]]
    return missing, type_errors


def correlation_report(request, response):
    """Check a response echoes its request identity (protocol section 5)."""
    report = {"in_reply_to": response.get("in_reply_to") == request.get("event_id")}
    for field in CORRELATION_FIELDS:
        report[field] = same_value(response.get(field), request.get(field))
    report["ok"] = all(report.values())
    return report


def state_binding_report(state, request):
    """Check a REVIEWING state is bound to its own pending request (protocol 3-5).

    The state must be in REVIEWING, await exactly this request, and agree with it
    on run, user story, plan revision, iteration and the applicable digests and
    SHAs, read from the nested objects and compared with their JSON type so an
    emptied, swapped or type-changed section (for example a boolean revision)
    cannot pass.
    """
    git = state.get("git") or {}
    requirements = state.get("requirements") or {}
    plan = state.get("plan") or {}
    code = state.get("code") or {}
    report = {
        "status_reviewing": state.get("status") == "REVIEWING",
        "pending_matches_request": state.get("pending_event_id") == request.get("event_id"),
        "run_id": state.get("run_id") == request.get("run_id"),
        "user_story": state.get("user_story") == request.get("user_story"),
        "requirements_sha256": same_value(requirements.get("sha256"), request.get("requirements_sha256")),
        "plan_sha256": same_value(plan.get("approved_sha256"), request.get("plan_sha256")),
        "plan_revision": same_value(plan.get("revision"), request.get("plan_revision")),
        "iteration": same_value(code.get("iteration"), request.get("iteration")),
        "base_sha": same_value(git.get("base_sha"), request.get("base_sha")),
        "submitted_sha": same_value(git.get("submitted_sha"), request.get("commit_sha")),
    }
    report["ok"] = all(report.values())
    return report


def manifest_volatile_ok(manifest):
    """Check the manifest's volatile identifiers exist and keep their historical form."""
    run_id = manifest.get("run_id")
    return {
        "run_id_ok": isinstance(run_id, str) and bool(RUN_ID_FORM.fullmatch(run_id)),
        "created_at_ok": is_iso_utc_timestamp(manifest.get("created_at")),
    }


# --- Reference-behavior scenarios (RB-01 .. RB-14) ---------------------------

def rb01_config_load():
    a2a, _ = load_harness()
    parsed = a2a.load_config(FIXTURES / "config.reference.yaml")
    # JSON is valid YAML for the harness loader; a JSON copy must parse identically.
    with tempfile.TemporaryDirectory() as tmp:
        json_path = Path(tmp) / "config.json"
        json_path.write_text(json.dumps(parsed, ensure_ascii=False), encoding="utf-8")
        parsed_json = a2a.load_config(json_path)
    return {"parsed": parsed, "yaml_json_equal": parsed == parsed_json}


def rb02_us_id():
    a2a, _ = load_harness()
    samples = ["A2A-US-003", "qsc-us-126", "GL-US-160", "APP-CORE-US-7",
               "A2A-US-003-B", "NOTANID", "US-1", "A2A-US-"]
    return {s: attempt(lambda s=s: a2a.us_id(s)) for s in samples}


def rb03_project_for():
    a2a, cfg = load_harness()[0], reference_config()
    samples = ["A2A-US-003", "GL-US-160", "QSC-US-1", "A2A-US-10-B"]
    return {s: attempt(lambda s=s: a2a.project_for(cfg, s)[0]) for s in samples}


def rb04_outline_link_ref():
    a2a, cfg = load_harness()[0], reference_config()
    site = cfg["outline"]["url"]
    samples = [
        "https://outline.example.test/doc/a2a-us-003-legacy-B8fQXcNLBC",
        "https://outline.example.test/doc/slug/",
        "http://outline.example.test/doc/slug",
        "https://evil.test/doc/slug",
        "https://outline.example.test/doc/slug#section",
        "https://outline.example.test/collections/x",
    ]
    return {s: attempt(lambda s=s: a2a.outline_link_ref(s, site)) for s in samples}


def rb05_us_from_title():
    a2a, cfg = load_harness()[0], reference_config()
    samples = ["[A2A-US-003] Legacy Compatibility", "A2A-US-003 bootstrap",
               "GL-US-160 and A2A-US-003", "No identifier here"]
    return {s: attempt(lambda s=s: a2a.us_from_title(cfg, s)) for s in samples}


def rb06_terminal_name():
    a2a = load_harness()[0]
    # A dotted single-mode name is accepted; see rb07 for the stricter multi mode.
    samples = [("a2a-us-003", "claude", ""), ("a2a-us-003", "codex", ""),
               ("a2a-us-003", "claude", "-impl"), ("a2a-us-003", "claude", "-audit"),
               ("a2a-us-003.x", "claude", ""), ("BAD NAME", "claude", "")]
    return {f"{u}|{ra}|{sfx or 'none'}": attempt(lambda u=u, ra=ra, sfx=sfx: a2a.terminal_name(u, ra, sfx))
            for (u, ra, sfx) in samples}


def _topology(mode_args, cfg_mutate=None, us="A2A-US-003"):
    a2a, cfg = load_harness()[0], reference_config()
    if cfg_mutate:
        cfg_mutate(cfg)
    mode, roles, audit_ids = a2a.review_topology(cfg, make_args(**mode_args), us)
    return {"mode": mode, "audit_ids": audit_ids, "roles": roles}


def _set_multi_template(cfg):
    cfg["herdr"]["multi_session_name_template"] = "{us_id_lower}.{role}-{agent}"


def rb07_review_topology():
    return {
        "single": attempt(lambda: _topology({})),
        # Identical engines trigger automatic -impl/-audit suffixes.
        "single_identical_engines": attempt(lambda: _topology({"implementer": "codex", "auditor": "codex"})),
        "multi": attempt(lambda: _topology({"review_mode": "multi"})),
        # Contradictory flags are refused.
        "multi_with_single_auditor_flag": attempt(lambda: _topology({"review_mode": "multi", "auditor": "codex"})),
        # Multi-mode names reject a dot even though single mode accepts one.
        "multi_dotted_name_rejected": attempt(lambda: _topology({"review_mode": "multi"}, _set_multi_template)),
    }


def rb08_agent_command():
    a2a, cfg = load_harness()[0], reference_config()
    cases = {
        "codex_base": lambda: a2a.agent_command(cfg, "codex", None),
        "codex_effort_medium": lambda: a2a.agent_command(cfg, "codex", {"engine": "codex", "reasoning_effort": "medium"}),
        "claude_model_effort": lambda: a2a.agent_command(cfg, "claude", {"engine": "claude", "model": "claude-x", "reasoning_effort": "low"}),
    }
    return {name: attempt(lambda fn=fn: list(fn())) for name, fn in cases.items()}


def rb09_path_for_run():
    a2a, cfg = load_harness()[0], reference_config()
    return {"path": str(a2a.path_for_run(cfg, "a2a-app", "A2A-US-003"))}


def rb10_preflight_context():
    a2a, cfg = load_harness()[0], reference_config()
    project = cfg["projects"]["a2a-app"]
    document = json.loads((FIXTURES / "document.reference.json").read_text(encoding="utf-8"))
    args = make_args(dry_run=True)
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        a2a.start(cfg, Path("/ref/a2a/config.yaml"), args, "A2A-US-003", "a2a-app", project, document)
    text = buf.getvalue().rsplit("\nDry run:", 1)[0]
    return json.loads(text)


def _stub_completed(argv, stdout=""):
    import subprocess
    return subprocess.CompletedProcess(argv, 0, stdout, "")


def rb13_manifest_persisted():
    """Drive the real harness write path for launcher.json with Git/Herdr stubbed."""
    a2a, _ = load_harness()
    import shutil
    base = reference_config()
    document = json.loads((FIXTURES / "document.reference.json").read_text(encoding="utf-8"))
    project = base["projects"]["a2a-app"]

    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        a2a_root = tmp / "a2a"
        wf_root = tmp / "workflows"
        (wf_root / "implementation-review").mkdir(parents=True)
        for name in ("workflow.yaml", "implementer.md", "auditor.md", "protocol.md"):
            (wf_root / "implementation-review" / name).write_text("", encoding="utf-8")
        cfg = copy.deepcopy(base)
        cfg["workspace"]["a2a"] = str(a2a_root)
        cfg["workspace"]["workflows"] = str(wf_root)

        def fake_run_process(argv, timeout=45):
            if "rev-parse" in argv and "--show-toplevel" in argv:
                return _stub_completed(argv, str(Path(argv[2]).resolve()) + "\n")
            if len(argv) >= 2 and argv[1] == "ls":
                return _stub_completed(argv, json.dumps({"terminals": []}))
            return _stub_completed(argv, "")

        saved = {"run_process": a2a.run_process, "launch": a2a.launch,
                 "readiness": a2a.readiness, "await_herdr_idle": a2a.await_herdr_idle,
                 "which": shutil.which}
        try:
            a2a.run_process = fake_run_process
            a2a.launch = lambda *a, **k: None
            a2a.readiness = lambda *a, **k: None
            a2a.await_herdr_idle = lambda *a, **k: None
            shutil.which = lambda name: "/usr/bin/" + str(name)
            args = make_args(dry_run=False)
            with contextlib.redirect_stdout(io.StringIO()):
                a2a.start(cfg, Path("/ref/a2a/config.yaml"), args, "A2A-US-003", "a2a-app", project, document)
        finally:
            a2a.run_process = saved["run_process"]
            a2a.launch = saved["launch"]
            a2a.readiness = saved["readiness"]
            a2a.await_herdr_idle = saved["await_herdr_idle"]
            shutil.which = saved["which"]

        manifest_path = Path(cfg["workspace"]["a2a"]).resolve() / "a2a-app" / "A2A-US-003" / "launcher.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        perms = oct(manifest_path.stat().st_mode & 0o777)

    volatile = manifest_volatile_ok(manifest)
    # Normalize machine-specific paths; keep every field, type and identity link.
    s = json.dumps(manifest, ensure_ascii=False)
    s = s.replace(str(a2a_root.resolve()), "<A2A_ROOT>").replace(str(wf_root.resolve()), "<WF_ROOT>")
    manifest = json.loads(s)
    # Normalize a volatile id only when present and well-formed, so a dropped or
    # malformed id stays visible as a divergence instead of being recreated.
    if volatile["run_id_ok"]:
        manifest["run_id"] = "<RUN_ID>"
    if volatile["created_at_ok"]:
        manifest["created_at"] = "<TS>"
    return {"manifest": manifest, "manifest_perms": perms, "volatile_fields": volatile}


def _ticket(tid, depends=(), conditions=()):
    return {"id": tid, "title": "t", "result": "r", "references": ["L1"],
            "criteria": ["c"], "verification": "v",
            "depends_on": list(depends), "conditions": list(conditions)}


def rb11_ticket_graph():
    _, ts = load_harness()
    ref = json.loads((FIXTURES / "ticket_plan.reference.json").read_text(encoding="utf-8"))
    divergent = json.loads((FIXTURES / "ticket_plan.divergent.json").read_text(encoding="utf-8"))

    def valid():
        by_id, waves = ts.validate_graph(ref)
        return {"ticket_ids": sorted(by_id), "waves": waves}

    cycle = {"tickets": [_ticket("T01", depends=["T02"]), _ticket("T02", depends=["T01"])]}
    missing = {"tickets": [_ticket("T01", depends=["T09"]), _ticket("T02")]}
    sequential = {"tickets": [_ticket("T01"), _ticket("T02", depends=["T01"])]}
    duplicate = {"tickets": [_ticket("T01"), _ticket("T01")]}
    return {
        "valid": attempt(valid),
        "bad_id_format": attempt(lambda: ts.validate_graph(divergent)),
        "cycle": attempt(lambda: ts.validate_graph(cycle)),
        "missing_dependency": attempt(lambda: ts.validate_graph(missing)),
        "strictly_sequential": attempt(lambda: ts.validate_graph(sequential)),
        "duplicate_ticket": attempt(lambda: ts.validate_graph(duplicate)),
    }


def _events():
    lines = (FIXTURES / "run_sample" / "events.jsonl").read_text(encoding="utf-8").splitlines()
    return [json.loads(line) for line in lines]


def rb12_envelope_schema():
    events = _events()
    per_event = {}
    present = True
    types_ok = True
    for role, env in (("request", events[0]), ("response", events[1])):
        missing, type_errors = validate_types(ENVELOPE_CONTRACT, env)
        per_event[role] = {"missing": missing, "type_errors": type_errors}
        present = present and not missing
        types_ok = types_ok and not type_errors
    return {"required_keys": sorted(ENVELOPE_CONTRACT), "present": present,
            "types_ok": types_ok, "events": per_event}


def rb14_run_outputs():
    state = json.loads((FIXTURES / "run_sample" / "state.json").read_text(encoding="utf-8"))
    events = _events()
    request, response = events[0], events[1]
    missing, type_errors = validate_types(STATE_CONTRACT, state)
    correlation = correlation_report(request, response)
    binding = state_binding_report(state, request)
    return {
        "state_keys_present": not missing, "state_missing": missing,
        "state_types_ok": not type_errors, "state_type_errors": type_errors,
        "status_in_machine": state.get("status") in WORKFLOW_STATES,
        "request_type": request.get("type"), "response_type": response.get("type"),
        "correlation": correlation, "correlation_ok": correlation["ok"],
        "state_binding": binding, "state_binding_ok": binding["ok"],
    }


SCENARIOS = {
    "rb01_config_load": rb01_config_load,
    "rb02_us_id": rb02_us_id,
    "rb03_project_for": rb03_project_for,
    "rb04_outline_link_ref": rb04_outline_link_ref,
    "rb05_us_from_title": rb05_us_from_title,
    "rb06_terminal_name": rb06_terminal_name,
    "rb07_review_topology": rb07_review_topology,
    "rb08_agent_command": rb08_agent_command,
    "rb09_path_for_run": rb09_path_for_run,
    "rb10_preflight_context": rb10_preflight_context,
    "rb11_ticket_graph": rb11_ticket_graph,
    "rb12_envelope_schema": rb12_envelope_schema,
    "rb13_manifest_persisted": rb13_manifest_persisted,
    "rb14_run_outputs": rb14_run_outputs,
}


# --- Comparison, assertion and divergence injection --------------------------

def compare_contract(expected, actual, path=""):
    """Return divergences between a golden value and an observed value.

    JSON types are compared before values, so a boolean never equals a number.
    """
    here = path or "<root>"
    type_expected, type_actual = json_type(expected), json_type(actual)
    if type_expected != type_actual:
        return [{"path": here, "expected": f"<{type_expected}>", "actual": f"<{type_actual}>"}]
    if type_expected == "object":
        diffs = []
        for key in sorted(set(expected) | set(actual)):
            child = f"{path}.{key}" if path else str(key)
            if key not in expected:
                diffs.append({"path": child, "expected": "<absent>", "actual": actual[key]})
            elif key not in actual:
                diffs.append({"path": child, "expected": expected[key], "actual": "<absent>"})
            else:
                diffs.extend(compare_contract(expected[key], actual[key], child))
        return diffs
    if type_expected == "array":
        diffs = []
        if len(expected) != len(actual):
            diffs.append({"path": here, "expected": f"len={len(expected)}", "actual": f"len={len(actual)}"})
        for index in range(min(len(expected), len(actual))):
            diffs.extend(compare_contract(expected[index], actual[index], f"{path}[{index}]"))
        return diffs
    if expected != actual:
        return [{"path": here, "expected": expected, "actual": actual}]
    return []


def load_golden(name):
    return json.loads((GOLDEN / f"{name}.json").read_text(encoding="utf-8"))


def assert_matches_golden(name, observed=None):
    """Raise AssertionError naming every divergent field when observed != golden."""
    expected = load_golden(name)
    if observed is None:
        observed = SCENARIOS[name]()
    diffs = compare_contract(expected, observed)
    if diffs:
        lines = [f"  {d['path']}: expected={d['expected']!r} actual={d['actual']!r}" for d in diffs]
        raise AssertionError(f"Parity divergence in '{name}':\n" + "\n".join(lines))
    return True


def inject_divergence(observed):
    """Apply one representative .a2a format divergence to a captured manifest."""
    mutated = copy.deepcopy(observed)
    manifest = mutated["manifest"]
    manifest["review_mode"] = "multi"             # changed field value
    manifest.pop("outline_auto_writeback", None)  # removed field
    return mutated


def _generate():
    GOLDEN.mkdir(exist_ok=True)
    for name, fn in SCENARIOS.items():
        value = fn()
        (GOLDEN / f"{name}.json").write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"wrote golden/{name}.json")


def _demo_divergence():
    name = "rb13_manifest_persisted"
    observed = SCENARIOS[name]()
    mutated = inject_divergence(observed)
    try:
        assert_matches_golden(name, mutated)
    except AssertionError as exc:
        print("CA-02: .a2a format divergence detected; parity check is RED.")
        print(exc)
        return 1
    print("CA-02 FAILURE: the injected divergence was not detected by the parity check.")
    return 2


def main(argv):
    if "--generate" in argv:
        _generate()
        return 0
    if "--demo-divergence" in argv:
        return _demo_divergence()
    print("usage: parity.py [--generate | --demo-divergence]", file=sys.stderr)
    return 64


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
