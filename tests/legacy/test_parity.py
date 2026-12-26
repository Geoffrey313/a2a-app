"""CA-01: replay each reference behavior on the live harness and compare it to
the frozen golden. A green suite proves current-harness parity with the captured
`.a2a` contracts; any divergence fails the owning test and names the field.
"""
import unittest

import parity
from support import BoundedTestCase


class ParityGoldenTest(BoundedTestCase):
    """One test per reference behavior, filled in from the scenario registry."""


def _case(name):
    def test(self):
        parity.assert_matches_golden(name)
    return test


for _name in parity.SCENARIOS:
    setattr(ParityGoldenTest, f"test_{_name}", _case(_name))


class ContractInvariantsTest(BoundedTestCase):
    """Guard the meaning of CA-01 beyond byte equality with the golden."""

    def test_config_yaml_json_equivalent(self):
        self.assertTrue(parity.SCENARIOS["rb01_config_load"]()["yaml_json_equal"])

    def test_both_envelopes_conform_to_contract(self):
        observed = parity.SCENARIOS["rb12_envelope_schema"]()
        self.assertTrue(observed["present"], observed["events"])
        self.assertTrue(observed["types_ok"], observed["events"])

    def test_state_schema_types_and_correlation(self):
        observed = parity.SCENARIOS["rb14_run_outputs"]()
        self.assertTrue(observed["state_keys_present"], observed["state_missing"])
        self.assertTrue(observed["state_types_ok"], observed["state_type_errors"])
        self.assertTrue(observed["status_in_machine"])
        self.assertTrue(observed["correlation_ok"], observed["correlation"])
        self.assertTrue(observed["state_binding_ok"], observed["state_binding"])

    def test_persisted_manifest_is_private_with_volatile_ids(self):
        observed = parity.SCENARIOS["rb13_manifest_persisted"]()
        self.assertEqual(observed["manifest_perms"], "0o600")
        self.assertTrue(observed["volatile_fields"]["run_id_ok"])
        self.assertTrue(observed["volatile_fields"]["created_at_ok"])


if __name__ == "__main__":
    unittest.main()
