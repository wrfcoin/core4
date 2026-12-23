# WRFCoin Core documentation

WRFCoin Core is the Rust node and protocol of a test network that records weather contributions and distributes test
tokens.

**This is a test network.** It may be reset without notice, and its tokens have no monetary value. Read the
[disclaimer](TESTNET_DISCLAIMER.md) before you use it.

## Start here

- **Look at the chain:** the [website](https://wrfcoin.com) shows the newest blocks and a weather map.
- **Get a wallet and test WRF:** follow the
  [quickstart](https://github.com/wrfcoin/docs/blob/main/testnet/quickstart.md).
- **Write a program:** [read a block and sign a transfer](first-transfer.md), then
  [send one from your own node](send-test-transfer.md).
- **Run a node:** follow the [join guide](https://github.com/wrfcoin/infra/blob/main/testnet/JOIN_TESTNET.md).
- **Use the API:** see [the node's and the website's APIs](api/README.md).

## What works today

- The network uses Proof-of-Publication with a target of 77 seconds between blocks and an authorized set of block
  producers. Running a node does not make it a producer.
- The node accepts weather contributions and oracle attestations, and serves chain data over HTTP.
- The web wallet sends test tokens.
- Developer kits for TypeScript, Python, Rust and Java can be built from source. They are not published yet.

## What does not

- Cross-chain transfers are [not available](tutorials/cross-chain-bridge.md).
- There is no main network yet.

## About the other pages

Many pages in this folder are design notes, plans and reports. Some describe things that were never built, or no
longer exist. The [architecture decisions](https://github.com/wrfcoin/core4/tree/main/docs/adr) are proposals too, not
a list of active features. When a page and the code disagree, trust the code, and please
[tell us](https://github.com/wrfcoin/testnet-support/issues).
