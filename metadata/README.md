# Runtime schema

`runtime-122.scale` is SCALE metadata V16 exported from the quip-validator
testnet relaunch runtime at `f1a989e44f4a128ffbc0047cf57ad416113edfbc` (spec 122,
transaction 8). SDK: QuipNetwork/polkadot-sdk tag `v0.6.0`.

BLAKE2-256: `306e2e2f8590570f85394109dd1d5e0b498d34407f40d3073cb3a3edef97282f`.

Regenerate with:

```sh
cargo run --locked --example export_metadata -- metadata/runtime-122.scale
```

The service consumes the pinned runtime's Rust types directly. This snapshot
records the corresponding schema for inspection; it is not a dynamic decoder.
CI re-exports and compares it. FaucetOps remains pallet 11, with mint/disable/
set_authority at call indices 0/1/2; the new runtime pallets occupy 19–24.

Initial export used the identical local runtime tree. Once dependencies became
available, the actual pinned package re-exported the same bytes successfully
(`cargo +1.95 run --offline --locked --example export_metadata`, 2026-09-29).
CI repeats the byte-for-byte comparison before merge.

Re-pinned from `bea1395` to the v0.4.0 release commit on 2026-10-14. The
snapshot changed with it: the mempool settlement and payee additions, and the
regenerated weight constants. Two exports from the release pin are
byte-identical.

Re-pinned to v0.5.0-rc2 on 2026-11-13 for the spec-120 relaunch. `sp_core::hashing` is
gone in this SDK, so the hash functions now come from `sp-crypto-hashing`.

Re-pinned to v0.5.1 on 2026-11-17 for runtime 121, enacted on aglais in place (it pauses new XQVM
program admission). The snapshot differs from the 120 one in one byte, `System.Version.spec_version`.
The faucet refuses any other spec, so it has to be rebuilt with every runtime upgrade.

Re-pinned on 2026-12-28 for the testnet relaunch on runtime 122 (new genesis). `f1a989e4` is the
head of quip-validator's CreateX branch, not a release: move the pin to the release commit and
export again before this ships. Runtime 122 needs the SDK tag `v0.6.0` and `pqhybridsign` 0.2.0.
A faucet built from here can't serve the current chain, so it goes live with the reset.
