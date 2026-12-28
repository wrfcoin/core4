# Send a test transfer

The second page for developers who are new to WRFCoin. The [first one](first-transfer.md) reads a block, builds a kit and
signs a transfer without sending it.

## What you need first

Sending takes more than ten minutes the first time, because of the first of these:

1. **A node of your own that is synced.** The kits talk to a node, not to the website, and there is no public node for
   them. [Linux and macOS](https://github.com/wrfcoin/infra/blob/main/testnet/JOIN_TESTNET.md) build one with Docker;
   [Windows](operator/windows-node.md) has a preview installer. The build alone can take 10 to 40 minutes, and then the
   node reads the whole chain from the start. It is ready when `http://127.0.0.1:8556/network/info` shows
   `"sync_status": "synced"`.
2. **A test wallet with recovery words and some test WRF.** The
   [quickstart](https://github.com/wrfcoin/docs/blob/main/testnet/quickstart.md) shows how to make one and use the
   faucet, when the faucet has funds. Use a new wallet, not one that holds anything you care about.
3. **For TypeScript, Python or Rust: the folder from [step 2 of the first page](first-transfer.md#2-get-a-kit).**

Tell the programs where your node is (a Windows node may use port 8566):

```bash
export WRFCOIN_NODE=http://127.0.0.1:8556
```

## 1. Read a block from your node

This shows that the kit and your node work together. Reading needs no token.

### TypeScript

Save as `first-ts/read.mts`:

<!-- file: first-ts/read.mts -->
```ts
import { TESTNET_888, WrfcoinNode } from '@wrfcoin/node-sdk';

const node = new WrfcoinNode({ network: TESTNET_888, baseUrl: process.env.WRFCOIN_NODE });
const { chain_height } = await node.networkInfo();
const block = await node.block(chain_height);
console.log(`Block ${block.height}, made ${block.timestamp}, transactions: ${block.tx_count}`);
```

<!-- run: ts -->
```bash
(cd first-ts && node read.mts)
```

### Python

Save as `first-py/read.py`:

<!-- file: first-py/read.py -->
```python
import os

from wrfcoin_node import TESTNET_888, WrfcoinNode

node = WrfcoinNode(TESTNET_888, os.environ["WRFCOIN_NODE"])
block = node.block(node.network_info()["chain_height"])
print(f"Block {block['height']}, made {block['timestamp']}, transactions: {block['tx_count']}")
```

<!-- run: py -->
```bash
(cd first-py && bin/python read.py)
```

### Rust

Save as `first-rs/src/bin/read.rs`:

<!-- file: first-rs/src/bin/read.rs -->
```rust
use wrfcoin_node_sdk::{Network, WrfcoinNode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let node = WrfcoinNode::new(Network::testnet_888(), &std::env::var("WRFCOIN_NODE")?, None)?;
    let block = node.block(node.network_info()?.chain_height)?;
    println!("Block {}, made {}, transactions: {}", block.height, block.timestamp, block.tx_count);
    Ok(())
}
```

<!-- run: rs -->
```bash
(cd first-rs && cargo run --quiet --bin read)
```

### Java (JDK 11 or newer, and Maven)

<!-- run: java -->
```bash
mkdir first-java
mvn --quiet -f core4/sdks/java/pom.xml install
mvn --quiet -f core4/sdks/java/pom.xml dependency:build-classpath -Dmdep.outputFile="$PWD/first-java/classpath"
```

Save as `first-java/Read.java`:

<!-- file: first-java/Read.java -->
```java
import com.wrfcoin.sdk.NodeClient;
import com.wrfcoin.sdk.api.PublicApi;

public class Read {
    public static void main(String[] args) throws Exception {
        var node = new PublicApi(NodeClient.create(System.getenv("WRFCOIN_NODE"), null));
        var block = node.getBlock(node.networkInfo().getChainHeight()).getData();
        System.out.println("Block " + block.getHeight() + ", made " + block.getTimestamp()
                + ", transactions: " + block.getTxCount());
    }
}
```

<!-- run: java -->
```bash
(cd first-java && java -cp "$(cat classpath):../core4/sdks/java/target/wrfcoin-node-client-0.1.0.jar" Read.java)
```

### What you see

<!-- output: ts py rs java -->
```text
Block 2, made 2026-12-22T21:21:31.166732843+00:00, transactions: 1
```

This output comes from our automatic check with a small stand-in node. Your block number and time will differ. Java also
prints three lines that start with `SLF4J`; you can ignore them.

## 2. Send

Sending needs your node's **contributor token**. It opens your node, not your wallet: only your recovery words can move
your WRF, and they stay on your computer. For a node made with the Linux and macOS guide:

```bash
export WRFCOIN_CONTRIBUTOR_TOKEN="$(sed -n 's/^WRFCOIN_CONTRIBUTOR_TOKEN=//p' ~/wrfcoin/infra/testnet/.env | tail -1)"
```

A Windows node has one token, the operator token in `%LOCALAPPDATA%\WRFCoin\operator.token`. It can send too, but it also
controls the node, so do not share it.

Set the address that gets the test WRF. Your own address works:

```bash
export TO=0x...
```

Each program does the same: it asks for the recovery words without showing them, shows amount and fee, signs on your
computer, saves the signed transfer, sends it, and waits for the block. A block takes about 77 seconds.

### TypeScript

Save as `first-ts/send.mts`:

<!-- file: first-ts/send.mts -->
```ts
import { writeFileSync } from 'node:fs';
import { createInterface } from 'node:readline/promises';
import { Writable } from 'node:stream';
import { Account, SubmitUncertainError, TESTNET_888, WrfcoinNode, formatWrf, parseWrf } from '@wrfcoin/node-sdk';

async function ask(question: string, hidden = false): Promise<string> {
  process.stdout.write(question);
  const silent = new Writable({ write: (_chunk, _encoding, done) => done() });
  const prompt = createInterface({ input: process.stdin, output: hidden ? silent : process.stdout, terminal: hidden });
  const answer = await prompt.question('');
  prompt.close();
  if (hidden) process.stdout.write('\n');
  return answer;
}

const node = new WrfcoinNode({
  network: TESTNET_888,
  baseUrl: process.env.WRFCOIN_NODE,
  token: process.env.WRFCOIN_CONTRIBUTOR_TOKEN,
});
const account = Account.fromRecoveryPhrase(await ask('Recovery words: ', true));
const quote = await node.quote(account.address, process.env.TO!, parseWrf('0.5'));
console.log(`Send ${formatWrf(quote.amount)} WRF, fee ${formatWrf(quote.fee)} WRF, to ${quote.to}`);
const answer = await ask('Type "yes" to send, or "save" to only sign and save: ');
if (answer !== 'yes' && answer !== 'save') process.exit(1);

const signed = node.sign(quote, account);
writeFileSync('transfer.json', JSON.stringify(signed)); // holds no secret
if (answer === 'save') process.exit(0);
try {
  await node.submit(signed);
} catch (error) {
  if (!(error instanceof SubmitUncertainError)) throw error; // the node refused it
}
const result = await node.settle(signed); // finds out, also when the answer got lost
console.log(result.state === 'included' ? `Paid in block ${result.blockHeight}` : `Not paid: ${result.state}`);
```

<!-- run: ts, answer: yes -->
```bash
(cd first-ts && node send.mts)
```

### Python

Save as `first-py/send.py`:

<!-- file: first-py/send.py -->
```python
import os
from getpass import getpass
from pathlib import Path

from wrfcoin_node import TESTNET_888, Account, SubmitUncertainError, WrfcoinNode, format_wrf, parse_wrf

node = WrfcoinNode(TESTNET_888, os.environ["WRFCOIN_NODE"], os.environ["WRFCOIN_CONTRIBUTOR_TOKEN"])
account = Account.from_recovery_phrase(getpass("Recovery words: "))
quote = node.quote(account.address, os.environ["TO"], parse_wrf("0.5"))
print(f"Send {format_wrf(quote.transfer.amount)} WRF, fee {format_wrf(quote.fee)} WRF, to {quote.transfer.to}")
answer = input('Type "yes" to send, or "save" to only sign and save: ')
if answer not in ("yes", "save"):
    raise SystemExit(1)

signed = node.sign(quote, account)
Path("transfer.json").write_text(signed.to_json())  # holds no secret
if answer == "save":
    raise SystemExit(0)
try:
    node.submit(signed)
except SubmitUncertainError:
    pass  # settle finds out; any other error means that the node refused it
result = node.settle(signed)
print(f"Paid in block {result.block_height}" if result.state == "included" else f"Not paid: {result.state}")
```

<!-- run: py, answer: yes -->
```bash
(cd first-py && bin/python send.py)
```

### Rust

Save as `first-rs/src/bin/send.rs`:

<!-- file: first-rs/src/bin/send.rs -->
```rust
use std::io::{stdin, stdout, Write};
use std::time::Duration;

use wrfcoin_node_sdk::{format_wrf, parse_wrf, Account, Error, Network, Settlement, WrfcoinNode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = std::env::var("WRFCOIN_CONTRIBUTOR_TOKEN")?;
    let node = WrfcoinNode::new(Network::testnet_888(), &std::env::var("WRFCOIN_NODE")?, Some(&token))?;
    let account = Account::from_recovery_phrase(&rpassword::prompt_password("Recovery words: ")?, "")?;
    let quote = node.quote(account.address(), &std::env::var("TO")?, parse_wrf("0.5")?)?;
    let (amount, fee) = (format_wrf(quote.transfer.amount), format_wrf(quote.fee));
    println!("Send {amount} WRF, fee {fee} WRF, to {}", quote.transfer.to);
    print!("Type \"yes\" to send, or \"save\" to only sign and save: ");
    stdout().flush()?;
    let mut answer = String::new();
    stdin().read_line(&mut answer)?;
    if !["yes", "save"].contains(&answer.trim()) {
        return Err("stopped".into());
    }

    let signed = node.sign_quote(&quote, &account)?;
    std::fs::write("transfer.json", serde_json::to_string(&signed)?)?; // holds no secret
    if answer.trim() == "save" {
        return Ok(());
    }
    match node.submit(&signed) {
        Ok(_) | Err(Error::SubmitUncertain { .. }) => {} // settle finds out
        Err(refused) => return Err(refused.into()),
    }
    match node.settle(&signed, Duration::from_secs(900), Duration::from_secs(15))? {
        Settlement::Included { block_height, .. } => println!("Paid in block {block_height}"),
        other => println!("Not paid: {other:?}"),
    }
    Ok(())
}
```

<!-- run: rs, answer: yes -->
```bash
(cd first-rs && cargo run --quiet --bin send)
```

### What you see

<!-- output: ts py rs -->
```text
Recovery words: 
Send 0.5 WRF, fee 0 WRF, to 0x2222222222222222222222222222222222222222
Type "yes" to send, or "save" to only sign and save: yes
Paid in block 3
```

### Java

The Java client does not sign. Run one of the three programs above, answer `save`, and copy the `transfer.json` it wrote
to `first-java`. All three write the same form. Save this as `first-java/Send.java`:

<!-- file: first-java/Send.java -->
```java
import com.fasterxml.jackson.databind.ObjectMapper;
import com.wrfcoin.sdk.NodeClient;
import com.wrfcoin.sdk.api.ContributorApi;
import com.wrfcoin.sdk.api.ReaderApi;
import com.wrfcoin.sdk.model.LegacyTransactionSubmitRequest;
import java.nio.file.Path;

public class Send {
    public static void main(String[] args) throws Exception {
        var client = NodeClient.create(System.getenv("WRFCOIN_NODE"), System.getenv("WRFCOIN_CONTRIBUTOR_TOKEN"));
        var signed = new ObjectMapper().readTree(Path.of("transfer.json").toFile());
        var request = new LegacyTransactionSubmitRequest()
                .from(signed.get("from").asText())
                .to(signed.get("to").asText())
                .amount(Long.parseLong(signed.get("amount").asText()))
                .fee(Long.parseLong(signed.get("fee").asText()))
                .nonce(signed.get("nonce").asText())
                .transparentOptOut(true)
                .authPubkey(signed.get("auth_pubkey").asText())
                .authSignature(signed.get("auth_signature").asText());

        var id = new ContributorApi(client).submitTransaction(request).getData().getTxId();
        for (int i = 0; i < 60; i++) {
            var status = new ReaderApi(client).getTransactionStatus(id).getData();
            if (status.getBlockHeight() != null) {
                System.out.println("Paid in block " + status.getBlockHeight());
                return;
            }
            Thread.sleep(10_000);
        }
        System.out.println("Not in a block after 10 minutes. It can still be paid.");
    }
}
```

<!-- run: java, saved by: ts py rs -->
```bash
(cd first-java && java -cp "$(cat classpath):../core4/sdks/java/target/wrfcoin-node-client-0.1.0.jar" Send.java)
```

<!-- output: java -->
```text
Paid in block 3
```

## If something goes wrong

- **An error or no answer after sending: do not sign a new transfer.** Both could be paid. `transfer.json` is the one you
  sent; give it to `settle` again. In Java, follow
  [When a transfer gets no answer](../sdks/java/README.md#when-a-transfer-gets-no-answer).
- **`WrongNetworkError`:** your node is not on testnet 888.
- **`NodeSyncingError`:** your node is still catching up. Wait until it is synced.
- **401 or 403:** the token is missing or wrong.
- **Not enough spendable balance:** use the faucet first. The fee is paid on top of the amount.
