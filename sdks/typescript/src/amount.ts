const BASE_UNITS_PER_WRF = 100_000_000n;
/** Amounts, fees and nonces are unsigned 64-bit numbers on the chain. */
export const U64_MAX = 18_446_744_073_709_551_615n;

/** "1.5" -> 150000000n. Refuses anything that is not a plain decimal with at most 8 places. */
export function parseWrf(text: string): bigint {
  const match = /^([0-9]+)(?:\.([0-9]{1,8}))?$/.exec(text);
  if (!match) throw new TypeError('Amount must be a decimal number with at most 8 decimal places');
  const units = BigInt(match[1]!) * BASE_UNITS_PER_WRF + BigInt((match[2] ?? '').padEnd(8, '0'));
  if (units > U64_MAX) throw new RangeError('Amount is more than the chain can hold');
  return units;
}

/** 150000000n -> "1.5" */
export function formatWrf(baseUnits: bigint): string {
  if (baseUnits < 0n) throw new RangeError('Amount must not be negative');
  const fraction = (baseUnits % BASE_UNITS_PER_WRF).toString().padStart(8, '0').replace(/0+$/, '');
  return `${baseUnits / BASE_UNITS_PER_WRF}${fraction && `.${fraction}`}`;
}
