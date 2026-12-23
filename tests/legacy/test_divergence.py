"""CA-02: an introduced `.a2a` format regression must be caught, not pass silently.

These tests assert that detection works, so they stay green in the nominal
suite. The runnable red demonstration (a real parity failure with a non-zero
exit) is `bash tests/legacy/run.sh --demo-divergence`.
"""
import copy
import json
import unittest

import parity
from support import BoundedTestCase

DEMO_SCENARIO = "rb13_manifest_persisted"


class ComparatorTest(BoundedTestCase):
    def test_boolean_is_not_equal_to_number(self):
        # Python treats True == 1 and False == 0; the comparator must not.
        self.assertTrue(parity.compare_contract(True, 1))
        self.assertTrue(parity.compare_contract(False, 0))

    def test_type_change_and_removal_are_reported(self):
        golden = parity.load_golden(DEMO_SCENARIO)
        paths = {d["path"] for d in parity.compare_contract(golden, parity.inject_divergence(golden))}
        self.assertIn("manifest.review_mode", paths)
        self.assertIn("manifest.outline_auto_writeback", paths)

    def test_injected_divergence_fails_parity_assertion(self):
        mutated = parity.inject_divergence(parity.SCENARIOS[DEMO_SCENARIO]())
        with self.assertRaises(AssertionError) as ctx:
            parity.assert_matches_golden(DEMO_SCENARIO, mutated)
        message = str(ctx.exception)
        self.assertIn(DEMO_SCENARIO, message)
        self.assertIn("review_mode", message)


class SchemaGuardTest(BoundedTestCase):
    """Negative fixtures: the type and correlation contracts must reject them."""

    def _sample_events(self):
        lines = (parity.FIXTURES / "run_sample" / "events.jsonl").read_text(encoding="utf-8").splitlines()
        return [json.loads(line) for line in lines]

    def test_boolean_timestamp_in_response_is_a_type_error(self):
        response = copy.deepcopy(self._sample_events()[1])
        response["timestamp"] = True
        _, type_errors = parity.validate_types(parity.ENVELOPE_CONTRACT, response)
        self.assertIn("timestamp", [e["key"] for e in type_errors])

    def test_malformed_state_fields_are_type_errors(self):
        state = json.loads((parity.FIXTURES / "run_sample" / "state.json").read_text(encoding="utf-8"))
        state["run_id"] = []
        state["code"] = None
        state["state_version"] = "7"
        _, type_errors = parity.validate_types(parity.STATE_CONTRACT, state)
        keys = {e["key"] for e in type_errors}
        self.assertEqual({"run_id", "code", "state_version"}, keys & {"run_id", "code", "state_version"})

    def test_divergent_snapshot_or_link_breaks_correlation(self):
        request, response = (copy.deepcopy(e) for e in self._sample_events())
        response["requirements_sha256"] = "0" * 64
        response["in_reply_to"] = "wrong"
        report = parity.correlation_report(request, response)
        self.assertFalse(report["ok"])
        self.assertFalse(report["requirements_sha256"])
        self.assertFalse(report["in_reply_to"])

    def test_response_revision_or_iteration_mismatch_breaks_correlation(self):
        request, response = (copy.deepcopy(e) for e in self._sample_events())
        response["plan_revision"] = 2  # request is revision 1
        response["iteration"] = 99     # request is iteration 1
        report = parity.correlation_report(request, response)
        self.assertFalse(report["ok"])
        self.assertFalse(report["plan_revision"])
        self.assertFalse(report["iteration"])

    def test_state_bound_to_a_foreign_request_is_rejected(self):
        state = json.loads((parity.FIXTURES / "run_sample" / "state.json").read_text(encoding="utf-8"))
        request = self._sample_events()[0]
        self.assertTrue(parity.state_binding_report(state, request)["ok"])

        foreign_pending = copy.deepcopy(state)
        foreign_pending["pending_event_id"] = "different-event"
        self.assertFalse(parity.state_binding_report(foreign_pending, request)["ok"])

        emptied = copy.deepcopy(state)
        emptied["run_id"] = "other-run"
        emptied["git"] = {}
        emptied["requirements"] = {}
        emptied["plan"] = {}
        report = parity.state_binding_report(emptied, request)
        self.assertFalse(report["ok"])
        self.assertFalse(report["run_id"])
        self.assertFalse(report["base_sha"])

    def test_boolean_revision_or_iteration_in_state_is_rejected(self):
        # Python treats True == 1; the nested revision and iteration must not.
        state = json.loads((parity.FIXTURES / "run_sample" / "state.json").read_text(encoding="utf-8"))
        request = self._sample_events()[0]
        state["plan"]["revision"] = True
        state["code"]["iteration"] = True
        report = parity.state_binding_report(state, request)
        self.assertFalse(report["ok"])
        self.assertFalse(report["plan_revision"])
        self.assertFalse(report["iteration"])

    def test_completed_state_with_pending_review_is_rejected(self):
        state = json.loads((parity.FIXTURES / "run_sample" / "state.json").read_text(encoding="utf-8"))
        request = self._sample_events()[0]
        state["status"] = "COMPLETED"  # a review is still pending
        report = parity.state_binding_report(state, request)
        self.assertFalse(report["ok"])
        self.assertFalse(report["status_reviewing"])

    def test_malformed_timestamp_fails_volatile_check(self):
        self.assertFalse(parity.is_iso_utc_timestamp("2026-99-99T+"))
        self.assertFalse(parity.is_iso_utc_timestamp("2026-01-01"))  # no time component
        self.assertTrue(parity.is_iso_utc_timestamp("2026-12-23T13:17:45.376123+00:00"))
        dropped = parity.manifest_volatile_ok({"run_id": "a2a-us-003-0123456789ab",
                                               "created_at": "2026-99-99T+"})
        self.assertTrue(dropped["run_id_ok"])
        self.assertFalse(dropped["created_at_ok"])

    def test_missing_manifest_run_id_is_flagged(self):
        manifest = {"created_at": "2026-01-01T00:00:00+00:00"}  # run_id dropped
        volatile = parity.manifest_volatile_ok(manifest)
        self.assertFalse(volatile["run_id_ok"])
        self.assertTrue(volatile["created_at_ok"])


if __name__ == "__main__":
    unittest.main()
