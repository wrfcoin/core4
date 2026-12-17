# Desktop build status

This Tauri 1 package is excluded from the root workspace. A successful root build only covers workspace members. The legacy application is **not ready to package**. Keep its results separate from the native node and CLI release checks.

Use the repository Rust 1.98 toolchain. On Debian 12 the native prerequisites include a C/C++ toolchain, pkg-config, OpenSSL, GTK 3, WebKitGTK 4.0, Ayatana AppIndicator, librsvg, OpenCL development libraries, Protobuf and Clang. Run these commands from `src-tauri` on a build machine.

## Check the actual package

```sh
cargo tree --locked --depth 1
cargo build --locked
```

The refreshed lock resolves the manifest, including the libp2p 0.56 features used in the code. The full application still fails to build. The Tauri configuration expects a web bundle at `../dist`. Other outstanding work includes agreement between the transaction and output types in the legacy chain, the async command signatures, peer state serialization and the OpenCL interface. Do not substitute an empty bundle or omit failing modules to claim a successful desktop build.

## Reproduce the limited unit tests

The transaction and storage encryption modules have their own tests and no dependencies on the window or node. To run only those tests while the app is being restored, copy their exact source and package files to a fresh directory **outside the repository**. Run this from `src-tauri` and set `BUILD_ROOT` to an existing writable build directory outside any Cargo workspace.

```sh
set -eu
scratch=$(mktemp -d "${BUILD_ROOT:?}/desktop-modules.XXXXXXXX")
mkdir "$scratch/src"
cp Cargo.toml Cargo.lock "$scratch/"
cp src/blockchain/transaction.rs src/storage/encryption.rs "$scratch/src/"
printf '%s\n' 'mod transaction;' 'mod encryption;' > "$scratch/src/lib.rs"
(cd "$scratch" && cargo test --locked --lib)
```

The isolated check ran 42 tests on Linux. It cannot establish application startup, wallet integration, GPU execution, peer communication, packaging or compatibility with a live network.
