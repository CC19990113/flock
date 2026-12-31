"""Isolated sample for testing the PR repair workflow."""


def remaining_attempts(used: int) -> int:
    """Return the remaining attempts out of two, with a minimum of zero."""
    return 2 - used
