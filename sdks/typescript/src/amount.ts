const BASE_UNITS_PER_WRF = 100_000_000n;

/** "1.5" -> 150000000n. Refuses anything that is not a plain decimal with at most 8 places. */
export function parseWrf(text: string): bigint {
  const match = /^(\d+)(?:\.(\d{1,8}))?$/.exec(text);
  if (!match) throw new TypeError('Amount must be a decimal number with at most 8 decimal places');
  return BigInt(match[1]!) * BASE_UNITS_PER_WRF + BigInt((match[2] ?? '').padEnd(8, '0'));
}

/** 150000000n -> "1.5" */
export function formatWrf(baseUnits: bigint): string {
  if (baseUnits < 0n) throw new RangeError('Amount must not be negative');
  const fraction = (baseUnits % BASE_UNITS_PER_WRF).toString().padStart(8, '0').replace(/0+$/, '');
  return `${baseUnits / BASE_UNITS_PER_WRF}${fraction && `.${fraction}`}`;
}
