"""Formats a wait time for people. `humanize` is the one dependency."""
import math
from datetime import timedelta

import humanize


def describe_wait(seconds: float) -> str:
    if not math.isfinite(seconds) or seconds < 0:
        raise ValueError("wait must be a finite, non-negative number of seconds")
    return f"ready in {humanize.precisedelta(timedelta(seconds=seconds))}"
