import type { Account } from './account.js';
import type {
  Account as AccountState,
  AddressTransaction,
  AddressTransactions,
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
import {
  NodeApiError,
  NodeSyncingError,
  NotIncludedYetError,
  NotSettledYetError,
  SubmitUncertainError,
  TransferPendingError,
  WrongNetworkError,
} from './errors.js';
import type { Network } from './network.js';
import {
  assertAddress,
  assertAmount,
  exactInteger,
  isHeight,
  signTransfer,
  transferBody,
  type SignedTransfer,
  type Transfer,
} from './transfer.js';

export interface NodeOptions {
  /** The chain you mean to use. Checked against the node before anything is signed. */
  readonly network: Network;
  /** Your node, `http://127.0.0.1:8556` by default. With a token, another machine needs https. */
  readonly baseUrl?: string;
  /** A token your node's operator set: Reader for account and station reads, Contributor to send. */
  readonly token?: string;
  readonly timeoutMs?: number;
  readonly fetch?: typeof fetch;
}

export interface Quote extends Transfer {
  /** Burned network fee in base units, charged on top of `amount`. */
  readonly fee: bigint;
  readonly quotedAtHeight: number;
}

/** What became of a signed transfer. */
export type Settlement =
  /** Paid: the history shows it, by its nonce or, on an older node, as an equal transfer made after the quote. */
  | { readonly state: 'included'; readonly txId: string; readonly blockHeight: number }
  /** Not paid, and it never can be: the history shows that another transfer used its number. */
  | { readonly state: 'replaced' }
  /** Its number is used, but this node cannot show by which transfer. Look at the account before paying again. */
  | { readonly state: 'unclear'; readonly candidates: readonly AddressTransaction[] };

type Json = Record<string, unknown>;
type Query = Record<string, string | number | undefined>;

/** The node refuses a sender and nonce it has seen in the last 10 minutes, so a repeat before that is no use. */
const REPLAY_WINDOW_MS = 10 * 60_000;
/** After a refusal (a rate limit, say) the node has forgotten the transfer; it may be posted again soon. */
const REFUSED_PAUSE_MS = 60_000;
/** A node that has no code of its own for a transfer it already holds says it in these words, with a 400. */
const ALREADY_HELD = /replay detected|already in mempool/i;
const HISTORY_PAGE = 100;

const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]']);
const isObject = (value: unknown): value is Json =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

export class WrfcoinNode {
  readonly network: Network;
  readonly #base: string;
  readonly #token: string | undefined;
  readonly #timeoutMs: number;
  readonly #fetch: typeof fetch;
  /** The last transfer of each account that this client posted and that was not refused. */
  readonly #posted = new Map<string, SignedTransfer>();

  constructor(options: NodeOptions) {
    const url = nodeUrl(options.baseUrl ?? 'http://127.0.0.1:8556');
    // Checked here: a bad header value would otherwise be quoted in the error of every request.
    if (options.token && !/^[\x21-\x7e]+$/.test(options.token)) {
      throw new TypeError('The token must be plain characters with no spaces or line breaks');
    }
    if (options.token && url.protocol === 'http:' && !LOOPBACK.has(url.hostname)) {
      throw new Error('Refusing to send a token over plain http to another machine; use https or an SSH tunnel');
    }
    if (url.protocol === 'http:' && LOOPBACK.has(url.hostname) && !options.fetch) assertNoProxy(url.hostname);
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
  /** Transfers in the node's newest blocks, newest first. The node caps `limit` at 100. */
  addressTransactions(
    address: string,
    page: { offset?: number; limit?: number } = {},
  ): Promise<AddressTransactions> {
    assertAddress(address);
    return this.#data(`/addresses/${address}/transactions`, page);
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
   * Read what a transfer would cost and need right now. Show it to the user, then `sign` it. Refuses a node on
   * another chain or behind it, an amount the account cannot pay, and a second transfer while this client's
   * last one from the account is not in a block.
   */
  async quote(from: string, to: string, amount: bigint): Promise<Quote> {
    assertAddress(from, 'from');
    assertAddress(to, 'to');
    assertAmount(amount);
    const before = await this.#checkedInfo();
    const state = await this.account(from);
    // The height again, after the nonce: then every transfer above it used this nonce or a later one, and
    // `settle` can count them.
    const info = await this.#checkedInfo();
    const quotedAtHeight = Math.max(before.chain_height, info.chain_height);
    const nonce = nodeInteger(state.nonce, 'nonce');
    const spendable = nodeInteger(state.spendable_balance, 'spendable_balance');
    const fee = nodeInteger(info.transfer_fee?.base_units, 'transfer_fee');
    const last = this.#posted.get(from);
    if (last && nonce <= BigInt(last.nonce)) throw new TransferPendingError(last);
    if (amount + fee > spendable) {
      throw new RangeError(`Not enough spendable balance: ${spendable}, needed ${amount + fee}`);
    }
    return Object.freeze({ network: this.network, from, to, amount, nonce, fee, quotedAtHeight });
  }

  /** Sign a quote on this machine. */
  sign(quote: Quote, account: Account): SignedTransfer {
    return signTransfer(quote, account, quote.fee, quote.quotedAtHeight);
  }

  /**
   * Hand a signed transfer to the node, once. Accepted means in the node's waiting list, not yet in a block.
   * A `NodeApiError` means this node refused it. After a `SubmitUncertainError` call `settle`.
   */
  async submit(signed: SignedTransfer): Promise<TransferAccepted> {
    const body = transferBody(signed);
    const uncertain = (message: string, cause?: unknown) => {
      this.#posted.set(signed.from, signed);
      return new SubmitUncertainError(`${message} Keep this signed transfer and call settle() with it.`, signed, { cause });
    };
    let response: Response;
    let answer: unknown;
    try {
      response = await this.#request('/transactions/submit', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body,
      });
      answer = await response.json();
    } catch (cause) {
      throw uncertain('No readable answer from the node; the transfer may have been accepted.', cause);
    }
    if (response.ok) {
      const data = isObject(answer) && answer.ok === true && isObject(answer.data) ? answer.data : {};
      if (data.accepted !== true || typeof data.tx_id !== 'string' || !data.tx_id) {
        throw uncertain('The answer does not say that the transfer was accepted.');
      }
      this.#posted.set(signed.from, signed);
      return data as unknown as TransferAccepted;
    }
    const error = apiError(response, answer);
    // Every 409 is about a transfer the node knows: this one or another with its number.
    if (error.status === 409 || (error.code === 'TRANSACTION_REJECTED' && ALREADY_HELD.test(error.message))) {
      throw uncertain('The node has already seen a transfer with this sender and nonce: this one or another.', error);
    }
    // Only the node's own words are a refusal. A proxy's 4xx, or a 500, says nothing about the transfer.
    const nodeSpoke = isObject(answer) && answer.ok === false && isObject(answer.error);
    if (!nodeSpoke || (response.status >= 500 && error.code !== 'FEATURE_NOT_ACTIVE')) {
      throw uncertain(`The answer (HTTP ${response.status}) does not say what became of the transfer.`, error);
    }
    throw error;
  }

  /**
   * Find out what became of a signed transfer, and post the same one again while that is safe. It never signs.
   *
   * While the account's nonce has not passed the transfer's, the transfer is in no block, and posting the same
   * one again cannot pay twice: the chain takes each nonce once. Once the nonce has passed, it is never posted
   * again; the account's history shows whether this transfer or another used the number. While the history does
   * not account for every used number (it may be a block behind), it is read again, and at the end the answer is
   * `unclear`.
   *
   * Single failed reads do not stop it. After `timeoutMs` it throws `NotSettledYetError`, which is not proof of
   * failure: call it again later with the same signed transfer.
   */
  async settle(
    signed: SignedTransfer,
    { timeoutMs = 900_000, pollMs = 15_000 }: { timeoutMs?: number; pollMs?: number } = {},
  ): Promise<Settlement> {
    transferBody(signed); // refuses a damaged one before anything is sent
    const nonce = BigInt(signed.nonce);
    const deadline = Date.now() + timeoutMs;
    let postAgainAt = 0;
    let refusal: unknown;
    let failure: unknown;
    let used = 0n; // the highest account nonce seen; a later, older answer does not undo it
    let unclear: Settlement | undefined;
    const shown = { nonces: false };
    for (;;) {
      failure = undefined;
      try {
        await this.#checkedInfo();
        const current = nodeInteger((await this.account(signed.from)).nonce, 'nonce');
        if (current > used) used = current;
        if (used > nonce) {
          if (this.#posted.get(signed.from)?.nonce === signed.nonce) this.#posted.delete(signed.from);
          const result = await this.#whoUsedTheNonce(signed, used, shown);
          // More reads can complete the history, but not supply a missing height.
          if (result.state !== 'unclear' || result.candidates.length > 0) return result;
          unclear = result;
        } else if (Date.now() >= postAgainAt) {
          postAgainAt = Date.now() + REPLAY_WINDOW_MS + 30_000;
          try {
            await this.submit(signed);
            refusal = undefined;
          } catch (error) {
            // A refusal now does not undo an earlier post: a copy may still be waiting for a block.
            refusal = error;
            if (error instanceof NodeApiError) postAgainAt = Date.now() + REFUSED_PAUSE_MS;
          }
        }
      } catch (error) {
        if (error instanceof WrongNetworkError) throw error;
        failure = error;
      }
      const stop = [failure, refusal].find(isTokenRefused);
      if (stop) throw stop;
      if (Date.now() + pollMs > deadline) {
        if (unclear) return unclear;
        throw new NotSettledYetError(
          `No final answer after ${timeoutMs} ms. The transfer can still be paid; settle it again later.`,
          signed,
          { cause: failure ?? refusal },
        );
      }
      await sleep(pollMs);
    }
  }

  /**
   * Poll until the transfer is in a block. A block takes about 77 seconds on testnet. Single failed reads and
   * rate limits do not stop it.
   */
  async waitForInclusion(
    txId: string,
    { timeoutMs = 600_000, pollMs = 10_000 }: { timeoutMs?: number; pollMs?: number } = {},
  ): Promise<TransactionStatus> {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      let seen = 'not known';
      let cause: unknown;
      try {
        const status = await this.transactionStatus(txId);
        if (status.status === 'included') return status;
        seen = status.status;
      } catch (error) {
        if (isTokenRefused(error) || (error instanceof NodeApiError && error.status === 400)) throw error;
        cause = error;
      }
      if (Date.now() + pollMs > deadline) {
        throw new NotIncludedYetError(`${txId} is ${seen} after ${timeoutMs} ms; settle the signed transfer`, { cause });
      }
      await sleep(pollMs);
    }
  }

  /**
   * The account's nonce, now `used`, has passed the transfer's. Was it this transfer?
   *
   * The row that shows the transfer's nonce answers that. `shown.nonces` remembers that some answer of this
   * `settle` had nonces. From then on only such a row counts, also when an older node answers next.
   *
   * An older node's rows do not say which nonce they used, so they are counted. The history may come from a
   * moment before `used` was read, so a missing payment proves nothing by itself: the rows must account for every
   * number used since the quote. Other actions that use a number (a governance vote, for example) are not
   * counted, which leaves the answer `unclear`.
   */
  async #whoUsedTheNonce(signed: SignedTransfer, used: bigint, shown: { nonces: boolean }): Promise<Settlement> {
    const after = signed.quoted_at_height;
    const sent = new Map<string, AddressTransaction>(); // by id: a new block between two pages repeats a row
    const exact = new Map<string, AddressTransaction>();
    for (let offset = 0; ; offset += HISTORY_PAGE) {
      const page = await this.addressTransactions(signed.from, { offset, limit: HISTORY_PAGE });
      if (!Array.isArray(page.transactions)) {
        throw new NodeApiError(200, 'BAD_RESPONSE', 'the node answered without transactions');
      }
      let recent = 0;
      for (const row of page.transactions) {
        if (typeof row.nonce === 'string') shown.nonces = true; // an older node leaves it out
        if (row.from === signed.from && row.nonce === signed.nonce) exact.set(row.tx_id, row);
        if (after !== undefined && !(row.block_height > after)) continue;
        recent += 1;
        if (row.from === signed.from) sent.set(row.tx_id, row);
      }
      if (recent < HISTORY_PAGE) break;
    }
    const equal = (rows: Map<string, AddressTransaction>) =>
      [...rows.values()].filter((row) => row.to === signed.to && row.amount_base_units === signed.amount);
    const included = (row: AddressTransaction): Settlement =>
      ({ state: 'included', txId: row.tx_id, blockHeight: row.block_height });

    if (shown.nonces) {
      const [paid] = equal(exact);
      if (paid && equal(exact).length === exact.size) return included(paid);
      if (!paid && exact.size > 0) return { state: 'replaced' };
      return { state: 'unclear', candidates: [] };
    }
    const candidates = equal(sent);
    const first = candidates.at(-1);
    // Without the height an older, equal payment cannot be told apart from this one.
    if (after !== undefined && first) return included(first);
    // Without the height, count from the account's first number. More rows than numbers is no proof either.
    const numbers = after === undefined ? used : used - BigInt(signed.nonce);
    if (!first && BigInt(sent.size) === numbers) return { state: 'replaced' };
    return { state: 'unclear', candidates };
  }

  // --- transport ---

  /** The node's state, if it is on the right chain and up to date. */
  async #checkedInfo(): Promise<NetworkInfo> {
    const info = await this.networkInfo();
    this.#assertNetwork(info);
    if (!isHeight(info.chain_height)) throw new NodeApiError(200, 'BAD_RESPONSE', 'the node sent no usable chain_height');
    if (info.sync_status === 'syncing') {
      throw new NodeSyncingError(
        `The node is still catching up (height ${info.chain_height}); its balances are old. Try again when it is synced.`,
      );
    }
    return info;
  }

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

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function nodeUrl(text: string): URL {
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    throw new TypeError('baseUrl is not an address'); // the platform's error would repeat it
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') throw new TypeError('baseUrl must be http or https');
  if (url.username || url.password) throw new TypeError('baseUrl must not hold a user name or password');
  if (url.search || url.hash) throw new TypeError('baseUrl must not hold a query or fragment');
  return url;
}

/** An amount or nonce as the node writes them. An empty one is an error, never 0. */
function nodeInteger(value: unknown, name: string): bigint {
  const number = exactInteger(value);
  if (number === null) throw new NodeApiError(200, 'BAD_RESPONSE', `the node sent no usable ${name}`);
  return number;
}

/** Asking again would get the same answer. */
function isTokenRefused(error: unknown): boolean {
  return error instanceof NodeApiError && (error.status === 401 || error.status === 403);
}

/**
 * Node can be told to send `fetch` through the proxy named in the environment (`NODE_USE_ENV_PROXY` or
 * `--use-env-proxy`). For a node on this computer that would hand the token to the proxy.
 */
function assertNoProxy(host: string): void {
  const { env, execArgv = [] } =
    (globalThis as { process?: { env?: Record<string, string | undefined>; execArgv?: string[] } }).process ?? {};
  if (!env || !(env.http_proxy || env.HTTP_PROXY)) return;
  const flags = [...execArgv, ...(env.NODE_OPTIONS ?? '').split(/\s+/)];
  if (env.NODE_USE_ENV_PROXY !== '1' && !flags.includes('--use-env-proxy')) return;
  const direct = (env.no_proxy ?? env.NO_PROXY ?? '').split(/[\s,]+/);
  if (direct.includes('*') || direct.includes(host) || direct.includes(host.replace(/^\[|\]$/g, ''))) return;
  throw new Error(`Requests to ${host} would go through your proxy; add it to NO_PROXY`);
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
