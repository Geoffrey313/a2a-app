"""CA-01: replay each reference behavior on the live harness and compare it to
the frozen golden. A green suite proves current-harness parity with the captured
`.a2a` contracts; any divergence fails the owning test and names the field.
"""
import signal
import unittest

import parity

PER_TEST_TIMEOUT_S = 20  # Protocol default unit-test bound.


class _Bounded(unittest.TestCase):
    """Fail a test that exceeds the protocol unit-test timeout instead of hanging."""

    def setUp(self):
        def _timeout(_signum, _frame):
            raise AssertionError(f"Test exceeded {PER_TEST_TIMEOUT_S}s bound")
        self._previous = signal.signal(signal.SIGALRM, _timeout)
        signal.alarm(PER_TEST_TIMEOUT_S)

    def tearDown(self):
        signal.alarm(0)
        signal.signal(signal.SIGALRM, self._previous)


class ParityGoldenTest(_Bounded):
    """One test per reference behavior, filled in from the scenario registry."""


def _case(name):
    def test(self):
        parity.assert_matches_golden(name)
    return test


for _name in parity.SCENARIOS:
    setattr(ParityGoldenTest, f"test_{_name}", _case(_name))


class ContractInvariantsTest(_Bounded):
    """Guard the meaning of CA-01 beyond byte equality with the golden."""

    def test_config_yaml_json_equivalent(self):
        self.assertTrue(parity.SCENARIOS["rb01_config_load"]()["yaml_json_equal"])

    def test_envelope_conforms_to_contract(self):
        observed = parity.SCENARIOS["rb12_envelope_schema"]()
        self.assertTrue(observed["present"], observed["missing"])
        self.assertTrue(observed["types_ok"], observed["type_errors"])

    def test_run_outputs_schema_and_correlation(self):
        observed = parity.SCENARIOS["rb14_run_outputs"]()
        self.assertTrue(observed["state_keys_present"], observed["state_missing"])
        self.assertTrue(observed["status_in_machine"])
        self.assertTrue(observed["correlation_ok"])

    def test_persisted_manifest_is_private(self):
        self.assertEqual(parity.SCENARIOS["rb13_manifest_persisted"]()["manifest_perms"], "0o600")


if __name__ == "__main__":
    unittest.main()
