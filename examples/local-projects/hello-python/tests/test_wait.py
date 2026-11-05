import math

import pytest

from hello_python import describe_wait


def test_formats_seconds_and_minutes():
    assert describe_wait(1) == "ready in 1 second"
    assert describe_wait(90) == "ready in 1 minute and 30 seconds"


def test_refuses_invalid_waits():
    with pytest.raises(ValueError):
        describe_wait(-1)
    with pytest.raises(ValueError):
        describe_wait(math.nan)
