// What becomes of a transfer whose answer was lost, against a small model of the node's rules
// (native-chain/src/bin/launch_api: helpers.rs replay check, routes/transactions.rs, routes/chain.rs):
// - a sender and nonce seen in the last 10 minutes is answered 409; that list survives a restart;
// - the waiting list does not survive a restart, and refuses a number it already holds;
// - a block takes each nonce once, in order; a used one is accepted into the waiting list and never mined.
import assert from 'node:assert/strict';
import { afterEach, beforeEach, mock, test } from 'node:test';
import {
  Account, NodeApiError, NodeSyncingError, NotIncludedYetError, NotSettledYetError, SubmitUncertainError,
  TransferPendingError, WrfcoinNode, WrongNetworkError,
} from '../dist/index.js';

const MINUTE = 60_000;
const network = { chainId: 'model', networkId: 'local' };
const sender = Account.fromSecretHex('11'.repeat(32));
const [bob, eve] = ['0x' + 'b'.repeat(40), '0x' + 'e'.repeat(40)];

class ModelNode {
  height = 100;
  nonce = 7n;
  sync = 'synced';
  waiting = [];
  seen = new Map();
  rows = [];
  windowStart = 1;
  posts = [];
  ids = 0;
  /** (method, path) => 'lost' | Response | undefined */
  fault = () => undefined;

  /** Another program with the same key. */
  other({ to = eve, amount = '5', nonce = String(this.nonce) } = {}) {
    this.seen.set(nonce, Date.now());
    this.waiting.push({ to, amount, nonce, id: `other-${++this.ids}` });
  }
  mine() {
    this.height += 1;
    for (let tx; (tx = this.waiting.find((t) => BigInt(t.nonce) === this.nonce)); ) {
      this.waiting.splice(this.waiting.indexOf(tx), 1);
      this.nonce += 1n;
      this.rows.unshift({
        tx_id: tx.id, tx_type: 'Transfer', block_height: this.height, direction: 'sent',
        from: sender.address, to: tx.to, amount_base_units: tx.amount,
      });
    }
  }
  restart() {
    this.waiting = [];
  }
  get paidToBob() {
    return this.rows.filter((row) => row.to === bob).length;
  }

  fetch = async (input, init = {}) => {
    const url = new URL(input);
    const method = init.method ?? 'GET';
    const fault = this.fault(method, url.pathname);
    if (fault instanceof Response) return fault;
    if (fault === 'down') throw new TypeError('fetch failed');
    const answer = this.answer(method, url, init.body);
    if (fault === 'lost') throw new TypeError('fetch failed');
    return answer;
  };
  answer(method, url, body) {
    const ok = (data, status = 200) => Response.json({ ok: true, data }, { status });
    const no = (status, code, message = code) =>
      Response.json({ ok: false, data: null, error: { code, message } }, { status });
    if (url.pathname === '/network/info') {
      return Response.json({
        chain_id: network.chainId, network_id: network.networkId, genesis_hash: '0x00', chain_height: this.height,
        sync_status: this.sync, transfer_fee: { base_units: '0' },
      });
    }
    if (url.pathname === `/addresses/${sender.address}`) return ok({ nonce: String(this.nonce), spendable_balance: '1000' });
    if (url.pathname === `/addresses/${sender.address}/transactions`) {
      const [offset, limit] = ['offset', 'limit'].map((key) => Number(url.searchParams.get(key)));
      const rows = this.rows.filter((row) => row.block_height >= this.windowStart);
      return ok({
        address: sender.address, transactions: rows.slice(offset, offset + limit), total_in_window: rows.length,
        window_start_height: this.windowStart,
      });
    }
    if (method === 'POST') {
      const tx = JSON.parse(body);
      this.posts.push(body);
      if (Date.now() - (this.seen.get(tx.nonce) ?? -Infinity) < 10 * MINUTE) return no(409, 'REPLAY_REJECTED');
      if (this.waiting.some((t) => t.nonce === tx.nonce)) {
        return no(400, 'TRANSACTION_REJECTED', 'Failed to add transaction: Launch protocol replay detected');
      }
      this.seen.set(tx.nonce, Date.now());
      const id = `tx-${++this.ids}`; // a new id each time, as the node makes it from the time too
      this.waiting.push({ to: tx.to, amount: String(tx.amount), nonce: tx.nonce, id });
      return ok({ accepted: true, tx_id: id }, 202);
    }
    if (url.pathname.endsWith('/status')) {
      const row = this.rows.find((r) => url.pathname.includes(`/${r.tx_id}/`));
      return ok(row ? { status: 'included', block_height: row.block_height } : { status: 'pending' });
    }
    return no(404, 'NOT_FOUND');
  }
}

let model;
let node;
beforeEach(() => {
  mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_800_000_000_000 });
  model = new ModelNode();
  node = new WrfcoinNode({ network, token: 'mock', fetch: model.fetch });
});
afterEach(() => mock.timers.reset());

/** Runs the clock in steps of one second until `promise` ends. `at` does things at given minutes. */
async function clock(promise, at = {}) {
  const start = Date.now();
  const todo = Object.entries(at).map(([minute, run]) => [Number(minute) * MINUTE, run]).sort((a, b) => a[0] - b[0]);
  let done = false;
  const end = promise.then((value) => ({ value }), (error) => ({ error })).finally(() => { done = true; });
  for (let steps = 0; !done; steps++) {
    assert.ok(steps < 20_000, 'never ended');
    for (let i = 0; i < 12; i++) await new Promise((resolve) => setImmediate(resolve));
    while (todo.length && Date.now() - start >= todo[0][0]) todo.shift()[1]();
    mock.timers.tick(1000);
  }
  const { value, error } = await end;
  if (error) throw error;
  return value;
}
const signed = async (amount = 5n) => node.sign(await node.quote(sender.address, bob, amount), sender);
const lostAnswer = async (transfer) => {
  model.fault = (method) => (method === 'POST' ? 'lost' : undefined);
  await assert.rejects(node.submit(transfer), (e) => e instanceof SubmitUncertainError && e.signed === transfer);
  model.fault = () => undefined;
};
/** Nothing but the one signed transfer was ever posted. */
const onlyPosted = (transfer, times) => {
  assert.equal(new Set(model.posts).size, 1);
  assert.equal(JSON.parse(model.posts[0]).auth_signature, transfer.auth_signature);
  if (times !== undefined) assert.equal(model.posts.length, times);
};

test('the first copy is still waiting: a repeat is refused, and the block settles it once', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  const result = await clock(node.settle(transfer), { 1: () => model.mine() });
  assert.deepEqual(result, { state: 'included', txId: 'tx-1', blockHeight: 101 });
  onlyPosted(transfer, 2);
  assert.equal(model.paidToBob, 1);
});

test('the post never arrived: settle posts it', async () => {
  const transfer = await signed();
  model.fault = (method) => (method === 'POST' ? 'down' : undefined);
  await assert.rejects(node.submit(transfer), SubmitUncertainError);
  model.fault = () => undefined;
  assert.equal((await clock(node.settle(transfer), { 1: () => model.mine() })).state, 'included');
  onlyPosted(transfer, 1);
});

test('REPLAY_REJECTED can mean another transfer: it is not reported as paid', async () => {
  const transfer = await signed();
  model.other();
  await assert.rejects(node.submit(transfer), (e) => e instanceof SubmitUncertainError && e.cause.code === 'REPLAY_REJECTED');
  assert.deepEqual(await clock(node.settle(transfer), { 1: () => model.mine() }), { state: 'replaced' });
  assert.equal(model.paidToBob, 0);
  onlyPosted(transfer);
});

test('the node restarted and forgot it: the same transfer is posted again once the node takes it', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  model.restart();
  const result = await clock(node.settle(transfer), { 5: () => model.mine(), 12: () => model.mine() });
  assert.equal(result.state, 'included');
  assert.equal(result.blockHeight, 102);
  onlyPosted(transfer, 3);
  assert.equal(model.paidToBob, 1);
});

test('after 10 minutes the first copy still waits: the refusal of the repeat is not a refusal of the transfer', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  mock.timers.tick(11 * MINUTE);
  await assert.rejects(node.submit(transfer), (e) => e instanceof SubmitUncertainError && e.cause.status === 400);
  const result = await clock(node.settle(transfer), { 1: () => { model.mine(); model.mine(); } });
  assert.equal(result.state, 'included');
  assert.equal(model.paidToBob, 1);
  onlyPosted(transfer, 3);
});

test('a used nonce is never posted again', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  model.mine();
  mock.timers.tick(11 * MINUTE);
  assert.equal((await clock(node.settle(transfer))).state, 'included');
  onlyPosted(transfer, 1);
});

test('an older equal payment is not taken for this one', async () => {
  model.other({ to: bob });
  model.mine();
  const transfer = await signed();
  model.other();
  model.mine();
  assert.deepEqual(await clock(node.settle(transfer)), { state: 'replaced' });

  // Without the height of the quote it cannot be told apart, and settle says so.
  const { quoted_at_height: _, ...offline } = transfer;
  const result = await clock(node.settle(offline));
  assert.equal(result.state, 'unclear');
  assert.deepEqual(result.candidates.map((row) => row.block_height), [101]);
});

test('blocks the node no longer has: unclear, not "not paid"', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  model.mine();
  model.height = 5000;
  model.windowStart = 4000;
  assert.deepEqual(await clock(node.settle(transfer)), { state: 'unclear', candidates: [] });
});

test('history one block behind the nonce: read again, not called "replaced"', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  model.mine();
  const rows = model.rows;
  model.rows = [];
  const result = await clock(node.settle(transfer), { 2: () => { model.rows = rows; } });
  assert.deepEqual(result, { state: 'included', txId: 'tx-1', blockHeight: 101 });

  model.rows = [];
  assert.deepEqual(await clock(node.settle(transfer)), { state: 'unclear', candidates: [] });
  onlyPosted(transfer, 1);
});

test('a number once seen as used is not posted again when an older answer follows', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  model.mine();
  const rows = model.rows;
  model.rows = [];
  const result = await clock(node.settle(transfer), {
    1: () => { model.nonce = 7n; }, 12: () => { model.nonce = 8n; model.rows = rows; },
  });
  assert.equal(result.state, 'included');
  onlyPosted(transfer, 1);
});

test('a block between the two reads of a quote does not hide a missing payment', async () => {
  model.other();
  model.fault = (_, path) => {
    // The other transfer is mined after the first read of the quote, whichever that is.
    if (/^\/(network|addresses)/.test(path) && ++reads === 2) model.mine();
  };
  let reads = 0;
  const transfer = await signed();
  model.fault = () => undefined;
  await lostAnswer(transfer);
  model.mine();
  model.rows = model.rows.filter((row) => row.to !== bob);
  assert.equal((await clock(node.settle(transfer))).state, 'unclear');
});

test('the history is read to the end', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  model.mine();
  for (let i = 0; i < 250; i++) { model.other({ amount: '1' }); model.mine(); }
  assert.deepEqual(await clock(node.settle(transfer)), { state: 'included', txId: 'tx-1', blockHeight: 101 });
});

test('failed reads, a rate limit and a syncing node do not stop it', async () => {
  const transfer = await signed();
  let calls = 0;
  const limited = () => Response.json({ ok: false, error: { code: 'RATE_LIMITED', message: 'm' } }, { status: 429 });
  model.fault = (method) => {
    calls += 1;
    if (calls < 3) return 'down';
    if (calls < 6) return new Response('<html>', { status: 502 });
    return calls < 9 || (method === 'POST' && calls < 14) ? limited() : undefined;
  };
  const result = await clock(node.settle(transfer), {
    2: () => { model.sync = 'syncing'; }, 3: () => { model.sync = 'synced'; }, 6: () => model.mine(),
  });
  assert.equal(result.state, 'included');
  onlyPosted(transfer, 1);
});

test('out of time is not failure: the transfer comes back with the reason', async () => {
  const transfer = await signed();
  model.fault = (method) =>
    method === 'POST'
      ? Response.json({ ok: false, error: { code: 'TRANSACTION_REJECTED', message: 'm' } }, { status: 400 })
      : undefined;
  await assert.rejects(clock(node.settle(transfer, { timeoutMs: 5 * MINUTE })), (error) => {
    assert.ok(error instanceof NotSettledYetError);
    assert.equal(error.signed, transfer);
    assert.equal(error.cause.code, 'TRANSACTION_REJECTED');
    return true;
  });
});

test('a refused token and another chain stop it at once', async () => {
  const transfer = await signed();
  model.fault = (_, path) =>
    path.startsWith('/addresses/')
      ? Response.json({ ok: false, error: { code: 'FORBIDDEN', message: 'm' } }, { status: 403 })
      : undefined;
  await assert.rejects(clock(node.settle(transfer)), (e) => e instanceof NodeApiError && e.status === 403);
  const wrong = new WrfcoinNode({ network: { ...network, chainId: 'other' }, token: 'mock', fetch: model.fetch });
  await assert.rejects(clock(wrong.settle(transfer)), WrongNetworkError);
  assert.equal(model.posts.length, 0);
});

test('a second transfer waits until the first is in a block', async () => {
  const transfer = await signed();
  await lostAnswer(transfer);
  await assert.rejects(signed(6n), (e) => e instanceof TransferPendingError && e.signed === transfer);
  model.mine();
  assert.equal((await node.quote(sender.address, bob, 6n)).nonce, 8n);
});

test('a refused transfer does not block the next one', async () => {
  const transfer = await signed();
  model.fault = (method) =>
    method === 'POST'
      ? Response.json({ ok: false, error: { code: 'TRANSACTION_REJECTED', message: 'm' } }, { status: 400 })
      : undefined;
  await assert.rejects(node.submit(transfer), NodeApiError);
  assert.equal((await node.quote(sender.address, bob, 6n)).nonce, 7n);
});

test('a node that is catching up gives no quote and says why', async () => {
  model.sync = 'syncing';
  await assert.rejects(signed(), (e) => e instanceof NodeSyncingError && /catching up/.test(e.message));
});

test('waitForInclusion outlives single errors and rate limits', async () => {
  const { tx_id } = await node.submit(await signed());
  let calls = 0;
  model.fault = () => [undefined, 'down', new Response('', { status: 502 }), new Response('', { status: 429 })][++calls];
  assert.equal((await clock(node.waitForInclusion(tx_id), { 1: () => model.mine() })).block_height, 101);
  assert.ok(calls > 3);
  model.fault = () => new Response('', { status: 429 });
  await assert.rejects(clock(node.waitForInclusion(tx_id)), (e) => e instanceof NotIncludedYetError && e.cause.status === 429);
});
