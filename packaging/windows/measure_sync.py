"""Summarize a local sync trial from elapsed seconds, applied height, target and peers."""
import csv
import json
import sys


def measure(rows):
    if len(rows) < 2:
        raise ValueError("need an initial sample and at least one later sample")
    first_advance = first_catch_up = None
    last_seconds, last_height = -1, 0
    highest_target = 0
    for index, row in enumerate(rows):
        if len(row) != 4 or any(type(x) is not int or x < 0 for x in row):
            raise ValueError("expected four nonnegative integers per row")
        seconds, height, target, peers = row
        if index == 0:
            if seconds != 0 or target <= height:
                raise ValueError("start at second zero with a known target above the applied height")
            initial = height
        if seconds <= last_seconds or height < last_height:
            raise ValueError("time must advance and applied height cannot rewind within a trial")
        highest_target = max(highest_target, target)
        if first_advance is None and height > initial:
            first_advance = seconds
        caught_up = peers > 0 and target > 0 and height >= highest_target
        if caught_up and first_catch_up is None:
            first_catch_up = seconds
        last_seconds, last_height = seconds, height
    return {
        "applied_blocks_per_minute": (last_height - initial) * 60 / last_seconds,
        "first_advance_seconds": first_advance,
        "first_catch_up_seconds": first_catch_up,
        "caught_up_at_end": caught_up,
    }


if __name__ == "__main__":
    try:
        samples = [tuple(map(int, row)) for row in csv.reader(sys.stdin)]
        print(json.dumps(measure(samples), allow_nan=False))
    except (ValueError, OverflowError, csv.Error) as exc:
        print(f"Invalid trial: {exc}", file=sys.stderr)
        sys.exit(2)
