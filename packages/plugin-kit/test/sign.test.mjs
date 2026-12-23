// The kit's half of the v2 registry-signature statement.
//
// `crates/plugin-host/src/distribution.rs` verifies a statement over the
// artifact digest AND the canonical manifest digest (record
// `plugin-distribution.registry-signature-binds-digest-only`). The Rust side
// proves the same fixture; this file proves the publisher-facing signer derives
// it, on the exact bytes, from a plain catalog JSON.
//
// Run with `node --test test/` (the package's `npm test`).

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createPrivateKey, createPublicKey, verify } from "node:crypto";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  canonicalJson,
  manifestSha256,
  normalizeMldsaSignature,
  signCatalog,
  signMldsaMessage,
  statementBytes,
  statementMessage,
} from "../bin/sign.mjs";

const fixturePath = new URL("./fixtures/registry-statement-v2.json", import.meta.url);
const fixture = JSON.parse(readFileSync(fixturePath, "utf8"));
const mldsaFixturePath = new URL("./fixtures/registry-statement-v2-mldsa.json", import.meta.url);
const mldsaFixture = JSON.parse(readFileSync(mldsaFixturePath, "utf8"));

/** The seed as a PKCS#8 ed25519 key, without shipping a PEM in the repo. */
const privateKeyFromSeed = (seedHex) =>
  createPrivateKey({
    key: Buffer.concat([
      Buffer.from("302e020100300506032b657004220420", "hex"),
      Buffer.from(seedHex, "hex"),
    ]),
    format: "der",
    type: "pkcs8",
  });

test("canonical JSON sorts members by UTF-8 bytes and keeps values as declared", () => {
  assert.equal(
    canonicalJson({ b: 1, a: { d: [2, true, null], c: "x" } }),
    '{"a":{"c":"x","d":[2,true,null]},"b":1}',
  );
  // Non-ASCII stays literal, exactly as serde_json writes it.
  assert.equal(canonicalJson({ s: "café" }), '{"s":"café"}');
  // Arrays keep declaration order (they are not sets).
  assert.equal(canonicalJson([3, 1, 2]), "[3,1,2]");
  // Member order in the source object cannot change the output.
  assert.equal(
    canonicalJson({ a: { c: "x", d: [2, true, null] }, b: 1 }),
    canonicalJson({ b: 1, a: { d: [2, true, null], c: "x" } }),
  );
});

test("canonical JSON refuses numbers with no single cross-language spelling", () => {
  assert.throws(() => canonicalJson({ minimum: 0.5 }));
  assert.throws(() => canonicalJson({ n: 9007199254740992 }));
  assert.throws(() => canonicalJson({ n: Number.NaN }));
  // And a manifest that is not an object is not a manifest.
  assert.throws(() => manifestSha256([1, 2, 3]));
});

test("the statement bytes and signature match the vector the Rust host asserts", () => {
  const manifestDigest = manifestSha256(fixture.manifest);
  assert.equal(manifestDigest, fixture.expected_manifest_sha256);

  const statement = statementBytes(fixture.artifact_digest, manifestDigest);
  assert.equal(statement, fixture.expected_statement);

  const message = statementMessage(fixture.artifact_digest, manifestDigest);
  assert.equal(message.length, 32);

  const key = privateKeyFromSeed(fixture.private_key_seed_hex);
  const { catalog, signature } = signCatalog(
    { slug: "ticket-summarizer", tag: "v1.4.0", artifact: { digest: fixture.artifact_digest }, manifest: fixture.manifest },
    key,
    "ops-2026",
  );

  assert.equal(signature, fixture.expected_signature_hex);
  assert.deepEqual(catalog.artifact.statement, {
    version: 2,
    manifest_sha256: fixture.expected_manifest_sha256,
  });
  assert.deepEqual(catalog.artifact.signature, {
    key_id: "ops-2026",
    signature: fixture.expected_signature_hex,
  });
  // The signature verifies over the 32-byte message, not the statement text.
  assert.equal(
    verify(null, message, createPublicKey(key), Buffer.from(signature, "hex")),
    true,
  );
  // A substituted manifest produces a different digest, so its statement is not
  // the one the publisher signed.
  const substituted = manifestSha256({ ...fixture.manifest, description: "text nobody signed" });
  assert.notEqual(substituted, fixture.expected_manifest_sha256);
});

test("the ML-DSA-65 fixture shares the v2 message and pins the signature", () => {
  assert.equal(
    manifestSha256(mldsaFixture.manifest),
    mldsaFixture.expected_manifest_sha256,
  );
  assert.equal(
    statementBytes(mldsaFixture.artifact_digest, mldsaFixture.expected_manifest_sha256),
    mldsaFixture.expected_statement,
  );
  assert.equal(
    statementMessage(mldsaFixture.artifact_digest, mldsaFixture.expected_manifest_sha256).toString(
      "hex",
    ),
    mldsaFixture.expected_message_hex,
  );
  assert.equal(mldsaFixture.expected_mldsa_signature_hex.length, 6618);
  // Normalization accepts the optional prefix and refuses a short value.
  assert.equal(
    normalizeMldsaSignature(`mldsa65:${mldsaFixture.expected_mldsa_signature_hex}`),
    mldsaFixture.expected_mldsa_signature_hex,
  );
  assert.throws(() => normalizeMldsaSignature("abcd"));
});

test("a dual-signed catalog embeds the ML-DSA-65 signature beside the Ed25519 one", () => {
  const key = privateKeyFromSeed(fixture.private_key_seed_hex);
  const { catalog } = signCatalog(
    {
      slug: "ticket-summarizer",
      tag: "v1.4.0",
      artifact: { digest: fixture.artifact_digest },
      manifest: fixture.manifest,
    },
    key,
    "ops-2026",
    mldsaFixture.expected_mldsa_signature_hex,
  );
  assert.deepEqual(catalog.artifact.signature, {
    key_id: "ops-2026",
    signature: fixture.expected_signature_hex,
    mldsa_signature: mldsaFixture.expected_mldsa_signature_hex,
  });
  const named = signCatalog(
    {
      slug: "ticket-summarizer",
      tag: "v1.4.0",
      artifact: { digest: fixture.artifact_digest },
      manifest: fixture.manifest,
    },
    key,
    "ops-2026",
    mldsaFixture.expected_mldsa_signature_hex,
    "ops-2026-mldsa",
  );
  assert.equal(named.catalog.artifact.signature.mldsa_key_id, "ops-2026-mldsa");
  // Without the ML-DSA signature the catalog is byte-for-byte the old shape.
  const single = signCatalog(
    {
      slug: "ticket-summarizer",
      tag: "v1.4.0",
      artifact: { digest: fixture.artifact_digest },
      manifest: fixture.manifest,
    },
    key,
    "ops-2026",
  );
  assert.deepEqual(single.catalog.artifact.signature, {
    key_id: "ops-2026",
    signature: fixture.expected_signature_hex,
  });
});

test("the ML-DSA-65 helper path passes the exact 32-byte statement message", () => {
  const dir = mkdtempSync(join(tmpdir(), "marula-plugin-kit-mldsa-"));
  try {
    const helper = join(dir, "fake-marula");
    writeFileSync(
      helper,
      `#!/usr/bin/env node
const fs = require("node:fs");
const args = process.argv.slice(2);
const input = args[args.indexOf("--input") + 1];
const out = args[args.indexOf("--out") + 1];
const got = fs.readFileSync(input).toString("hex");
if (got !== ${JSON.stringify(mldsaFixture.expected_message_hex)}) {
  console.error("unexpected message " + got);
  process.exit(2);
}
fs.writeFileSync(out, ${JSON.stringify(mldsaFixture.expected_mldsa_signature_hex)} + "\\n");
`,
      { mode: 0o755 },
    );
    chmodSync(helper, 0o755);
    const keyPath = join(dir, "mldsa.secret");
    writeFileSync(keyPath, "not-read-by-the-fake\n");
    const message = statementMessage(
      mldsaFixture.artifact_digest,
      mldsaFixture.expected_manifest_sha256,
    );
    assert.equal(
      signMldsaMessage(message, keyPath, helper),
      mldsaFixture.expected_mldsa_signature_hex,
    );
    assert.throws(() =>
      signMldsaMessage(message, keyPath, join(dir, "missing-marula")),
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the CLI signs a catalog and rejects a missing option value", () => {
  const dir = mkdtempSync(join(tmpdir(), "marula-plugin-kit-cli-"));
  try {
    const key = privateKeyFromSeed(fixture.private_key_seed_hex);
    const keyPath = join(dir, "publisher.pem");
    writeFileSync(keyPath, key.export({ type: "pkcs8", format: "pem" }));
    const catalogPath = join(dir, "catalog.json");
    writeFileSync(
      catalogPath,
      JSON.stringify({
        slug: "ticket-summarizer",
        tag: "v1.4.0",
        artifact: { digest: fixture.artifact_digest },
        manifest: fixture.manifest,
      }),
    );
    const signScript = fileURLToPath(new URL("../bin/sign.mjs", import.meta.url));
    const stdout = execFileSync(
      process.execPath,
      [signScript, catalogPath, "--key", keyPath, "--key-id", "ops-2026"],
      { encoding: "utf8" },
    );
    const signed = JSON.parse(stdout);
    assert.equal(signed.artifact.signature.key_id, "ops-2026");
    assert.equal(signed.artifact.signature.signature, fixture.expected_signature_hex);
    assert.throws(() =>
      execFileSync(process.execPath, [signScript, catalogPath, "--key", keyPath, "--out"], {
        stdio: "ignore",
      }),
    );
    assert.throws(() =>
      execFileSync(process.execPath, [signScript, catalogPath, "--key"], { stdio: "ignore" }),
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a catalog with no artifact digest or no manifest is refused", () => {
  const key = privateKeyFromSeed(fixture.private_key_seed_hex);
  assert.throws(() => signCatalog({ manifest: fixture.manifest }, key));
  assert.throws(() => signCatalog({ artifact: { digest: fixture.artifact_digest } }, key));
  assert.throws(() =>
    signCatalog({ artifact: { digest: "not-a-digest" }, manifest: fixture.manifest }, key),
  );
});
