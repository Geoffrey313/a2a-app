"""Legacy A2A parity oracle: capture reference behaviors of the installed Python
harness and compare them against frozen golden outputs.

The live harness at A2A_HARNESS_DIR (default ~/.local/share/a2a) is the single
source of truth. Input fixtures and golden outputs are frozen in this directory.
A divergence between the live harness and a golden is a compatibility regression.
"""
from __future__ import annotations

import contextlib
import copy
import io
import json
import os
import re
import sys
import tempfile
import types
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / "fixtures"
GOLDEN = HERE / "golden"

# Known workflow states, used to check that a sample run status is contractual.
WORKFLOW_STATES = {
    "INITIALIZING", "PLANNING", "PLAN_REVIEW", "IMPLEMENTING", "REVIEWING",
    "FIXING", "OUTLINE_UPDATING", "COMPLETED", "BLOCKED",
}

# A2A message envelope contract (protocol section 5): key -> accepted types.
ENVELOPE_CONTRACT = {
    "protocol": (str,), "event_id": (str,), "type": (str,), "run_id": (str,),
    "user_story": (str,), "from": (str,), "to": (str, type(None)),
    "timestamp": (str,), "in_reply_to": (str, type(None)),
    "requirements_sha256": (str,), "plan_revision": (int,), "plan_sha256": (str,),
    "iteration": (int,), "base_sha": (str,), "commit_sha": (str, type(None)),
    "artifact": (str,), "summary": (str,),
}

# state.json required keys (protocol section 4).
STATE_KEYS = (
    "schema_version", "workflow", "run_id", "user_story", "project", "status",
    "previous_status", "state_version", "requirements", "git", "agents", "plan",
    "code", "outline_auto_writeback", "pending_event_id", "processed_event_ids",
    "updated_at",
)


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
    samples = [("a2a-us-003", "claude", ""), ("a2a-us-003", "codex", ""),
               ("a2a-us-003", "claude", "-impl"), ("a2a-us-003", "claude", "-audit"),
               ("BAD NAME", "claude", "")]
    return {f"{u}|{ra}|{sfx or 'none'}": attempt(lambda u=u, ra=ra, sfx=sfx: a2a.terminal_name(u, ra, sfx))
            for (u, ra, sfx) in samples}


def _topology(mode_args, us="A2A-US-003"):
    a2a, cfg = load_harness()[0], reference_config()
    mode, roles, audit_ids = a2a.review_topology(cfg, make_args(**mode_args), us)
    return {"mode": mode, "audit_ids": audit_ids, "roles": roles}


def rb07_review_topology():
    return {"single": attempt(lambda: _topology({})),
            "multi": attempt(lambda: _topology({"review_mode": "multi"}))}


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

    # Normalize volatile values; keep every field, type and identity link.
    s = json.dumps(manifest, ensure_ascii=False)
    s = s.replace(str(a2a_root.resolve()), "<A2A_ROOT>").replace(str(wf_root.resolve()), "<WF_ROOT>")
    manifest = json.loads(s)
    manifest["run_id"] = "<RUN_ID>"
    manifest["created_at"] = "<TS>"
    return {"manifest": manifest, "manifest_perms": perms}


def rb11_ticket_graph():
    _, ts = load_harness()
    ref = json.loads((FIXTURES / "ticket_plan.reference.json").read_text(encoding="utf-8"))
    divergent = json.loads((FIXTURES / "ticket_plan.divergent.json").read_text(encoding="utf-8"))

    def valid():
        by_id, waves = ts.validate_graph(ref)
        return {"ticket_ids": sorted(by_id), "waves": waves}

    cycle = {"tickets": [
        {"id": "T01", "title": "a", "result": "r", "references": ["L1"], "criteria": ["c"],
         "verification": "v", "depends_on": ["T02"], "conditions": []},
        {"id": "T02", "title": "b", "result": "r", "references": ["L1"], "criteria": ["c"],
         "verification": "v", "depends_on": ["T01"], "conditions": []}]}
    missing = {"tickets": [
        {"id": "T01", "title": "a", "result": "r", "references": ["L1"], "criteria": ["c"],
         "verification": "v", "depends_on": ["T09"], "conditions": []},
        {"id": "T02", "title": "b", "result": "r", "references": ["L1"], "criteria": ["c"],
         "verification": "v", "depends_on": [], "conditions": []}]}
    sequential = {"tickets": [
        {"id": "T01", "title": "a", "result": "r", "references": ["L1"], "criteria": ["c"],
         "verification": "v", "depends_on": [], "conditions": []},
        {"id": "T02", "title": "b", "result": "r", "references": ["L1"], "criteria": ["c"],
         "verification": "v", "depends_on": ["T01"], "conditions": []}]}
    return {
        "valid": attempt(valid),
        "bad_id_format": attempt(lambda: ts.validate_graph(divergent)),
        "cycle": attempt(lambda: ts.validate_graph(cycle)),
        "missing_dependency": attempt(lambda: ts.validate_graph(missing)),
        "strictly_sequential": attempt(lambda: ts.validate_graph(sequential)),
    }


def rb12_envelope_schema():
    events = (FIXTURES / "run_sample" / "events.jsonl").read_text(encoding="utf-8").splitlines()
    envelope = json.loads(events[0])
    missing = [k for k in ENVELOPE_CONTRACT if k not in envelope]
    type_errors = [k for k, types_ in ENVELOPE_CONTRACT.items()
                   if k in envelope and not isinstance(envelope[k], types_)]
    return {"required_keys": sorted(ENVELOPE_CONTRACT),
            "present": not missing, "missing": missing,
            "types_ok": not type_errors, "type_errors": sorted(type_errors)}


def rb14_run_outputs():
    sample = FIXTURES / "run_sample"
    state = json.loads((sample / "state.json").read_text(encoding="utf-8"))
    events = [json.loads(line) for line in (sample / "events.jsonl").read_text(encoding="utf-8").splitlines()]
    state_missing = [k for k in STATE_KEYS if k not in state]
    request, response = events[0], events[1]
    correlation_ok = (response.get("in_reply_to") == request.get("event_id")
                      and response.get("run_id") == request.get("run_id")
                      and response.get("commit_sha") == request.get("commit_sha"))
    return {"state_keys_present": not state_missing, "state_missing": state_missing,
            "status_in_machine": state.get("status") in WORKFLOW_STATES,
            "request_type": request.get("type"), "response_type": response.get("type"),
            "correlation_ok": correlation_ok}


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
    """Return a list of divergences between a golden value and an observed value."""
    diffs = []
    if isinstance(expected, dict) and isinstance(actual, dict):
        for key in sorted(set(expected) | set(actual)):
            child = f"{path}.{key}" if path else str(key)
            if key not in expected:
                diffs.append({"path": child, "expected": "<absent>", "actual": actual[key]})
            elif key not in actual:
                diffs.append({"path": child, "expected": expected[key], "actual": "<absent>"})
            else:
                diffs.extend(compare_contract(expected[key], actual[key], child))
    elif isinstance(expected, list) and isinstance(actual, list):
        if len(expected) != len(actual):
            diffs.append({"path": path or "<root>", "expected": f"len={len(expected)}", "actual": f"len={len(actual)}"})
        for index in range(min(len(expected), len(actual))):
            diffs.extend(compare_contract(expected[index], actual[index], f"{path}[{index}]"))
    elif expected != actual:
        diffs.append({"path": path or "<root>", "expected": expected, "actual": actual})
    return diffs


def load_golden(name):
    return json.loads((GOLDEN / f"{name}.json").read_text(encoding="utf-8"))


def assert_matches_golden(name, observed=None):
    """Raise AssertionError naming every divergent field when observed != golden."""
    expected = load_golden(name)
    if observed is None:
        observed = SCENARIOS[name]()
    diffs = compare_contract(expected, observed)
    if diffs:
        lines = [f"  {d['path']}: attendu={d['expected']!r} obtenu={d['actual']!r}" for d in diffs]
        raise AssertionError(f"Divergence de parite .a2a dans '{name}':\n" + "\n".join(lines))
    return True


def inject_divergence(observed):
    """Apply one representative .a2a format divergence to a captured manifest."""
    mutated = copy.deepcopy(observed)
    manifest = mutated["manifest"]
    manifest["review_mode"] = "multi"          # changed field value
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
        print("CA-02: divergence de format .a2a detectee, test de parite ROUGE.")
        print(exc)
        return 1
    print("CA-02 ECHEC: divergence introduite non detectee par le test de parite.")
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
