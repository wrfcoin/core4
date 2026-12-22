import type { Account } from './account.js';
import type {
  Account as AccountState,
  Block,
  BlockList,
  ContributionStatus,
  ContributionStatusList,
  ForecastBucket,
  ForecastRecordView,
  ForecastStatus,
  NetworkInfo,
  ObservationList,
  StationRegistration,
  TransactionStatus,
  TransferAccepted,
} from './api-types.js';
import { NodeApiError, NotIncludedYetError, SubmitUncertainError, WrongNetworkError } from './errors.js';
import type { Network } from './network.js';
import { assertAddress, signTransfer, toJsonInteger, type SignedTransfer, type Transfer } from './transfer.js';

export interface NodeOptions {
  /** The chain you mean to use. Checked against the node before anything is signed. */
  readonly network: Network;
  /** Your node, `http://127.0.0.1:8556` by default. */
  readonly baseUrl?: string;
  /** A token your node's operator set: Reader for account and station reads, Contributor to send. */
  readonly token?: string;
  /** Send the token over plain http to another machine. Anyone on the path can read it. */
  readonly allowInsecureToken?: boolean;
  readonly timeoutMs?: number;
  readonly fetch?: typeof fetch;
}

export interface Quote extends Transfer {
  /** Burned network fee in base units, charged on top of `amount`. */
  readonly fee: bigint;
}

type Json = Record<string, unknown>;
type Query = Record<string, string | number | undefined>;

const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]']);
const isObject = (value: unknown): value is Json =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

export class WrfcoinNode {
  readonly network: Network;
  readonly #base: string;
  readonly #token: string | undefined;
  readonly #timeoutMs: number;
  readonly #fetch: typeof fetch;

  constructor(options: NodeOptions) {
    const url = new URL(options.baseUrl ?? 'http://127.0.0.1:8556');
    if (url.protocol !== 'http:' && url.protocol !== 'https:') throw new TypeError('baseUrl must be http or https');
    if (options.token && url.protocol === 'http:' && !LOOPBACK.has(url.hostname) && !options.allowInsecureToken) {
      throw new Error('Refusing to send a token over plain http to another machine; use https or an SSH tunnel');
    }
    this.network = Object.freeze({ ...options.network });
    this.#base = url.href.replace(/\/+$/, '');
    this.#token = options.token;
    this.#timeoutMs = options.timeoutMs ?? 15_000;
    this.#fetch = options.fetch ?? ((input, init) => fetch(input, init));
  }

  // --- reads: no token needed ---

  networkInfo(): Promise<NetworkInfo> {
    return this.#raw('/network/info');
  }
  /** The newest blocks, oldest first. The node caps `limit` at 100. */
  blocks(limit = 20): Promise<BlockList> {
    return this.#data('/chain/blocks', { limit });
  }
  block(height: number): Promise<Block> {
    return this.#data(`/chain/block/${encodeURIComponent(height)}`);
  }
  /** Progress of one observation or forecast. An unknown id is a 404 NodeApiError. */
  commitStatus(commitId: string): Promise<ContributionStatus> {
    return this.#raw(`/transactions/commit/${encodeURIComponent(commitId)}/status`);
  }
  forecastStatus(): Promise<ForecastStatus> {
    return this.#data('/forecast/late-score');
  }
  forecastBucket(bucketId: string): Promise<ForecastBucket> {
    return this.#data(`/forecast/late-score/buckets/${encodeURIComponent(bucketId)}`);
  }
  forecastRecord(commitId: string): Promise<ForecastRecordView> {
    return this.#data(`/forecast/late-score/records/${encodeURIComponent(commitId)}`);
  }

  // --- reads: Reader token ---

  account(address: string): Promise<AccountState> {
    assertAddress(address);
    return this.#data(`/addresses/${address}`);
  }
  station(stationId: string): Promise<StationRegistration> {
    return this.#raw(`/transactions/station/registrations/${encodeURIComponent(stationId)}`);
  }
  /** Oldest first. Pass `next_after` and `next_offset` back while `has_more`; a page may be empty. */
  observations(
    stationId: string,
    page: { after?: number; offset?: number; limit?: number } = {},
  ): Promise<ObservationList> {
    return this.#data(`/transactions/contributions/${encodeURIComponent(stationId)}/observations`, page);
  }
  commitStatuses(page: { offset?: number; limit?: number; status?: string } = {}): Promise<ContributionStatusList> {
    return this.#raw('/transactions/contributions/status', page);
  }
  transactionStatus(txId: string): Promise<TransactionStatus> {
    return this.#data(`/transactions/${encodeURIComponent(txId)}/status`);
  }

  // --- sending: Contributor token ---

  /**
   * Read what a transfer would cost and need right now. Show it to the user, then
   * `sign` it. Refuses a node on another chain and an amount the account cannot pay.
   */
  async quote(from: string, to: string, amount: bigint): Promise<Quote> {
    assertAddress(from, 'from');
    assertAddress(to, 'to');
    if (amount <= 0n) throw new RangeError('amount must be positive');
    toJsonInteger(amount, 'amount');
    const info = await this.networkInfo();
    this.#assertNetwork(info);
    const state = await this.account(from);
    const fee = BigInt(info.transfer_fee.base_units);
    if (amount + fee > BigInt(state.spendable_balance)) {
      throw new RangeError(`Not enough spendable balance: ${state.spendable_balance}, needed ${amount + fee}`);
    }
    return Object.freeze({ network: this.network, from, to, amount, nonce: BigInt(state.nonce), fee });
  }

  /** Sign a quote on this machine. */
  sign(quote: Quote, account: Account): SignedTransfer {
    return signTransfer(quote, account, quote.fee);
  }

  /** Hand a signed transfer to the node. Accepted means in the mempool, not yet in a block. */
  async submit(signed: SignedTransfer): Promise<TransferAccepted> {
    const unanswered = (cause: unknown) =>
      new SubmitUncertainError(
        'No readable answer from the node; the transfer may have been accepted. Submit the same signed transfer again.',
        { cause },
      );
    let response: Response;
    let body: unknown;
    try {
      response = await this.#request('/transactions/submit', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(signed),
      });
      body = await response.json();
    } catch (cause) {
      throw unanswered(cause);
    }
    if (!response.ok) {
      // A proxy's 5xx says nothing about what the node did with the transfer.
      if (response.status >= 500 && !(isObject(body) && body.ok === false)) throw unanswered(body);
      throw apiError(response, body);
    }
    if (!isObject(body) || !isObject(body.data)) throw unanswered(body);
    return body.data as unknown as TransferAccepted;
  }

  /** Poll until the transfer is in a block. A block takes about 77 seconds on testnet. */
  async waitForInclusion(
    txId: string,
    { timeoutMs = 600_000, pollMs = 10_000 }: { timeoutMs?: number; pollMs?: number } = {},
  ): Promise<TransactionStatus> {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const status = await this.transactionStatus(txId);
      if (status.status === 'included') return status;
      if (Date.now() + pollMs > deadline) {
        throw new NotIncludedYetError(`${txId} is ${status.status} after ${timeoutMs} ms; check the account nonce`);
      }
      await new Promise((resolve) => setTimeout(resolve, pollMs));
    }
  }

  // --- transport ---

  #assertNetwork(info: NetworkInfo): void {
    const { chainId, networkId, genesisHash } = this.network;
    if (info.chain_id !== chainId || info.network_id !== networkId) {
      throw new WrongNetworkError(
        `The node is on ${info.chain_id}/${info.network_id}, expected ${chainId}/${networkId}`,
      );
    }
    const bare = (hash: string) => hash.replace(/^0x/, '').toLowerCase();
    if (genesisHash !== undefined && bare(info.genesis_hash) !== bare(genesisHash)) {
      throw new WrongNetworkError(`The node's genesis is ${info.genesis_hash}, expected ${genesisHash}`);
    }
  }

  #request(path: string, init: RequestInit = {}): Promise<Response> {
    const headers = new Headers(init.headers);
    if (this.#token) headers.set('authorization', `Bearer ${this.#token}`);
    return this.#fetch(`${this.#base}${path}`, {
      ...init,
      headers,
      redirect: 'error', // a redirect could carry the token or a transfer to another host
      signal: AbortSignal.timeout(this.#timeoutMs),
    });
  }

  async #raw<T>(path: string, query: Query = {}): Promise<T> {
    const search = new URLSearchParams();
    for (const [key, value] of Object.entries(query)) if (value !== undefined) search.set(key, String(value));
    const response = await this.#request(search.size ? `${path}?${search}` : path);
    const body: unknown = await response.json().catch(() => undefined);
    if (!response.ok) throw apiError(response, body);
    if (!isObject(body)) throw new NodeApiError(response.status, 'BAD_RESPONSE', 'the node did not answer with JSON');
    return body as T;
  }

  async #data<T>(path: string, query?: Query): Promise<T> {
    const body = await this.#raw<Json>(path, query);
    if (body.ok !== true || !isObject(body.data)) {
      throw new NodeApiError(200, 'BAD_RESPONSE', 'the node answered without data');
    }
    return body.data as T;
  }
}

function apiError(response: Response, body: unknown): NodeApiError {
  const error = isObject(body) && isObject(body.error) ? body.error : {};
  return new NodeApiError(
    response.status,
    typeof error.code === 'string' ? error.code : response.status === 404 ? 'NOT_FOUND' : 'HTTP_ERROR',
    typeof error.message === 'string' ? error.message : response.statusText || 'request refused',
    response.headers.get('x-request-id') ?? undefined,
  );
}
