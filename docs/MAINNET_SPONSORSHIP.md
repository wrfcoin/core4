# Sponsored first transfer

The mainnet genesis schedule may omit both features, or set both
`paymaster` and `transfer_fee_burn` at height 2. An extension on 111/mainnet
or 888/testnet must carry both at the same height if it names either one.
No extension is signed or activated by this change. Older historical
extension validation is retained. Admission requires both together.

Use a disclosed, separately controlled project payout account funded from
a producer settlement after station rewards begin. An empty genesis
provides no sponsor funds. Wait for sufficient earned balance before
offering a sponsored send. Protect the sponsor signing key separately from the block signer.
The fixture uses deterministic keys and directs a producer settlement to
the sponsor. In production the two keys should be distinct.

A sponsored send pays the fee only. It cannot transfer funds the sender
does not have. A new station owner can register before holding a balance.
After earning a reward the sender signs the amount, recipient and nonce.
The sponsor signs those fields plus its fee, expiry, balance floor and
first-send restriction in the native chain domain. The wallet must submit
the signed sponsorship and declare the protocol fee. For a 1,000-unit send
with a 5,000-unit sponsorship, the sender spends 1,000, the recipient gains
1,000, and the sponsor loses 5,000 to the burn journal. No producer gets
the fee. A fee collected in this block cannot enlarge this block's budget.

The synthetic test produces block one, installs its service keys, then
exercises the signed phone registration and transfer state transitions.
Synthetic station awards of 70,000 units in total fund a 10,000-unit producer settlement. This does not
prove collection, deployed APIs, wallet builds or public reporting.
Check each wallet's actual fee and sponsorship encoding, plus accounting
at the public supply endpoints, before enabling the pair.
