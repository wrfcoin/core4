import { concatBytes, utf8ToBytes } from '@noble/hashes/utils.js';
import type { Account } from './account.js';
import { U64_MAX } from './amount.js';
import type { Network } from './network.js';

const DOMAIN = utf8ToBytes('wrfcoin_transparent_transfer_auth_v2');

/** Everything the signature covers. `amount` is in base units (1 WRF = 100000000). */
export interface Transfer {
  readonly network: Network;
  readonly from: string;
  readonly to: string;
  readonly amount: bigint;
  /** Must equal the sender account's current nonce. */
  readonly nonce: bigint;
}

/**
 * A transfer anyone may post, for the sender's account only. It holds no secret. Numbers are decimal text, so
 * `JSON.stringify` keeps every digit: store it before you submit, to be able to settle it after a crash.
 */
export interface SignedTransfer {
  readonly from: string;
  readonly to: string;
  readonly amount: string;
  readonly nonce: string;
  readonly transparent_opt_out: true;
  readonly auth_pubkey: string;
  readonly auth_signature: string;
  /** Not signed. The node refuses the transfer if the chain now charges more than this. */
  readonly fee?: string;
  /** Not sent. The chain height at the quote: this transfer can only be in a later block. */
  readonly quoted_at_height?: number;
}

export function assertAddress(value: string, name = 'address'): void {
  // The exact string is signed, so a differently written address would be a different message.
  if (!/^0x[0-9a-f]{40}$/.test(value)) {
    throw new TypeError(`${name} must be 0x followed by 40 lowercase hex digits`);
  }
}

const INTEGER = /^(?:0|[1-9][0-9]{0,19})$/;

/** An unsigned 64-bit number in its one plain spelling, or null. */
export function exactInteger(text: unknown): bigint | null {
  if (typeof text !== 'string' || !INTEGER.test(text)) return null;
  const value = BigInt(text);
  return value <= U64_MAX ? value : null;
}

export const isHeight = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;

/** Throws unless `amount` can be sent: 1 to 2^64-1 base units. */
export function assertAmount(amount: bigint): void {
  if (amount <= 0n) throw new RangeError('amount must be positive');
  if (amount > U64_MAX) throw new RangeError('amount must fit in 64 bits');
}

/**
 * The body of `POST /transactions/submit`. The node reads `amount` and `fee` as JSON numbers, and a JavaScript
 * number is not exact above 2^53, so their digits are written into the text.
 */
export function transferBody(signed: SignedTransfer): string {
  const number = (name: 'amount' | 'fee'): string => {
    const value = exactInteger(signed[name]);
    if (value === null) throw new TypeError(`${name} must be a whole number of base units, as text`);
    return `,"${name}":${value}`;
  };
  if (exactInteger(signed.nonce) === null) throw new TypeError('nonce must be a whole number, as text');
  if (signed.quoted_at_height !== undefined && !isHeight(signed.quoted_at_height)) {
    throw new TypeError('quoted_at_height must be a block height');
  }
  const text = JSON.stringify({
    from: signed.from,
    to: signed.to,
    nonce: signed.nonce,
    transparent_opt_out: signed.transparent_opt_out,
    auth_pubkey: signed.auth_pubkey,
    auth_signature: signed.auth_signature,
  });
  return `${text.slice(0, -1)}${number('amount')}${signed.fee === undefined ? '' : number('fee')}}`;
}

function u32(value: number): Uint8Array {
  const bytes = new Uint8Array(4);
  new DataView(bytes.buffer).setUint32(0, value, true);
  return bytes;
}

function u64(value: bigint): Uint8Array {
  const bytes = new Uint8Array(8);
  new DataView(bytes.buffer).setBigUint64(0, value, true);
  return bytes;
}

function framed(text: string): Uint8Array {
  const bytes = utf8ToBytes(text);
  return concatBytes(u32(bytes.length), bytes);
}

/** The exact bytes the node verifies, core4's `transparent_transfer_authorization_message`. */
export function transferMessage(transfer: Transfer): Uint8Array {
  // setBigUint64 wraps silently, which would sign another number than the caller gave.
  for (const value of [transfer.amount, transfer.nonce]) {
    if (value < 0n || value > U64_MAX) throw new RangeError('amount and nonce must fit in 64 bits');
  }
  return concatBytes(
    DOMAIN,
    framed(transfer.network.chainId),
    framed(transfer.network.networkId),
    framed(transfer.from),
    framed(transfer.to),
    u64(transfer.amount),
    u64(transfer.nonce),
  );
}

/** Sign locally. Works offline. */
export function signTransfer(
  transfer: Transfer,
  account: Account,
  fee?: bigint,
  quotedAtHeight?: number,
): SignedTransfer {
  assertAddress(transfer.from, 'from');
  assertAddress(transfer.to, 'to');
  if (transfer.from !== account.address) throw new Error('This account is not the sender');
  assertAmount(transfer.amount);
  if (fee !== undefined && (fee < 0n || fee > U64_MAX)) throw new RangeError('fee must fit in 64 bits');
  return Object.freeze({
    from: transfer.from,
    to: transfer.to,
    amount: transfer.amount.toString(),
    nonce: transfer.nonce.toString(),
    transparent_opt_out: true as const,
    auth_pubkey: account.publicKey,
    auth_signature: account.sign(transferMessage(transfer)),
    ...(fee === undefined ? {} : { fee: fee.toString() }),
    ...(quotedAtHeight === undefined ? {} : { quoted_at_height: quotedAtHeight }),
  });
}
