# WRFCoin node kit for Python

Read a WRFCoin node, and send WRF signed with your own key on your own machine. Python 3.11+.
Testnet software. Not published to PyPI and not audited; install it from this folder:

```sh
pip install ./sdks/python-node
```

## You need a node

The kit talks to a node's own API (`launch_api`), at `http://127.0.0.1:8556` unless you say otherwise.
It does not talk to the website. Run your own node for testnet 888; blocks, network state and forecasts
then need no token. For the rest, set tokens on your node and pass one here:

| What | Token |
|---|---|
| `network_info` `blocks` `block` `commit_status` `forecast_status` `forecast_bucket` `forecast_record` | none |
| `account` `address_transactions` `station` `observations` `commit_statuses` `transaction_status` | `WRFCOIN_READER_TOKEN` |
| `quote` `submit` `settle` `wait_for_inclusion` | `WRFCOIN_CONTRIBUTOR_TOKEN` (it can read too) |

A token opens your node, not your money: a transfer moves only with the sender's signature. The kit sends it
over plain http only to this computer; for another machine use https or an SSH tunnel. Keep user names and
passwords out of `base_url`; the kit refuses them.

## Read

```python
from wrfcoin_node import TESTNET_888, WrfcoinNode

node = WrfcoinNode(TESTNET_888)
print(node.network_info()["chain_height"])
print(node.blocks(5)["blocks"])
```

A node allows about 100 reads a minute from one address.

## Send

```python
import os
from getpass import getpass
from wrfcoin_node import TESTNET_888, Account, SubmitUncertainError, WrfcoinNode, format_wrf, parse_wrf

node = WrfcoinNode(TESTNET_888, token=os.environ["WRFCOIN_CONTRIBUTOR_TOKEN"])
# Typed, not shown, and in no file, environment variable or shell history.
account = Account.from_recovery_phrase(getpass("Recovery phrase: "))

quote = node.quote(account.address, "0x…", parse_wrf("1.5"))
print(f"Send {format_wrf(quote.transfer.amount)} WRF, fee {format_wrf(quote.fee)} WRF?")  # ask the user here
signed = node.sign(quote, account)  # holds no secret: save signed.to_json() before you submit
try:
    node.submit(signed)
except SubmitUncertainError:
    pass  # settle finds out; any other error means the node refused it
result = node.settle(signed)
```

| `settle` says | Meaning |
|---|---|
| `included` | Paid. The account's history shows it with its number. An older node does not show numbers; there it is a transfer with this sender, recipient and amount in a block made after the quote. |
| `replaced` | Not paid, and it never will be: the account's history shows that another transfer used its number. |
| `unclear` | Its number is used, but the node's history does not show by what: it is behind or shortened, or another kind of action used it. Look at the account before you pay again. |
| raises `NotSettledYetError` | No final answer yet. It can still be paid: call `settle` with the same `signed` again. |

- **Never sign a new transfer because an answer was lost.** Both could be paid. Call `settle` with the one you
  have (`SignedTransfer.from_json` reads a saved one). It posts that same transfer again only while the
  account's number (nonce) is unused; the chain takes each number once, so it can pay only once.
- `REPLAY_REJECTED` does not mean "it arrived". The node only knows that it has seen this sender and number in
  the last 10 minutes, perhaps in another transfer. `submit` reports it as uncertain.
- `TRANSACTION_ALREADY_PENDING` means that this node still holds a transfer with this sender and number, yours or
  another, and it can still be paid. An older node says `TRANSACTION_REJECTED` with the words "replay detected" or
  "already in mempool" instead. `submit` reports both as uncertain.
- Accepted does not mean "will be paid" either: after 10 minutes the node also accepts a transfer whose number
  is used, and never puts it in a block. `settle` checks the number first.
- Point `base_url` at one node, not at a balancer. `settle` compares answers that must come from the same chain
  state; when they do not fit together it keeps reading until its time is up, then says `unclear`.
- A node older than `TRANSACTION_ALREADY_PENDING` does not show which number a transfer used. There `settle` counts:
  `replaced` needs other transfers for every number used since the quote. Once one answer has shown numbers, only the
  number counts.
- `signed.to_json()` is the form to save. The TypeScript, Python and Rust kits write and read the same one.
- `submit` succeeding means "in this node's waiting list". A restarted node forgets that list. Only `settle` or
  `wait_for_inclusion` means "in a block".
- One transfer at a time: `quote` refuses a second one from the same account until this client's last one is in
  a block. It cannot see transfers sent by another program with the same key.
- `quote` refuses a node on another chain or genesis, so a testnet program cannot sign for another network, and
  a node that is still catching up, because its balances are old.
- The phrase opens the same account as the WRFCoin web and phone wallets. It is never sent anywhere.
- To sign on an offline machine, use `sign_transfer` with the nonce, fee and chain height you read elsewhere:
  the nonce first, then the height. Without the height, `settle` can answer
  only `replaced` or `unclear` on an older node, whose history does not show the numbers.
- Accounts protected by a security key, or upgraded to a post-quantum key, cannot send with this kit yet; the
  node answers `SECURITY_KEY_REQUIRED` or `TAGGED_KEY_REQUIRED`. Passkey accounts have no recovery phrase and
  cannot be opened here.

## How it stays right

It shares its contract with the TypeScript kit: types generated from `docs/api/launch-api.openapi.yaml`, tests against
answers captured from the real node handlers, and signatures compared byte for byte with core4's golden vectors.
`contract-fixtures/node-kit-cases.json` lists what every WRFCoin kit must refuse or call uncertain.

```sh
cd sdks/python-node && python -m unittest discover -s tests
python tests/e2e_local_node.py <launch_api binary>   # a real send on a throwaway local chain
```

With `--slow` it also restarts the node and waits out the 10 minutes in which it refuses a repeat.
