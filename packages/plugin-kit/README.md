# plugin-kit

> **Purpose:** Plugin Development Kit: the ABI bindings a plugin is written against, plus the build and signing tooling. Apache-2.0.
> **Non-purpose:** No host-side runtime code (that is crates/plugin-host).

## What a plugin is (ADR 0023)

A plugin is a core WASM module with **no WASI**, three exports and one import
namespace:

| Export | Signature | What it does |
| --- | --- | --- |
| `marula_alloc` | `(i32) -> i32` | reserve `len` guest bytes, return the pointer |
| `marula_entry` | `(i32, i32) -> i64` | run the handler on `(ptr, len)`, return packed `(ptr, len)` of the reply |
| `marula_free` | `(i32, i32) -> ()` | return a block to the guest free list |

The only import namespace is `marula`, with nine entries: `log`, `kv_get`,
`kv_put`, `kv_delete`, `kv_list`, `http_request`, `emit_event`,
`read_model_query`, `now`. The catalogue (names, signatures, gates, limits and
refusal codes) is **data** in [`abi/host-abi.v1.json`](abi/host-abi.v1.json),
and `crates/plugin-host` has a test that fails if that file and the host
registry disagree.

## Writing a plugin

Two options, both zero-dependency:

- **Rust:** `pdk/rust` is `marula-pdk`, a `no_std` PDK with the three exports, a
  panic handler, a per-invocation arena allocator and typed wrappers over the
  nine host functions. A plugin is a handler plus one macro call:

  ```rust
  #![no_std]
  extern crate alloc;
  use alloc::{format, vec::Vec};
  use marula_pdk::host;

  fn handle(input: &[u8]) -> Vec<u8> {
      host::log(host::Level::Info, "handling");
      format!("{{\"seen\":{}}}", host::now()).into_bytes()
  }

  marula_pdk::plugin!(handle);
  ```

- **Any other language:** export the three functions and import only `marula.*`.
  `pdk/marula-abi.mjs` (`inspectModule`, `validateModuleAbi`) is the surface
  check the build step runs, and you can call it from your own tooling.

## Build step

The kit compiles nothing of its own, so it declares no `build` script: the
workspace build (`pnpm build`, which is `turbo run build`) builds the apps and
packages and never a plugin bundle. A bundle is built per plugin directory, with
`bin/build.mjs <plugin-dir>` (installed as the `marula-plugin-build` binary):

1. **Validates** `<plugin-dir>/manifest.json` against the manifest v2 shape —
   the SAME closed vocabularies the host enforces at ingest: the capability
   list, widget slots/kinds, action effects, payroll provider declarations
   (handoff mode, digit/text worker-id format, secret fields, allowed pay-type
   codes/labels/columns), id/label shapes, per-section size caps, the
   JSON-Schema subsets (`props_schema`, `params_schema`, validator `schema`),
   and the `connector_profile.outbound_scopes` egress allowlist
   (https, exact host, no credentials, no query). Any violation fails the build
   — a bundle the host would refuse is never produced.
2. **Checks** `plugin.wasm` against ABI v1: the magic, the four-MiB member cap,
   no WASI import, no unknown `marula` entry, no host entry with the wrong
   signature, and all three `marula_*` exports present with the right
   signatures.
3. **Bundles** `manifest.json` + `plugin.wasm` into
   `dist/<slug>-<version>.zip` and prints the bundle sha256 — the digest an
   operator pins in a registry entry.

`npm test` runs the kit's own node tests, including the ABI validator against
hand-built good and bad modules.

## Signing a catalog

`bin/sign.mjs` adds the v2 registry statement and its Ed25519 signature to a
catalog JSON. The statement binds the artifact digest and the canonical manifest
digest. The host verifies both when an operator has a trusted key configured.

```sh
node packages/plugin-kit/bin/sign.mjs catalog.json --key publisher.pem --key-id 2026-q4
```

Add the optional ML-DSA-65 second signature over the same 32-byte message by
passing `--mldsa-key` with the ML-DSA-65 secret key file:

```sh
node packages/plugin-kit/bin/sign.mjs catalog.json \
  --key publisher.pem --key-id 2026-q4 \
  --mldsa-key ~/.marula-release/mldsa65.secret \
  --mldsa-helper ./target/release/marula
```

Node has no native ML-DSA implementation, so the kit invokes the `marula` CLI
(`artifact sign`). Point `--mldsa-helper` or `MARULA_BIN` at the binary when it
is not on `PATH`. Pass `--mldsa-key-id <id>` to name the ML-DSA trust entry. The
host sweeps configured ML-DSA keys when the field is absent. The catalog then
carries `artifact.signature.mldsa_signature`. The secret is passed only as a
path to the signer, never logged or copied into an argument.

Ed25519 remains required and a catalog signed without `--mldsa-key` is
unchanged. On the receiving side, `plugin-host` verifies `mldsa_signature` when
the trust set includes an `mldsa65:` public key, and refuses a missing,
malformed, or non-verifying signature in that posture. With only Ed25519 keys
configured, the extra field is ignored so existing publishers keep working.
Generate the key with `marula artifact keygen` and keep production key material
in release secrets only. The format and refusal codes are in
[the release signing reference](../../docs/site/reference/release-signing.md).

## Plugin layout

```
my-plugin/
  manifest.json    # v2 manifest; surface_profile declares what it contributes
  plugin.wasm      # built from your crate (wasm32-unknown-unknown, cdylib)
  src/lib.rs       # the crate; see plugins/wasm/* for minimal examples
  Cargo.toml       # detached from the Marula workspace ([workspace] table)
```

## Walkthrough

See `plugins/wasm/README.md` — the three first-party reference plugins
(widget, automation action, field validator) build with exactly these two
commands and prove the install → consent → grant → render/execute chain.
