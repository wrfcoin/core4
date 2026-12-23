# Run a node from source

For people who change the node's code. This starts an **empty** node on your computer: it is not connected to the
test network and makes no blocks.

- To run a node on the test network, follow the
  [join guide](https://github.com/wrfcoin/infra/blob/main/testnet/JOIN_TESTNET.md).
- To write a program against the network, start with [Read a block and sign a transfer](first-transfer.md).

You need git, curl, openssl and [Rust](https://rustup.rs/). The repository selects its own Rust version.

## Build

```bash
git clone https://github.com/wrfcoin/core4.git
cd core4
cargo build -p wrfcoin-native-chain --bin launch_api
```

The first build needs about 2 GB of disk space, more with the Rust tools.

## Start

The node refuses to start without the name of a chain. It also refuses to write unencrypted data unless you allow it;
allow that only for a test like this one.

```bash
export WRFCOIN_OPERATOR_TOKEN="$(openssl rand -hex 32)"
export WRFCOIN_CHAIN_ID=local-dev WRFCOIN_NETWORK_ID=devnet
export WRFCOIN_DATA_DIR=./data-dev ALLOW_UNENCRYPTED_STORAGE=true
cargo run -p wrfcoin-native-chain --bin launch_api
```

The token controls your node. Keep it to yourself. Stop the node with Ctrl+C.

## Look at it

In a second terminal. These need no token:

```bash
curl -s http://127.0.0.1:8556/health
curl -s http://127.0.0.1:8556/network/info
curl -s "http://127.0.0.1:8556/chain/blocks?limit=5"
```

The height is 0 and the list of blocks is empty. This one needs the token, so set `WRFCOIN_OPERATOR_TOKEN` to the same
value there first:

```bash
curl -s -H "Authorization: Bearer $WRFCOIN_OPERATOR_TOKEN" http://127.0.0.1:8556/version
```

`POST /blocks/mine` is refused at this point. The first block fixes the chain's oracles for good, so the node makes it
only after they are set in `WRFCOIN_GENESIS_ORACLE_SET`. This page does not cover making a chain of your own.

## Settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `WRFCOIN_CHAIN_ID`, `WRFCOIN_NETWORK_ID` | none | which chain this is; the node does not start without them |
| `WRFCOIN_API_HOST` | `127.0.0.1` | address the API listens on |
| `WRFCOIN_API_PORT` | `8556` | port of the API |
| `WRFCOIN_DATA_DIR` | `./data` | where the chain is stored |
| `WRFCOIN_OPERATOR_TOKEN` | none | opens every route of the node |
| `WRFCOIN_P2P_ENABLED` | `false` | talk to other nodes; needs a build with `--features p2p` |

## Next

- [The node's API](api/README.md), and [every route in the code](../native-chain/src/bin/launch_api/routes/mod.rs)
- [How to contribute](../CONTRIBUTING.md)
