"""Shared test support: a per-test execution bound."""
import signal
import unittest

PER_TEST_TIMEOUT_S = 20  # Protocol default unit-test bound.


class BoundedTestCase(unittest.TestCase):
    """Fail a test that exceeds the unit-test timeout instead of hanging."""

    def setUp(self):
        def _timeout(_signum, _frame):
            raise AssertionError(f"Test exceeded {PER_TEST_TIMEOUT_S}s bound")
        self._previous = signal.signal(signal.SIGALRM, _timeout)
        signal.alarm(PER_TEST_TIMEOUT_S)

    def tearDown(self):
        signal.alarm(0)
        signal.signal(signal.SIGALRM, self._previous)
