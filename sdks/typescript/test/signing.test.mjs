import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  Account, TESTNET_888, addressFromPublicKey, formatWrf, newRecoveryPhrase, parseWrf, signTransfer, transferMessage,
} from '../dist/index.js';
import { fixture } from './mock-node.mjs';

const hex = (bytes) => Buffer.from(bytes).toString('hex');
const root = new URL('../../../', import.meta.url);
const golden = JSON.parse(
  readFileSync(new URL('shared-protocol/tests/fixtures/golden/signing_preimage_v2.json', root), 'utf8'),
);
const vector = fixture('transparent-transfer-auth-vector-777.json');
const wallet = fixture('wallet-key-scheme-vector.json');
const network = (input) => ({ chainId: input.chain_id, networkId: input.network_id });
const transferOf = (input) => ({
  network: network(input), from: input.from, to: input.to, amount: BigInt(input.amount), nonce: BigInt(input.nonce),
});

test("core4's golden transfer case: same bytes, same signature, and a changed field changes both", () => {
  assert.match(golden.schema, /^wrfcoin\.signing-preimage-v2\.golden\/4$/);
  const item = golden.cases.find((c) => c.kind === 'transparent_transfer_authorization_v2');
  const account = Account.fromSecretHex(item.signer_secret_hex);
  assert.equal(account.publicKey, item.signer_public_key_hex);
  const message = transferMessage(transferOf(item.input));
  assert.equal(hex(message), item.preimage_hex);
  assert.equal(account.sign(message), item.signature_hex);
  const tampered = transferMessage(transferOf(item.tampered_input));
  assert.notEqual(hex(tampered), item.preimage_hex);
  assert.notEqual(account.sign(tampered), item.signature_hex);
});

test('the wallet vector: the phrase opens the same account as the WRFCoin wallets', () => {
  const account = Account.fromRecoveryPhrase(`  ${wallet.mnemonic.toUpperCase()} `, wallet.passphrase);
  assert.equal(account.publicKey, wallet.ed25519_public_key_hex);
  assert.equal(account.address, wallet.address);
});

test('the published chain-777 vector: the kit builds the body the node test admits', () => {
  const account = Account.fromRecoveryPhrase(vector.signer.mnemonic);
  const transfer = transferOf(vector.case);
  assert.equal(hex(transferMessage(transfer)), vector.case.preimage_hex);
  assert.deepEqual(signTransfer(transfer, account), {
    from: vector.case.from,
    to: vector.case.to,
    amount: vector.case.amount,
    nonce: String(vector.case.nonce),
    transparent_opt_out: true,
    auth_pubkey: vector.signer.ed25519_public_key_hex,
    auth_signature: vector.case.signature_hex,
  });
});

test('a signature is bound to its chain', () => {
  const transfer = transferOf(vector.case);
  assert.notEqual(hex(transferMessage({ ...transfer, network: TESTNET_888 })), vector.case.preimage_hex);
});

test('the 888 pin is the one the Windows node ships', () => {
  const conf = readFileSync(new URL('packaging/windows/chain-888.conf', root), 'utf8');
  const value = (key) => new RegExp(`^${key}=(.*)$`, 'm').exec(conf)[1].trim();
  assert.deepEqual({ ...TESTNET_888 }, {
    chainId: value('WRFCOIN_CHAIN_ID'),
    networkId: value('WRFCOIN_NETWORK_ID'),
    genesisHash: value('WRFCOIN_GENESIS_HASH'),
  });
});

test('refuses what would sign something else than the caller meant', () => {
  const account = Account.fromRecoveryPhrase(vector.signer.mnemonic);
  const transfer = transferOf(vector.case);
  const bad = (change) => () => signTransfer({ ...transfer, ...change }, account);
  assert.throws(bad({ amount: 0n }), RangeError);
  assert.throws(bad({ amount: -1n }), RangeError);
  assert.throws(bad({ amount: 2n ** 53n }), RangeError);
  assert.throws(bad({ nonce: 2n ** 64n }), RangeError);
  assert.throws(bad({ nonce: -1n }), RangeError);
  assert.throws(bad({ to: transfer.to.slice(2) }), TypeError);
  assert.throws(bad({ to: `0x${'A'.repeat(40)}` }), TypeError);
  assert.throws(bad({ from: transfer.to }), /not the sender/);
});

test('refuses a mistyped phrase, and a destroyed account no longer signs', () => {
  assert.throws(() => Account.fromRecoveryPhrase(wallet.mnemonic.replace('about', 'abandon')), TypeError);
  const phrase = newRecoveryPhrase();
  const account = Account.fromRecoveryPhrase(phrase);
  assert.equal(account.address, addressFromPublicKey(Buffer.from(account.publicKey, 'hex')));
  assert.ok(!JSON.stringify(account).includes(phrase));
  account.destroy();
  assert.throws(() => account.sign(new Uint8Array()), /destroyed/);
});

test('amounts are exact', () => {
  assert.equal(parseWrf('1.5'), 150_000_000n);
  assert.equal(parseWrf('0.00000001'), 1n);
  assert.equal(parseWrf('21000000'), 2_100_000_000_000_000n);
  for (const text of ['', '1.', '.5', '1.123456789', '-1', '1e3', '1,5', ' 1']) {
    assert.throws(() => parseWrf(text), TypeError, text);
  }
  for (const text of ['0', '1', '1.5', '0.00000001', '21000000']) assert.equal(formatWrf(parseWrf(text)), text);
});
