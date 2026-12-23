# Read a block and sign your first transfer

For developers who have never used WRFCoin, in about ten minutes. You need git, curl and the tools of
one language (TypeScript, Python or Rust), but no node, no account and no coins. To send the transfer you need a node of your own; that is [the second page](send-test-transfer.md).

WRFCoin is a public chain for weather data. These pages use its test network, chain 888. Test WRF has no monetary value,
and the network may be reset.

The commands are for bash on Linux and macOS. We have not tried them on Windows.

## 1. Read the newest block (one minute)

The website answers this without a login. Nothing to install:

```bash
export SITE=https://wrfcoin.com
```

<!-- run: sh -->
```bash
curl -sS "$SITE/api/blockchain/blocks?limit=1" | grep -oE '"(height|timestamp|transactions)":[^,]*' | head -3
```

<!-- output: sh -->
```text
"height":2
"timestamp":"2026-12-22T21:21:31.166732843+00:00"
"transactions":1
```

Your numbers will differ: this output comes from our automatic check, which runs everything on these pages against a small
stand-in on one computer. A new block comes about every 77 seconds. Without a login you can read the newest 30 blocks
(`limit=30`), and too many reads in a minute are refused for a while.

## 2. Get a kit

The kits are not in any package registry yet and not audited, so you build one from the source:

```bash
git clone https://github.com/wrfcoin/core4.git
```

Run every command on these pages in the folder that now holds `core4`. Pick one language.

**TypeScript** (Node.js 24):

<!-- run: ts -->
```bash
(cd core4/sdks/typescript && npm ci && npm run build)
mkdir first-ts
(cd first-ts && npm init -y && npm install ../core4/sdks/typescript)
```

**Python** (3.11 or newer):

<!-- run: py -->
```bash
python3 -m venv first-py && first-py/bin/pip install ./core4/sdks/python-node
```

**Rust** (1.85 or newer):

<!-- run: rs -->
```bash
cargo new first-rs
(cd first-rs && cargo add rpassword@7 serde_json@1 && cargo add --path ../core4/sdks/rust-node)
```

The Java client does not sign, so Java starts on the second page.

## 3. Sign a transfer

Only the owner of a wallet can move its WRF: every transfer is signed with the wallet's key. The kits sign on your
computer, and signing needs no network.

These programs use test words that we publish on purpose. Everybody knows them, so **never send anything to that wallet**.
With them your result must be the same as ours, in every language.

**TypeScript**, save as `first-ts/sign.mts`:

<!-- file: first-ts/sign.mts -->
```ts
import { Account, TESTNET_888, formatWrf, parseWrf, signTransfer } from '@wrfcoin/node-sdk';

const words = 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about';
const account = Account.fromRecoveryPhrase(words);
const signed = signTransfer(
  {
    network: TESTNET_888, // the signature is worth nothing on another chain
    from: account.address,
    to: '0x2222222222222222222222222222222222222222',
    amount: parseWrf('0.5'),
    nonce: 0n, // a new wallet starts at 0, and each transfer uses the next number
  },
  account,
);
console.log(`Wallet ${signed.from}`);
console.log(`Signed: ${formatWrf(BigInt(signed.amount))} WRF to ${signed.to}`);
console.log(`Signature starts with ${signed.auth_signature.slice(0, 16)}`);
```

<!-- run: ts -->
```bash
(cd first-ts && node sign.mts)
```

**Python**, save as `first-py/sign.py`:

<!-- file: first-py/sign.py -->
```python
from wrfcoin_node import TESTNET_888, Account, Transfer, format_wrf, parse_wrf, sign_transfer

words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
account = Account.from_recovery_phrase(words)
transfer = Transfer(
    network=TESTNET_888,  # the signature is worth nothing on another chain
    sender=account.address,
    to="0x2222222222222222222222222222222222222222",
    amount=parse_wrf("0.5"),
    nonce=0,  # a new wallet starts at 0, and each transfer uses the next number
)
signed = sign_transfer(transfer, account)
print(f"Wallet {signed.sender}")
print(f"Signed: {format_wrf(signed.amount)} WRF to {signed.to}")
print(f"Signature starts with {signed.signature[:16]}")
```

<!-- run: py -->
```bash
(cd first-py && bin/python sign.py)
```

**Rust**, save as `first-rs/src/bin/sign.rs`:

<!-- file: first-rs/src/bin/sign.rs -->
```rust
use wrfcoin_node_sdk::{format_wrf, parse_wrf, sign_transfer, Account, Network, Transfer};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let account = Account::from_recovery_phrase(words, "")?;
    let transfer = Transfer {
        network: Network::testnet_888(), // the signature is worth nothing on another chain
        from: account.address().to_owned(),
        to: "0x2222222222222222222222222222222222222222".to_owned(),
        amount: parse_wrf("0.5")?,
        nonce: 0, // a new wallet starts at 0, and each transfer uses the next number
    };
    let signed = sign_transfer(&transfer, &account, None, None)?;
    println!("Wallet {}", signed.from);
    println!("Signed: {} WRF to {}", format_wrf(signed.amount), signed.to);
    println!("Signature starts with {}", &signed.auth_signature[..16]);
    Ok(())
}
```

<!-- run: rs -->
```bash
(cd first-rs && cargo run --quiet --bin sign)
```

You see exactly this:

<!-- output: ts py rs -->
```text
Wallet 0x3f995ceb27e8177077dbed8b1e4f696af74da492
Signed: 0.5 WRF to 0x2222222222222222222222222222222222222222
Signature starts with 621a1f836b05b240
```

Nothing was sent. This wallet has no test WRF, and a transfer moves nothing until a node puts it into a block.

## Next

- [Send a test transfer](send-test-transfer.md) from your own node.
- What else each kit can do: [TypeScript](../sdks/typescript/README.md), [Python](../sdks/python-node/README.md),
  [Rust](../sdks/rust-node/README.md), [Java](../sdks/java/README.md).
- Questions and bugs: [testnet support](https://github.com/wrfcoin/testnet-support/issues).
