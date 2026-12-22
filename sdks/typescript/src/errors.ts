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

/**
 * The transfer was posted but no answer arrived: it may or may not be in the mempool.
 * Submit the same signed transfer again, or read the account's nonce. Do not sign a
 * new transfer with a higher nonce first: that could pay twice.
 */
export class SubmitUncertainError extends Error {
  override readonly name = 'SubmitUncertainError';
}

/** The transfer was not seen in a block in time. This is not proof that it failed. */
export class NotIncludedYetError extends Error {
  override readonly name = 'NotIncludedYetError';
}
