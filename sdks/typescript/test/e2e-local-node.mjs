// A real send on a throwaway chain: starts `launch_api` with an empty data folder and new
// random keys, and drives it only through the kit.
//
//   npm run build && node test/e2e-local-node.mjs <path to launch_api>
//
// Loopback only, no peers. Not part of `npm test`: it needs a built node.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { mkdtempSync, openSync, readFileSync, rmSync } from 'node:fs';
import { request } from 'node:http';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Account, NodeApiError, WrfcoinNode, WrongNetworkError, parseWrf } from '../dist/index.js';

const binary = process.argv[2];
assert.ok(binary, 'usage: e2e-local-node.mjs <path to launch_api>');
const freePort = () =>
  new Promise((resolve) => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
const hex = () => randomBytes(32).toString('hex');
// An identity no real chain uses, so nothing signed here is valid anywhere else.
const network = { chainId: 'sdk-e2e', networkId: 'local' };
// Alice produces the blocks, so the block rewards fund her.
const aliceSecret = hex();
const [alice, bob, eve] = [aliceSecret, hex(), hex()].map((secret) => Account.fromSecretHex(secret));
const [operatorToken, contributorToken] = [hex(), hex()];
const port = await freePort();
const baseUrl = `http://127.0.0.1:${port}`;
const dir = mkdtempSync(join(tmpdir(), 'wrfcoin-sdk-e2e-'));
const log = join(dir, 'node.log');
const out = openSync(log, 'w');

const child = spawn(binary, [], {
  cwd: dir,
  stdio: ['ignore', out, out],
  env: {
    PATH: process.env.PATH,
    HOME: dir,
    RUST_LOG: 'info',
    WRFCOIN_API_HOST: '127.0.0.1',
    WRFCOIN_API_PORT: String(port),
    WRFCOIN_P2P_ENABLED: 'false',
    WRFCOIN_DATA_DIR: join(dir, 'data'),
    ALLOW_UNENCRYPTED_STORAGE: 'true',
    WRFCOIN_CHAIN_ID: network.chainId,
    WRFCOIN_NETWORK_ID: network.networkId,
    WRFCOIN_MIN_WORK_FACTOR: '0',
    WRFCOIN_OPERATOR_TOKEN: operatorToken,
    WRFCOIN_CONTRIBUTOR_TOKEN: contributorToken,
    WRFCOIN_PRODUCER_SIGNER_PRIVATE_KEY: aliceSecret,
    WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS: alice.publicKey,
    WRFCOIN_GENESIS_PRODUCER_SET: JSON.stringify({
      version: 1,
      members: [{ producer_id: 'sdk-e2e', payout_address: alice.address, public_key: alice.publicKey }],
    }),
    WRFCOIN_GENESIS_ORACLE_SET: 'none',
  },
});

// `/blocks/mine` is an operator route. The node refuses those from anything that looks like a
// browser, and Node's `fetch` sends `Sec-Fetch-Mode`; plain http does not. The kit uses no such route.
const mine = async () => {
  const [status, body] = await new Promise((resolve, reject) => {
    const headers = { authorization: `Bearer ${operatorToken}`, 'content-type': 'application/json' };
    request(`${baseUrl}/blocks/mine`, { method: 'POST', headers }, async (response) => {
      let text = '';
      for await (const chunk of response) text += chunk;
      resolve([response.statusCode, text]);
    })
      .on('error', reject)
      .end(JSON.stringify({ miner_address: alice.address }));
  });
  assert.equal(status, 201, body);
};

try {
  const node = new WrfcoinNode({ network, baseUrl, token: contributorToken });
  for (let tries = 0; ; tries++) {
    try {
      await node.networkInfo();
      break;
    } catch (error) {
      if (child.exitCode !== null || tries > 120) throw error;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }
  await mine();
  const start = await node.account(alice.address);
  console.log('block 1 mined; sender has', start.spendable_balance, 'base units, nonce', start.nonce);

  const amount = parseWrf('1.5');
  const quote = await node.quote(alice.address, bob.address, amount);
  const signed = node.sign(quote, alice);

  await assert.rejects(node.submit({ ...signed, to: eve.address }), (e) => e.code === 'AUTHORIZATION_INVALID');
  const elsewhere = node.sign({ ...quote, network: { ...network, chainId: '888' } }, alice);
  await assert.rejects(node.submit(elsewhere), (e) => e.code === 'AUTHORIZATION_INVALID');
  const wrong = new WrfcoinNode({ network: { ...network, chainId: '888' }, baseUrl, token: contributorToken });
  await assert.rejects(wrong.quote(alice.address, bob.address, amount), WrongNetworkError);
  console.log('refused: a changed recipient, a signature for chain 888, a node on another chain');

  const { tx_id: txId } = await node.submit(signed);
  assert.equal((await node.transactionStatus(txId)).status, 'pending');
  await assert.rejects(node.submit(signed), (e) => e instanceof NodeApiError && e.code === 'REPLAY_REJECTED');
  await mine();
  const status = await node.waitForInclusion(txId, { timeoutMs: 5000, pollMs: 200 });
  console.log('transfer', txId, 'included in block', status.block_height);

  const [sender, recipient] = [await node.account(alice.address), await node.account(bob.address)];
  assert.equal(BigInt(recipient.spendable_balance), amount);
  // Alice also earned the reward of the block that carried her transfer.
  const reward = BigInt(sender.earned_balance_total) - BigInt(start.earned_balance_total);
  assert.equal(BigInt(sender.balance), BigInt(start.balance) + reward - amount - quote.fee);
  assert.equal(BigInt(sender.nonce), quote.nonce + 1n);
  await assert.rejects(node.submit(signed), (e) => e instanceof NodeApiError && e.code === 'REPLAY_REJECTED');
  await mine();
  assert.equal(BigInt((await node.account(bob.address)).spendable_balance), amount, 'a replay paid nothing');

  // The recipient can spend what it received.
  const back = node.sign(await node.quote(bob.address, alice.address, 1n), bob);
  const reply = await node.submit(back);
  await mine();
  await node.waitForInclusion(reply.tx_id, { timeoutMs: 5000, pollMs: 200 });
  assert.equal((await node.block(4)).height, 4);
  console.log('PASS: balances, nonce and replay refusal match; the recipient spent too');
} catch (error) {
  console.error(readFileSync(log, 'utf8').split('\n').slice(-25).join('\n'));
  throw error;
} finally {
  child.kill('SIGTERM');
  await new Promise((resolve) => (child.exitCode !== null ? resolve() : child.once('exit', resolve)));
  rmSync(dir, { recursive: true, force: true });
}
