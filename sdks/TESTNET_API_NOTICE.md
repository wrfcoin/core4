# Testnet API notice

The generated SDKs (except Java, see [`java/`](java/README.md)) and legacy OpenAPI documents in this
repository do **not** describe the node API running on the WRFCoin testnet. Their historical server
names and generated operations must not be used as evidence that a route is served.

`sdks/typescript`, `sdks/python-node` and `sdks/rust-node` are built from the checked node contract too.

The checked node contract is [`docs/api/launch-api.openapi.yaml`](../docs/api/launch-api.openapi.yaml).
Its paths, methods and roles are verified against the source in
`native-chain/src/bin/launch_api/routes/`, and its operations are verified against answers from the
real handlers.

The per-file banners requested by core4#3245 remain intentionally deferred: the same issue forbids
modifying any file in merged PR #3231, whose diff owns all eight generated SDK READMEs,
`sdks/README.md`, and all three legacy specs.
