# WRFCoin APIs

There are two: the node's own API, and the website's.

## The node

The node, `launch_api`, answers on port 8556 by default.

- [`launch-api.openapi.yaml`](launch-api.openapi.yaml) describes the routes that developers need. CI compares it
  with the routes, roles and answers in the code.
- [`launch-api.uncovered.txt`](launch-api.uncovered.txt) lists every other route and the role it needs.
- [Station observations](station-observations.md) and [an address's history](wallet-received-history.md) explain two
  of the longer answers.

Some reads are open, such as `/health`, `/network/info` and `/chain/blocks`. Balances and history need a Reader
token, and sending a transfer needs a Contributor token. The person who runs the node sets these tokens.

[`schemas/openapi.yaml`](schemas/openapi.yaml) is **not** the node's API. Do not build on it.

## The website

These answer without a login:

| Request | Answer |
| --- | --- |
| `GET https://wrfcoin.com/api/blockchain/status` | the state of the chain |
| `GET https://wrfcoin.com/api/blockchain/blocks?limit=10` | the newest blocks, 30 at most |
| `GET https://wrfcoin.com/api/blockchain/transactions/{id}` | whether a transaction is waiting or in a block; `unknown` means not found in the blocks the node keeps |

Please keep it to a few requests a minute; the site limits each network address.

## Start here

1. [Read a block and sign a transfer](../first-transfer.md): no node, account or coins needed.
2. [Send a test transfer](../send-test-transfer.md): needs your own node, a token for it and test WRF.

Cross-chain transfers are [not available](../tutorials/cross-chain-bridge.md).
Questions and bug reports: [testnet-support](https://github.com/wrfcoin/testnet-support/issues).
