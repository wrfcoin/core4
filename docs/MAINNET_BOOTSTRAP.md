# Bootstrapping from zero

Run the isolated fixture with

```sh
cargo test --locked -p wrfcoin-shared-protocol --test mainnet_genesis producer_share
cargo test --locked -p wrfcoin_cli --bin wrfcoin mainnet_
```

The fixture starts with a fresh roster, no balances and no faucet. The real
producer builds V2 blocks 1 and 2. A zero-valued coinbase preserves payout
binding. Block 1 settles 80 WRF to the producer payout account. Block 2
starts node-service reservations. Independent scenarios below use copies
of the resulting block-one state. They apply signed transactions and state
transitions directly. They do not demonstrate a deployed registrar, an
oracle network or inclusion of those transactions by a live producer.

| Action | Funding or approval needed | Evidence |
|---|---|---|
| Register a phone station | No coins. Owner proof and registrar approval required. | A signed phone registration under the genesis registrar key creates the station at balance zero. |
| Earn | Eligible observation and approval quorum. | Synthetic decisions isolate credit accounting. No real collection or forecast payout is claimed. |
| First transfer | A sender needs the principal. A sponsor can pay the 5,000-unit fee. | Sending from zero fails. A producer-funded sponsor pays the fee on a 1,000-unit transfer after the owner earns those 1,000 units. |
| Bond | 250 WRF locked principal, role signatures, governance or admission approval, plus applicable admission pricing. | A valid unfunded packet fails. Two independently signed deposits pass default mempool admission and lock earned funds. The test declares 100,000 units of transaction fee. This is not a fixed protocol quote. |
| Attest | Eligible oracle identities and signed votes. | Two synthetic attesters split the block-2 attester budget. Both balances increase. |
| Provide node service | Two funded nodes, eligible service evidence from a different operator and the challenge interval. | A signed fixture receipt at 514 closes in epoch 1 at 1025. Its server payout becomes spendable only at 1538. An unpaid consumer gets no node credit. |

The two 250 WRF work decisions deliberately fund a threshold test. They are
not a prediction of station earnings. No newcomer can bond immediately at
zero, and a fee sponsor cannot cover principal. The test uses synthetic
parents for the long epoch sequence and checks supply conservation after
each finalization. It does not establish wall-clock time to eligibility.

## Offline CLI public inputs

Use the global flags `--mainnet-block-one FILE --mainnet-block-hash HEX`
before a command. FILE is the full JSON block. HEX is the independently
verified 64-character lowercase V2 hash of block one. Obtain the hash from
a separate trusted publication. Do not derive the trust anchor from FILE.
The CLI recomputes the hash with the explicit 111/mainnet domain and
validates the genesis role keys. It never installs the file into node
consensus state. Admission keys still require the effective retirement
check. Historical commands without these flags retain their existing pins.

These flags support bond packet checks and phone registrar preflight.
Software-key registrar signing remains testnet-only. Mainnet still needs
an operational registrar signer. Admission signing requires the dedicated
hardware signer. Do not use the test software signer on mainnet.
