#!/usr/bin/env node
// @marula-core/plugin-kit — sign a marketplace-registry catalog entry.
//
// Usage:
//   node bin/sign.mjs <catalog.json> --key <private-key.pem> [--key-id <id>] [--out <path>]
//   node bin/sign.mjs <catalog.json> --key <private-key.pem> --mldsa-key <mldsa-secret> \
//     [--mldsa-helper <marula-binary>] [--key-id <id>] [--out <path>]
//
// The v2 signature statement, as `crates/plugin-host/src/distribution.rs`
// verifies it (record `plugin-distribution.registry-signature-binds-digest-only`):
//
//   marula-plugin-registry-statement-v2\n
//   artifact-sha256:<artifact.digest>\n
//   manifest-sha256:<sha256 of the canonical manifest JSON>\n
//
// The ed25519 signature covers `sha256(those bytes)`. `manifest_sha256` is the
// sha256 of the `manifest` member serialised canonically — object members in
// ascending UTF-8 byte order, no whitespace, arrays in order, integers in plain
// decimal. This file is the reference implementation publishers can run; the
// shared test vector in test/fixtures/registry-statement-v2.json is what keeps
// it byte-identical with the Rust verifier.
//
// `--mldsa-key` adds the second, post-quantum ML-DSA-65 signature over the same
// 32-byte message. Node has no native ML-DSA implementation, so the signer
// shells out to the `marula` CLI (`artifact sign`); point `--mldsa-helper` or
// `MARULA_BIN` at the binary when it is not on PATH. Ed25519 remains required,
// and a publisher without `--mldsa-key` produces the exact same catalog as
// before.
//
// The output catalog gains:
//   artifact.statement = { "version": 2, "manifest_sha256": "<hex>" }
//   artifact.signature = { "key_id": "<id>", "signature": "<128 hex>" }
// (or a bare signature hex when no key id is given). With ML-DSA-65 enabled
// the signature is always the object form with `mldsa_signature` beside it.
//
// Non-integers, integers outside ±(2^53−1) and non-object manifests are
// refused: the canonical form has to be reproducible by any publisher tool, so
// a value with no single spelling is an error rather than a digest only this
// machine would compute.

import { createHash, createPrivateKey, sign } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const STATEMENT_PREFIX = "marula-plugin-registry-statement-v2";
const MAX_CANONICAL_INT = 9007199254740991; // 2^53 - 1
const MLDSA65_SIGNATURE_HEX_LEN = 6618; // 3309 bytes

/** A refusal the caller can handle; the CLI turns it into exit 1 below. */
const refuse = (msg) => {
  throw new Error(msg);
};

const fail = (msg) => {
  console.error(`plugin-kit sign: ${msg instanceof Error ? msg.message : msg}`);
  process.exit(1);
};

/** Compare two strings by their UTF-8 bytes (the host's key order). */
const byUtf8Bytes = (a, b) => Buffer.compare(Buffer.from(a, "utf8"), Buffer.from(b, "utf8"));

/**
 * Canonical JSON for a manifest. Must stay byte-identical with
 * `canonical_manifest_json` in crates/plugin-host/src/distribution.rs.
 */
export function canonicalJson(value) {
  if (value === null) return "null";
  if (typeof value === "boolean") return value ? "true" : "false";
  if (typeof value === "number") {
    if (!Number.isInteger(value) || !Number.isSafeInteger(value) || Object.is(value, -0))
      return refuse(
        `number ${value} is not a plain integer in ±${MAX_CANONICAL_INT}; the canonical form has no single spelling for it`,
      );
    return String(value);
  }
  if (typeof value === "string") return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`;
  if (typeof value === "object") {
    const members = Object.keys(value)
      .sort(byUtf8Bytes)
      .map((key) => `${JSON.stringify(key)}:${canonicalJson(value[key])}`);
    return `{${members.join(",")}}`;
  }
  return refuse(`cannot canonicalise a ${typeof value}`);
}

export function manifestSha256(manifest) {
  if (manifest === null || typeof manifest !== "object" || Array.isArray(manifest))
    return refuse("the catalog's `manifest` must be a JSON object");
  return createHash("sha256").update(canonicalJson(manifest), "utf8").digest("hex");
}

export function statementBytes(artifactDigest, manifestDigest) {
  const artifact = String(artifactDigest).trim().toLowerCase();
  const manifest = String(manifestDigest).trim().toLowerCase();
  for (const [what, digest] of [
    ["artifact.digest", artifact],
    ["manifest sha256", manifest],
  ]) {
    if (!/^[0-9a-f]{64}$/.test(digest))
      return refuse(`${what} is not a lowercase sha256 hex digest`);
  }
  return `${STATEMENT_PREFIX}\nartifact-sha256:${artifact}\nmanifest-sha256:${manifest}\n`;
}

/** The 32 bytes the ed25519 signature covers for a v2 statement. */
export function statementMessage(artifactDigest, manifestDigest) {
  return createHash("sha256").update(statementBytes(artifactDigest, manifestDigest), "utf8").digest();
}

/** Normalizes an ML-DSA-65 signature hex value, refusing a malformed one. */
export function normalizeMldsaSignature(value) {
  const trimmed = String(value ?? "").trim();
  const body = trimmed.startsWith("mldsa65:") ? trimmed.slice("mldsa65:".length).trim() : trimmed;
  if (!new RegExp(`^[0-9a-fA-F]{${MLDSA65_SIGNATURE_HEX_LEN}}$`).test(body))
    return refuse(`the ML-DSA-65 signature must be ${MLDSA65_SIGNATURE_HEX_LEN} hex characters`);
  return body.toLowerCase();
}

/**
 * Signs a 32-byte message with the `marula` CLI's ML-DSA-65 signer. Node has no
 * native ML-DSA binding, so this is the documented helper path: write the exact
 * message bytes to a private temporary file, let the Rust signer produce a
 * detached signature, and read its hex back. The secret key is passed only as a
 * path; it is never copied into an argument list or logged.
 */
export function signMldsaMessage(message, keyPath, helper) {
  if (!Buffer.isBuffer(message) || message.length !== 32)
    return refuse("the ML-DSA-65 statement message must be 32 bytes");
  if (keyPath === undefined || keyPath === "")
    return refuse("--mldsa-key <secret-key-file> is required to add an ML-DSA-65 signature");
  const binary = helper || process.env.MARULA_BIN || "marula";
  const dir = mkdtempSync(join(tmpdir(), "marula-plugin-mldsa-"));
  try {
    const input = join(dir, "message.bin");
    const output = join(dir, "message.mldsa");
    writeFileSync(input, message, { mode: 0o600 });
    try {
      execFileSync(binary, ["artifact", "sign", "--key", keyPath, "--input", input, "--out", output], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
    } catch (error) {
      const detail = String(error.stderr || error.message || error).trim().split("\n")[0];
      return refuse(
        `could not run the ML-DSA-65 signer (${binary} artifact sign): ${detail}. ` +
          "Install the marula CLI or pass --mldsa-helper <path>.",
      );
    }
    return normalizeMldsaSignature(readFileSync(output, "utf8"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Returns a copy of `catalog` with `artifact.statement` and
 * `artifact.signature` set. Throws (via fail) on a shape the host would refuse.
 * When `mldsaSignature` is supplied (already validated hex) it rides beside the
 * Ed25519 signature in the object form; `mldsaKeyId` optionally names the
 * ML-DSA-65 trust entry so the host narrows to it instead of sweeping.
 */
export function signCatalog(catalog, privateKey, keyId, mldsaSignature, mldsaKeyId) {
  if (catalog === null || typeof catalog !== "object" || Array.isArray(catalog))
    return refuse("the catalog must be a JSON object");
  const artifact = catalog.artifact;
  if (artifact === null || typeof artifact !== "object" || Array.isArray(artifact))
    return refuse("the catalog must carry an `artifact` object");
  if (typeof artifact.digest !== "string")
    return refuse("the catalog must carry `artifact.digest` (the artifact's sha256 hex)");

  const manifestDigest = manifestSha256(catalog.manifest);
  const message = statementMessage(artifact.digest, manifestDigest);
  const signature = sign(null, message, privateKey).toString("hex");
  const mldsa = mldsaSignature === undefined ? undefined : normalizeMldsaSignature(mldsaSignature);

  let signatureField;
  if (mldsa === undefined && (keyId === undefined || keyId === null || keyId === "")) {
    signatureField = signature;
  } else {
    signatureField = {
      ...(keyId === undefined || keyId === null || keyId === "" ? {} : { key_id: keyId }),
      signature,
      ...(mldsa === undefined ? {} : { mldsa_signature: mldsa }),
      ...(mldsa === undefined || mldsaKeyId === undefined || mldsaKeyId === null || mldsaKeyId === ""
        ? {}
        : { mldsa_key_id: mldsaKeyId }),
    };
  }

  const signed = {
    ...artifact,
    statement: { version: 2, manifest_sha256: manifestDigest },
    signature: signatureField,
  };
  return { catalog: { ...catalog, artifact: signed }, manifestDigest, signature, mldsaSignature: mldsa };
}

function main(argv) {
  const [input, ...rest] = argv;
  if (!input) {
    fail(
      "usage: node bin/sign.mjs <catalog.json> --key <private-key.pem> [--key-id <id>] [--out <path>] [--mldsa-key <secret-key-file>] [--mldsa-key-id <id>] [--mldsa-helper <marula-binary>]",
    );
  }
  let keyPath;
  let keyId;
  let out;
  let mldsaKeyPath;
  let mldsaKeyId;
  let mldsaHelper;
  let i = 0;
  const takeValue = (flag) => {
    const value = rest[i + 1];
    if (value === undefined || value === "" || value.startsWith("--"))
      fail(`${flag} requires a value`);
    i += 1;
    return value;
  };
  for (; i < rest.length; i += 1) {
    const flag = rest[i];
    if (flag === "--key") keyPath = takeValue(flag);
    else if (flag === "--key-id") keyId = takeValue(flag);
    else if (flag === "--out") out = takeValue(flag);
    else if (flag === "--mldsa-key") mldsaKeyPath = takeValue(flag);
    else if (flag === "--mldsa-key-id") mldsaKeyId = takeValue(flag);
    else if (flag === "--mldsa-helper") mldsaHelper = takeValue(flag);
    else fail(`unknown argument ${flag}`);
  }
  if (keyPath === undefined) fail("--key <private-key.pem> is required");

  const catalog = JSON.parse(readFileSync(input, "utf8"));
  const privateKey = createPrivateKey({ key: readFileSync(keyPath, "utf8"), format: "pem" });
  if (privateKey.asymmetricKeyType !== "ed25519")
    fail(`the key is ${privateKey.asymmetricKeyType}, not ed25519`);

  const manifestDigest = manifestSha256(catalog.manifest);
  const mldsaSignature =
    mldsaKeyPath === undefined
      ? undefined
      : signMldsaMessage(
          statementMessage(catalog.artifact?.digest, manifestDigest),
          mldsaKeyPath,
          mldsaHelper,
        );

  const { catalog: signed, manifestDigest: digest } = signCatalog(
    catalog,
    privateKey,
    keyId,
    mldsaSignature,
    mldsaKeyId,
  );
  const body = `${JSON.stringify(signed, null, 2)}\n`;
  if (out === undefined) process.stdout.write(body);
  else writeFileSync(out, body);
  console.error(`plugin-kit sign: manifest sha256 ${digest}`);
  if (mldsaSignature !== undefined) console.error("plugin-kit sign: added ML-DSA-65 signature");
  if (out !== undefined) console.error(`plugin-kit sign: wrote ${out}`);
}

function invokedDirectly() {
  if (!process.argv[1]) return false;
  try {
    // npm exposes bin entries through a symlink; resolve it before comparing
    // with import.meta.url, which Node has already resolved to the real file.
    return realpathSync(process.argv[1]) === fileURLToPath(import.meta.url);
  } catch {
    return false;
  }
}

if (invokedDirectly()) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    fail(error);
  }
}
