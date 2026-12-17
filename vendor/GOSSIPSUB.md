# Temporary libp2p-gossipsub 0.50.1 backport

The desktop and the node have separate dependency graphs. This copy is for the node workspace and the standalone fuzz workspace.

The source is the MIT-licensed [published 0.50.1 crate](https://static.crates.io/crates/libp2p-gossipsub/libp2p-gossipsub-0.50.1.crate), SHA-256 `6c28d7256540bd1a5df45cf6d7a7d8c58e913ad63ccfaa2f97983ec077b2794a`. The first vendor commit contains its normalized Cargo.toml, src and tests. Upstream copyright and license notices are preserved. Compare those paths to the archive. Only src/queue.rs and src/handler.rs should differ in the final tree.

## Why the change is needed

[Upstream issue 6749](https://github.com/libp2p/rust-libp2p/issues/6749) describes a surviving connection that has no outbound stream and no wake-up registered after a second connection closes. In the unmodified release the Core4 TCP bootstrap with QUIC enabled test timed out waiting for the next block.

The handler polls for a queued message only when it needs to open an outbound stream. Each empty lane records the current waker while holding the same lock used by the sender. A ready lane is left untouched until the normal pop. Pushing drains the registered wakers and dropping a connection removes its registrations. Queue order, capacities, message encoding and the connection selection policy are unchanged.

## Removal criteria

On a fixed upstream release, remove both path patches and this directory together. Resolve both dependency graphs. Run the existing `two_nodes_exchange_messages_with_tcp_bootstrap_and_quic_enabled` test repeatedly, the complete P2P suite and the loopback `yamux_interop` example with each revision as dialer and listener. Keep the existing timeouts and exact payload checks. A loopback pass does not replace candidate replay.
