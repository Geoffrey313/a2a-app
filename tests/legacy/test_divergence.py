"""CA-02: an introduced `.a2a` format divergence must fail the parity check.

These tests assert that detection works, so they stay green in the nominal
suite. The runnable red demonstration (a real parity failure with a non-zero
exit) is `bash tests/legacy/run.sh --demo-divergence`, which drives
parity.py's __main__ on a mutated candidate.
"""
import unittest

import parity

DEMO_SCENARIO = "rb13_manifest_persisted"


class DivergenceDetectionTest(unittest.TestCase):
    def test_comparator_detects_changed_and_removed_fields(self):
        golden = parity.load_golden(DEMO_SCENARIO)
        mutated = parity.inject_divergence(golden)
        paths = {d["path"] for d in parity.compare_contract(golden, mutated)}
        self.assertIn("manifest.review_mode", paths)
        self.assertIn("manifest.outline_auto_writeback", paths)

    def test_injected_divergence_fails_parity_assertion(self):
        observed = parity.SCENARIOS[DEMO_SCENARIO]()
        mutated = parity.inject_divergence(observed)
        with self.assertRaises(AssertionError) as ctx:
            parity.assert_matches_golden(DEMO_SCENARIO, mutated)
        message = str(ctx.exception)
        self.assertIn(DEMO_SCENARIO, message)
        self.assertIn("review_mode", message)


if __name__ == "__main__":
    unittest.main()
