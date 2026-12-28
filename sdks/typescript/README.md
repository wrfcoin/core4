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
| `account` `addressTransactions` `station` `observations` `commitStatuses` `transactionStatus` | `WRFCOIN_READER_TOKEN` |
| `quote` `submit` `settle` `waitForInclusion` | `WRFCOIN_CONTRIBUTOR_TOKEN` (it can read too) |

A token opens your node, not your money: a transfer moves only with the sender's signature. The kit sends it
over plain http only to this computer; for another machine use https or an SSH tunnel. Keep user names and
passwords out of `baseUrl`; the kit refuses them. If you run Node with `NODE_USE_ENV_PROXY=1` or `--use-env-proxy`,
put your node's host in `NO_PROXY`: otherwise your proxy would see the token, so the kit refuses to start.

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
import { createInterface } from 'node:readline/promises';
import { Writable } from 'node:stream';
import { Account, SubmitUncertainError, TESTNET_888, WrfcoinNode, formatWrf, parseWrf } from '@wrfcoin/node-sdk';

// Typed, not shown, and in no file, environment variable or shell history.
async function askHidden(question: string): Promise<string> {
  process.stdout.write(question);
  const silent = new Writable({ write: (_chunk, _encoding, done) => done() });
  const prompt = createInterface({ input: process.stdin, output: silent, terminal: true });
  try {
    return await prompt.question('');
  } finally {
    prompt.close();
    process.stdout.write('\n');
  }
}

const node = new WrfcoinNode({ network: TESTNET_888, token: process.env.WRFCOIN_CONTRIBUTOR_TOKEN! });
const account = Account.fromRecoveryPhrase(await askHidden('Recovery phrase: '));

const quote = await node.quote(account.address, '0x…', parseWrf('1.5'));
console.log(`Send ${formatWrf(quote.amount)} WRF, fee ${formatWrf(quote.fee)} WRF?`); // ask the user here
const signed = node.sign(quote, account); // holds no secret: save it before you submit
try {
  await node.submit(signed);
} catch (error) {
  if (!(error instanceof SubmitUncertainError)) throw error; // the node refused it
}
const result = await node.settle(signed);
```

| `settle` says | Meaning |
|---|---|
| `included` | Paid. The account's history shows it with its number. An older node does not show numbers; there it is a transfer with this sender, recipient and amount in a block made after the quote. |
| `replaced` | Not paid, and it never will be: the account's history shows that another transfer used its number. |
| `unclear` | Its number is used, but the node's history does not show by what: it is behind or shortened, or another kind of action used it. Look at the account before you pay again. |
| throws `NotSettledYetError` | Not in a block yet. It can still be paid: call `settle` with the same `signed` again. |

- **Never sign a new transfer because an answer was lost.** Both could be paid. Call `settle` with the one you
  have. It posts that same transfer again only while the account's number (nonce) is unused; the chain takes
  each number once, so it can pay only once.
- `REPLAY_REJECTED` does not mean "it arrived". The node only knows that it has seen this sender and number in
  the last 10 minutes, perhaps in another transfer. `submit` reports it as uncertain.
- `TRANSACTION_ALREADY_PENDING` means that this node still holds a transfer with this sender and number, yours or
  another, and it can still be paid. An older node says `TRANSACTION_REJECTED` with the words "replay detected" or
  "already in mempool" instead. `submit` reports both as uncertain.
- Accepted does not mean "will be paid" either: after 10 minutes the node also accepts a transfer whose number
  is used, and never puts it in a block. `settle` checks the number first.
- Point `baseUrl` at one node, not at a balancer. `settle` compares answers that must come from the same chain
  state; when they do not fit together it keeps reading until its time is up, then says `unclear`.
- A node older than `TRANSACTION_ALREADY_PENDING` does not show which number a transfer used. There `settle` counts:
  `replaced` needs other transfers for every number used since the quote. Once one answer has shown numbers, only the
  number counts.
- `JSON.stringify(signed)` is the form to save. The TypeScript, Python and Rust kits write and read the same one.
- `submit` succeeding means "in this node's waiting list". A restarted node forgets that list. Only `settle` or
  `waitForInclusion` means "in a block".
- One transfer at a time: `quote` refuses a second one from the same account until this client's last one is in
  a block. It cannot see transfers sent by another program with the same key.
- `quote` refuses a node on another chain or genesis, so a testnet program cannot sign for another network, and
  a node that is still catching up, because its balances are old.
- The phrase opens the same account as the WRFCoin web and phone wallets. It is never sent anywhere.
- To sign on an offline machine, use `signTransfer` with the nonce, fee and chain height you read elsewhere:
  the nonce first, then the height. Without the height, `settle` can answer
  only `replaced` or `unclear` on an older node, whose history does not show the numbers.
- Accounts protected by a security key, or upgraded to a post-quantum key, cannot send with this kit yet; the
  node answers `SECURITY_KEY_REQUIRED` or `TAGGED_KEY_REQUIRED`. Passkey accounts have no recovery phrase and
  cannot be opened here.

## How it stays right

`docs/api/launch-api.openapi.yaml` describes the node. CI asks the real node handlers for their answers, checks
them against that file, generates `src/api-types.ts` from it, and runs these tests against the same answers.
Signatures are compared byte for byte with core4's golden vectors. `contract-fixtures/node-kit-cases.json` lists
what every WRFCoin kit must refuse or call uncertain.

`node test/e2e-local-node.mjs <launch_api binary>` does a real send on a throwaway local chain.
With `--slow` it also restarts the node and waits out the 10 minutes in which it refuses a repeat.
