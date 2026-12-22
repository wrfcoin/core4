# WRFCoin node kit for TypeScript

Read a WRFCoin node, and send WRF signed with your own key on your own machine. Works in Node 20+.
Testnet software. Not published to npm and not audited; build it from this folder.

```sh
cd sdks/typescript && npm ci && npm run build
```

## You need a node

The kit talks to a node's own API (`launch_api`), at `http://127.0.0.1:8556` unless you say otherwise.
It does not talk to the website. Run your own node for testnet 888; blocks, network state and forecasts
then need no token. For the rest, set tokens on your node and pass one here:

| What | Token |
|---|---|
| `networkInfo` `blocks` `block` `commitStatus` `forecastStatus` `forecastBucket` `forecastRecord` | none |
| `account` `station` `observations` `commitStatuses` `transactionStatus` | `WRFCOIN_READER_TOKEN` |
| `quote` `submit` `waitForInclusion` | `WRFCOIN_CONTRIBUTOR_TOKEN` (it can read too) |

A token opens your node, not your money: a transfer moves only with the sender's signature.

## Read

```ts
import { TESTNET_888, WrfcoinNode } from '@wrfcoin/node-sdk';

const node = new WrfcoinNode({ network: TESTNET_888 });
console.log((await node.networkInfo()).chain_height);
console.log((await node.blocks(5)).blocks);
```

A node allows about 100 reads a minute from one address.

## Send

```ts
import { Account, TESTNET_888, WrfcoinNode, formatWrf, parseWrf } from '@wrfcoin/node-sdk';

const node = new WrfcoinNode({ network: TESTNET_888, token: process.env.WRFCOIN_CONTRIBUTOR_TOKEN! });
const account = Account.fromRecoveryPhrase(process.env.WRFCOIN_PHRASE!);

const quote = await node.quote(account.address, '0x…', parseWrf('1.5'));
console.log(`Send ${formatWrf(quote.amount)} WRF, fee ${formatWrf(quote.fee)} WRF?`); // ask the user here
const signed = node.sign(quote, account);
const { tx_id } = await node.submit(signed);
const { block_height } = await node.waitForInclusion(tx_id);
```

- `quote` refuses a node on another chain or genesis, so a testnet program cannot sign for another network.
- The phrase opens the same account as the WRFCoin web and phone wallets. It is never sent anywhere.
- `submit` succeeding means "in this node's mempool". Only `waitForInclusion` means "in a block".
- On `SubmitUncertainError`, submit the **same** `signed` again. The nonce makes sure it can pay only once;
  `REPLAY_REJECTED` then means the first one arrived. Signing a new transfer instead could pay twice.
- To sign on an offline machine, use `signTransfer` with the nonce and fee you read elsewhere.
- Accounts protected by a security key, or upgraded to a post-quantum key, cannot send with this kit yet; the
  node answers `SECURITY_KEY_REQUIRED` or `TAGGED_KEY_REQUIRED`. Passkey accounts have no recovery phrase and
  cannot be opened here.

## How it stays right

`docs/api/launch-api.openapi.yaml` describes the node. CI asks the real node handlers for their answers, checks
them against that file, generates `src/api-types.ts` from it, and runs these tests against the same answers.
Signatures are compared byte for byte with core4's golden vectors.

`node test/e2e-local-node.mjs <launch_api binary>` does a real send on a throwaway local chain.
