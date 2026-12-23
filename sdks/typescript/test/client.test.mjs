import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  Account, NodeApiError, NotIncludedYetError, WrfcoinNode, WrongNetworkError,
} from '../dist/index.js';
import { TOKENS, captured, fixture, startMockNode } from './mock-node.mjs';

const vector = fixture('transparent-transfer-auth-vector-777.json');
const { from, to } = vector.case;
const amount = BigInt(vector.case.amount);
const network = { chainId: '777', networkId: 'testnet' };
const sender = () => Account.fromRecoveryPhrase(vector.signer.mnemonic);

async function using(run, { token = TOKENS.contributor, override, ...options } = {}) {
  const mock = await startMockNode(override);
  try {
    return await run(new WrfcoinNode({ network, baseUrl: mock.baseUrl, token, ...options }), mock);
  } finally {
    await mock.close();
  }
}
const idFrom = (name) => captured(name).uri.split('/');

test('reads chain, blocks and forecasts without a token', () =>
  using(async (node, mock) => {
    assert.deepEqual(await node.networkInfo(), captured('network info').body);
    assert.deepEqual(await node.blocks(2), captured('blocks').body.data);
    assert.equal(mock.requests.at(-1).url, '/chain/blocks?limit=2');
    assert.deepEqual(await node.block(2), captured('block').body.data);
    assert.deepEqual(await node.commitStatus(idFrom('commit status').at(-2)), captured('commit status').body);
    assert.deepEqual(await node.forecastStatus(), captured('forecasts').body.data);
    assert.deepEqual(await node.forecastBucket(idFrom('forecast bucket').at(-1)), captured('forecast bucket').body.data);
    assert.deepEqual(await node.forecastRecord(idFrom('forecast record').at(-1)), captured('forecast record').body.data);
    assert.ok(mock.requests.every((r) => r.token === undefined));
  }, { token: '' }));

test('reads accounts, stations and observations with a Reader token', () =>
  using(async (node) => {
    assert.deepEqual(await node.account(from), captured('account').body.data);
    const station = captured('station').body;
    assert.deepEqual(await node.station(station.station_id), station);
    assert.deepEqual(await node.observations(station.station_id), captured('observations').body.data);
    assert.deepEqual(await node.commitStatuses(), captured('contribution statuses').body);
    assert.deepEqual(await node.addressTransactions(from, { limit: 5 }), captured('address transactions').body.data);
  }, { token: TOKENS.reader }));

test("a refusal carries the node's status and code", () =>
  using(async (node) => {
    await assert.rejects(node.account(from), (e) => e instanceof NodeApiError && e.status === 401 && e.code === 'UNAUTHORIZED');
    await assert.rejects(node.block(999), (e) => e instanceof NodeApiError && e.status === 404 && e.code === 'NOT_FOUND');
    await assert.rejects(node.commitStatus('none'), (e) => e instanceof NodeApiError && e.status === 404);
  }, { token: '' }));

test('quote, sign, submit and wait: the key and phrase never leave the process', () =>
  using(async (node, mock) => {
    const account = sender();
    const quote = await node.quote(from, to, amount);
    assert.equal(quote.nonce, BigInt(vector.case.nonce));
    const signed = node.sign(quote, account);
    assert.equal(signed.auth_signature, vector.case.signature_hex);
    const accepted = await node.submit(signed);
    assert.equal(accepted.accepted, true);
    // The mock serves the first captured status for this id, "pending".
    await assert.rejects(node.waitForInclusion(accepted.tx_id, { timeoutMs: 20, pollMs: 10 }), NotIncludedYetError);
    const posts = mock.requests.filter((r) => r.method === 'POST');
    assert.equal(posts.length, 1);
    assert.deepEqual(Object.keys(posts[0].body).sort(), [
      'amount', 'auth_pubkey', 'auth_signature', 'fee', 'from', 'nonce', 'to', 'transparent_opt_out',
    ]);
  }));

test('waitForInclusion returns the block once the node reports it', () => {
  let polls = 0;
  const override = ({ url }) =>
    /^\/transactions\/\w+\/status$/.test(url) && ++polls > 1 ? captured('transaction included') : undefined;
  return using(async (node) => {
    const txId = captured('transfer').body.data.tx_id;
    const status = await node.waitForInclusion(txId, { timeoutMs: 1000, pollMs: 1 });
    assert.equal(status.block_height, 3);
    assert.equal(polls, 2);
  }, { override });
});

test('a changed transfer is refused by the node', () =>
  using(async (node) => {
    const signed = node.sign(await node.quote(from, to, amount), sender());
    await assert.rejects(node.submit({ ...signed, amount: String(BigInt(signed.amount) + 1n) }), (e) => e.code === 'AUTHORIZATION_INVALID');
  }));

test('another chain or another genesis is refused before the account is read', async () => {
  for (const wrong of [
    { chainId: '888', networkId: 'testnet' },
    { chainId: '777', networkId: 'mainnet' },
    { ...network, genesisHash: '0'.repeat(64) },
  ]) {
    await using(async (node, mock) => {
      await assert.rejects(node.quote(from, to, amount), WrongNetworkError);
      assert.deepEqual(mock.requests.map((r) => r.url), ['/network/info']);
    }, { network: wrong });
  }
});

test('the fee counts toward the spendable balance', () => {
  const info = captured('network info').body;
  Object.assign(info.transfer_fee, { active: true, scheduled: true, base_units: '5000' });
  const override = ({ url }) => (url === '/network/info' ? { status: 200, body: info } : undefined);
  return using(async (node) => {
    const spendable = BigInt(captured('account').body.data.spendable_balance);
    assert.equal((await node.quote(from, to, spendable - 5000n)).fee, 5000n);
    await assert.rejects(node.quote(from, to, spendable - 4999n), /Not enough/);
  }, { override });
});
