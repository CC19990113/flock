"""Run with python3 scripts/tests/pr_repair/test_queue_summary.py."""

import unittest

from queue_summary import remaining_attempts


class QueueSummaryTest(unittest.TestCase):
    def test_remaining_attempts(self):
        for used, expected in [(0, 2), (1, 1), (2, 0), (3, 0)]:
            with self.subTest(used=used):
                self.assertEqual(remaining_attempts(used), expected)


if __name__ == "__main__":
    unittest.main()
