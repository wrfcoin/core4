// contract-fixtures/node-kit-cases.json: the refusals every kit shares.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { test } from 'node:test';
import { inspect } from 'node:util';
import {
  Account, NodeApiError, SubmitUncertainError, WrfcoinNode, formatWrf, parseWrf, signTransfer, transferBody,
} from '../dist/index.js';
import { TOKENS, captured, fixture, startMockNode } from './mock-node.mjs';

const cases = fixture('node-kit-cases.json');
const vector = fixture('transparent-transfer-auth-vector-777.json');
const { from, to } = vector.case;
const network = { chainId: '777', networkId: 'testnet' };
const sender = Account.fromRecoveryPhrase(vector.signer.mnemonic);
const sign = (amount = BigInt(vector.case.amount)) =>
  signTransfer({ network, from, to, amount, nonce: BigInt(vector.case.nonce) }, sender);
/** Everything a program could print of an error, causes included. */
const printed = (error) => inspect(error, { depth: 10, showHidden: true });

async function answering(override, run) {
  const mock = await startMockNode(override);
  try {
    return await run(new WrfcoinNode({ network, baseUrl: mock.baseUrl, token: TOKENS.contributor }), mock);
  } finally {
    await mock.close();
  }
}

test('a token that cannot be a header is refused at once, and never repeated', () => {
  for (const token of cases.tokens.accepted) new WrfcoinNode({ network, token });
  for (const token of cases.tokens.refused) {
    assert.throws(() => new WrfcoinNode({ network, token }), (error) => {
      assert.match(error.message, /plain characters/);
      if (token.trim()) assert.ok(!printed(error).includes(token.trim().split(/[\s\0]/)[0]), JSON.stringify(token));
      return true;
    });
  }
});

test('no error of a refused or failed request holds the token', async () => {
  const token = 'mock-token-never-shown';
  const nobody = await startMockNode();
  await nobody.close();
  const node = new WrfcoinNode({ network, token, baseUrl: nobody.baseUrl });
  for (const call of [() => node.account(from), () => node.submit(sign())]) {
    await assert.rejects(call, (error) => !printed(error).includes(token));
  }
  await answering(undefined, async (_, mock) => {
    const other = new WrfcoinNode({ network, token, baseUrl: mock.baseUrl });
    await assert.rejects(other.account(from), (error) => error instanceof NodeApiError && !printed(error).includes(token));
  });
});

test('addresses: https or this computer with a token, never a login in the address', () => {
  const { accepted_with_token, refused_with_token, refused_always, login_parts } = cases.base_urls;
  for (const baseUrl of accepted_with_token) new WrfcoinNode({ network, baseUrl, token: 'mock' });
  for (const baseUrl of refused_with_token) {
    assert.throws(() => new WrfcoinNode({ network, baseUrl, token: 'mock' }), /plain http/, baseUrl);
    assert.throws(() => new WrfcoinNode({ network, baseUrl, token: 'mock', allowInsecureToken: true }), /plain http/);
  }
  for (const baseUrl of refused_always) assert.throws(() => new WrfcoinNode({ network, baseUrl }), TypeError, baseUrl);
  const { scheme, user, word, host } = login_parts;
  for (const login of [`${user}:${word}`, user, `:${word}`]) {
    assert.throws(() => new WrfcoinNode({ network, baseUrl: [scheme, login, '@', host].join('') }), (error) => {
      assert.match(error.message, /user name or password/);
      return !printed(error).includes(word) && !printed(error).includes(user);
    });
  }
});

test('a node on this computer is not asked through a proxy', () => {
  const saved = { ...process.env };
  const flags = [...process.execArgv];
  try {
    Object.assign(process.env, { NODE_USE_ENV_PROXY: '1', HTTP_PROXY: 'http://proxy.example:3128', NO_PROXY: '' });
    assert.throws(() => new WrfcoinNode({ network }), /proxy/);
    new WrfcoinNode({ network, baseUrl: 'https://node.example' });
    process.env.NO_PROXY = 'localhost,127.0.0.1';
    new WrfcoinNode({ network });
    delete process.env.NODE_USE_ENV_PROXY;
    process.env.NO_PROXY = '';
    new WrfcoinNode({ network });
    process.env.NODE_OPTIONS = '--use-env-proxy';
    assert.throws(() => new WrfcoinNode({ network }), /proxy/);
    delete process.env.NODE_OPTIONS;
    process.execArgv.push('--use-env-proxy');
    assert.throws(() => new WrfcoinNode({ network }), /proxy/);
  } finally {
    process.execArgv.splice(0, Infinity, ...flags);
    for (const key of ['NODE_USE_ENV_PROXY', 'HTTP_PROXY', 'NO_PROXY', 'NODE_OPTIONS']) {
      if (saved[key] === undefined) delete process.env[key];
      else process.env[key] = saved[key];
    }
  }
});

test('amounts are exact up to 64 bits', () => {
  for (const [text, units] of cases.wrf_amounts.accepted) {
    assert.equal(parseWrf(text), BigInt(units));
    assert.equal(parseWrf(formatWrf(BigInt(units))), BigInt(units));
  }
  for (const text of cases.wrf_amounts.refused) assert.throws(() => parseWrf(text), text);
  for (const units of cases.transfer_amounts.accepted) {
    const signed = sign(BigInt(units));
    // The digits on the wire, not what a JavaScript number would make of them.
    assert.match(transferBody(JSON.parse(JSON.stringify(signed))), new RegExp(`,"amount":${units}[,}]`));
  }
  for (const units of cases.transfer_amounts.refused) assert.throws(() => sign(BigInt(units)), RangeError, units);
});

test('a nonce, balance or fee the node leaves out is an error, not 0', async () => {
  const account = captured('account').body;
  const info = captured('network info').body;
  const quoteWith = (field, value) => {
    const [a, i] = [structuredClone(account), structuredClone(info)];
    if (field === 'fee') i.transfer_fee.base_units = value;
    else a.data[field] = value;
    const override = ({ url }) =>
      url === '/network/info' ? { status: 200, body: i } : url === `/addresses/${from}` ? { status: 200, body: a } : undefined;
    return answering(override, (node) => node.quote(from, to, 1n));
  };
  for (const text of cases.node_integers.accepted) assert.equal((await quoteWith('nonce', text)).nonce, BigInt(text));
  for (const field of ['nonce', 'spendable_balance', 'fee']) {
    for (const value of [...cases.node_integers.refused, undefined]) {
      await assert.rejects(quoteWith(field, value), (e) => e.code === 'BAD_RESPONSE', `${field} ${JSON.stringify(value)}`);
    }
  }
});

test("only the node's own refusal is a refusal; everything else is uncertain and gives the transfer back", async () => {
  for (const [kind, answers] of [['refused', cases.submit_answers.refused], ['uncertain', cases.submit_answers.uncertain]]) {
    for (const answer of [...answers, ...(kind === 'uncertain' ? ['drop'] : [])]) {
      await answering(({ method }) => (method === 'POST' ? answer : undefined), async (node, mock) => {
        const signed = sign();
        const label = `${kind} ${JSON.stringify(answer)}`;
        await assert.rejects(node.submit(signed), (error) => {
          if (kind === 'refused') return error instanceof NodeApiError && error.code === answer.body.error.code;
          return error instanceof SubmitUncertainError && error.signed === signed && !/again/.test(error.message);
        }, label);
        assert.equal(mock.requests.length, 1, label);
      });
    }
  }
});

test('settle: "replaced" only when the history accounts for every used number', async () => {
  const { nonce, amount, cases: settles } = cases.settle;
  const address = { sender: from, recipient: to, other: '0x' + 'e'.repeat(40) };
  // A node before TRANSACTION_ALREADY_PENDING sends rows without `nonce`.
  const runs = settles.flatMap((settle) => [settle, { ...settle, name: `${settle.name}, with nonce`, extra: { nonce: '7' } }]);
  for (const { name, quoted_at_height, account_nonce, histories, expect, extra } of runs) {
    let reads = 0;
    const account = structuredClone(captured('account').body);
    account.data.nonce = account_nonce;
    const override = ({ url }) => {
      if (url === `/addresses/${from}`) return { status: 200, body: account };
      if (!url.startsWith(`/addresses/${from}/transactions`)) return undefined;
      const rows = histories[Math.min(reads++, histories.length - 1)].map((row) => ({
        tx_id: row.id, tx_type: row.type, block_height: row.block_height, from: address[row.from] ?? null,
        to: address[row.to] ?? null, amount_base_units: row.amount, ...extra,
      }));
      return { status: 200, body: { ok: true, data: { address: from, transactions: rows, window_start_height: 1 } } };
    };
    await answering(override, async (node, mock) => {
      const transfer = { network, from, to, amount: BigInt(amount), nonce: BigInt(nonce) };
      const signed = signTransfer(transfer, sender, 0n, quoted_at_height ?? undefined);
      assert.equal((await node.settle(signed, { timeoutMs: 60, pollMs: 10 })).state, expect, name);
      assert.ok(mock.requests.every((request) => request.method === 'GET'), name);
    });
  }
});

test('a transfer saved by any kit is written the same way and settled here', async () => {
  for (const { name, amount, nonce, fee, quoted_at_height, post, settles_as, saved_by } of fixture('node-kit-saved-transfers.json').cases) {
    const transfer = { network, from, to, amount: BigInt(amount), nonce: BigInt(nonce) };
    const signed = signTransfer(transfer, sender, fee === null ? undefined : BigInt(fee), quoted_at_height ?? undefined);
    assert.equal(JSON.stringify(signed), saved_by.typescript, name);
    assert.deepEqual(Object.keys(saved_by).sort(), ['python', 'rust', 'typescript']);
    for (const [kit, text] of Object.entries(saved_by)) {
      const posts = [];
      const answer = (url, init) => {
        const path = new URL(url).pathname;
        if (init.method === 'POST') {
          posts.push(init.body); // the text: a parsed amount would not be exact here
          return captured('transfer').body;
        }
        if (path === '/network/info') return captured('network info').body;
        if (path === `/addresses/${from}`) {
          const { body } = captured('account');
          body.data.nonce = String(BigInt(nonce) + BigInt(posts.length));
          return body;
        }
        const { body } = captured('address transactions');
        Object.assign(body.data.transactions[0], { block_height: 101, to, amount_base_units: amount });
        return body;
      };
      const node = new WrfcoinNode({ network, token: 'mock', fetch: async (url, init) => Response.json(answer(url, init)) });
      const result = await node.settle(JSON.parse(text), { timeoutMs: 5000, pollMs: 1 });
      assert.equal(result.state, settles_as, `${name}, saved by ${kit}`);
      assert.deepEqual(posts, [post], `${name}, saved by ${kit}`);
    }
  }
});

test('a height that is no height is refused, from the node and in a saved transfer', async () => {
  for (const height of cases.settle.refused_heights) {
    const info = { ...captured('network info').body, chain_height: height };
    const override = ({ url }) => (url === '/network/info' ? { status: 200, body: info } : undefined);
    await answering(override, (node) =>
      assert.rejects(node.quote(from, to, 1n), (e) => e.code === 'BAD_RESPONSE', JSON.stringify(height)));
    await answering(undefined, async (node, mock) => {
      const saved = { ...sign(), quoted_at_height: height };
      await assert.rejects(node.settle(saved, { timeoutMs: 0 }), TypeError, JSON.stringify(height));
      assert.equal(mock.requests.length, 0);
    });
  }
});

test('a redirect is followed by neither the token nor the transfer', async () => {
  let reached = 0;
  const target = createServer((_, res) => { reached += 1; res.end('{}'); });
  await new Promise((resolve) => target.listen(0, '127.0.0.1', resolve));
  try {
    for (const status of cases.submit_answers.redirects) {
      const source = createServer((_, res) => {
        res.writeHead(status, { location: `http://127.0.0.1:${target.address().port}/` }).end();
      });
      await new Promise((resolve) => source.listen(0, '127.0.0.1', resolve));
      const node = new WrfcoinNode({ network, token: 'mock', baseUrl: `http://127.0.0.1:${source.address().port}` });
      await assert.rejects(node.account(from));
      await assert.rejects(node.submit(sign()), SubmitUncertainError);
      source.close().closeAllConnections();
    }
    assert.equal(reached, 0);
  } finally {
    target.close().closeAllConnections();
  }
});
