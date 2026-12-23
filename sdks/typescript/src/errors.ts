import type { SignedTransfer } from './transfer.js';

/** The node answered and refused. `code` is the node's own error code. */
export class NodeApiError extends Error {
  override readonly name = 'NodeApiError';
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly requestId?: string,
  ) {
    super(`${code} (HTTP ${status}): ${message}`);
  }
}

/** The node is on another chain than the one this client was made for. Nothing was signed. */
export class WrongNetworkError extends Error {
  override readonly name = 'WrongNetworkError';
}

/** The node has not caught up with the chain, so its balances and nonces are old. Nothing was signed. */
export class NodeSyncingError extends Error {
  override readonly name = 'NodeSyncingError';
}

/** This client's last transfer from the account is not in a block yet. Settle `signed` first. */
export class TransferPendingError extends Error {
  override readonly name = 'TransferPendingError';
  constructor(readonly signed: SignedTransfer) {
    super('The last transfer from this account is not in a block yet; call settle() with it first');
  }
}

/**
 * The transfer was posted and may or may not have been taken. Keep `signed` and call `settle(signed)`.
 * Do not sign another transfer in its place: both could be paid.
 */
export class SubmitUncertainError extends Error {
  override readonly name = 'SubmitUncertainError';
  constructor(
    message: string,
    readonly signed: SignedTransfer,
    options?: ErrorOptions,
  ) {
    super(message, options);
  }
}

/** The transfer was not seen in a block in time. This is not proof that it failed. */
export class NotIncludedYetError extends Error {
  override readonly name = 'NotIncludedYetError';
}

/** `settle` ran out of time. The transfer can still be paid: keep `signed` and call `settle(signed)` again. */
export class NotSettledYetError extends Error {
  override readonly name = 'NotSettledYetError';
  constructor(
    message: string,
    readonly signed: SignedTransfer,
    options?: ErrorOptions,
  ) {
    super(message, options);
  }
}
