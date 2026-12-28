"""WRF amounts as exact integers. 1 WRF is 100000000 base units."""

from __future__ import annotations

import re

BASE_UNITS_PER_WRF = 100_000_000
#: Amounts, fees and nonces are unsigned 64-bit numbers on the chain.
U64_MAX = 2**64 - 1


def parse_wrf(text: str) -> int:
    """`"1.5"` -> `150000000`. Refuses anything but a plain decimal with at most 8 places."""
    match = re.fullmatch(r"([0-9]+)(?:\.([0-9]{1,8}))?", text)
    if not match:
        raise ValueError("Amount must be a decimal number with at most 8 decimal places")
    units = int(match[1]) * BASE_UNITS_PER_WRF + int((match[2] or "").ljust(8, "0"))
    if units > U64_MAX:
        raise ValueError("Amount is more than the chain can hold")
    return units


def format_wrf(base_units: int) -> str:
    """`150000000` -> `"1.5"`."""
    if base_units < 0:
        raise ValueError("Amount must not be negative")
    whole, rest = divmod(base_units, BASE_UNITS_PER_WRF)
    fraction = f"{rest:08d}".rstrip("0")
    return f"{whole}.{fraction}" if fraction else str(whole)
