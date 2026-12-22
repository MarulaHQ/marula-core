#!/usr/bin/env node
/**
 * Publish the installer update channel (ADR 0039, issue #281).
 *
 * One release publishes one pointer per platform. A pointer is the envelope the
 * installer check reads:
 *
 *   { "schema": "marula.channel/1", "manifest": "...", "signature": "..." }
 *
 * `manifest` is the exact text of the signed `release.json`, and `signature` is
 * its `.sig`. When the release also published `release.json.mldsa`, that
 * detached ML-DSA-65 signature rides as the optional `mldsa_signature` field.
 * The client verifies the signature over those bytes before it parses the
 * document, so this script copies them without re-serialising the manifest.
 *
 * The pointer is last, after the release page carries the artifact, the
 * checksums and the signed manifest. A failed upload leaves the previous
 * pointer in place: a channel that says "nothing new" is a slow update, while a
 * pointer to a missing file is a broken one.
 *
 *   node scripts/release/channel.mjs --dir dist/release --version 0.4.0 \
 *     --channel stable
 *   node scripts/release/channel.mjs --dir dist/release --version 0.4.0 --dry-run
 *
 * Needs `wrangler` on the path and CLOUDFLARE_API_TOKEN in the environment for
 * a real publish. Nothing here reads the signing key.
 */
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const BUCKET = "marula-updates";

function parseArgs(argv) {
  const out = { channel: "stable", dryRun: false };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    const value = () => {
      const next = argv[i + 1];
      if (next === undefined || next.startsWith("--")) throw new Error(`${flag} needs a value`);
      i += 1;
      return next;
    };
    switch (flag) {
      case "--dir": out.dir = value(); break;
      case "--version": out.version = value(); break;
      case "--channel": out.channel = value(); break;
      case "--dry-run": out.dryRun = true; break;
      case "-h":
      case "--help":
        console.log("usage: channel.mjs --dir dist/release --version X [--channel stable] [--dry-run]");
        process.exit(0);
        break;
      default:
        throw new Error(`unknown flag ${flag}`);
    }
  }
  if (!out.dir) throw new Error("--dir is required");
  if (!out.version) throw new Error("--version is required");
  if (!out.channel) throw new Error("--channel must name a channel");
  return out;
}

const run = (args, dry) => {
  const line = ["wrangler", ...args].join(" ");
  if (dry) {
    console.log(`would run: ${line}`);
    return "";
  }
  return execFileSync("wrangler", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
};

/** The platforms a release document publishes, from its `assets` map. */
function platforms(manifest) {
  const assets = manifest.assets ?? {};
  const names = Object.keys(assets);
  if (names.length === 0) throw new Error("release.json publishes no assets");
  return names;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const manifestPath = join(args.dir, "release.json");
  const signaturePath = `${manifestPath}.sig`;
  if (!existsSync(manifestPath)) throw new Error(`no ${manifestPath}`);
  if (!existsSync(signaturePath)) {
    throw new Error(
      `no ${signaturePath}. The channel points at a signed manifest; publish after the signing step.`,
    );
  }
  const text = readFileSync(manifestPath, "utf8");
  const manifest = JSON.parse(text);
  if (String(manifest.version) !== args.version) {
    throw new Error(`release.json names ${manifest.version}, not ${args.version}`);
  }
  if ((manifest.channel ?? "stable") !== args.channel) {
    throw new Error(
      `release.json names channel ${manifest.channel ?? "stable"}, not ${args.channel}. ` +
        "Publish it under the channel it was assembled for.",
    );
  }
  const signature = readFileSync(signaturePath, "utf8").trim();
  if (!signature) throw new Error(`${signaturePath} is empty`);
  const mldsaPath = `${manifestPath}.mldsa`;
  let mldsaSignature;
  if (existsSync(mldsaPath)) {
    mldsaSignature = readFileSync(mldsaPath, "utf8").trim();
    if (!mldsaSignature) throw new Error(`${mldsaPath} is empty`);
  }

  // Build every envelope before uploading any. A missing field is a refusal
  // with nothing published, rather than a half-changed channel.
  const envelopes = platforms(manifest).map((platform) => ({
    platform,
    key: `installer/${args.channel}/${platform}.json`,
    body: `${JSON.stringify({
      schema: "marula.channel/1",
      manifest: text,
      signature,
      ...(mldsaSignature === undefined ? {} : { mldsa_signature: mldsaSignature }),
    })}\n`,
  }));

  const dir = mkdtempSync(join(tmpdir(), "marula-channel-"));
  try {
    for (const envelope of envelopes) {
      const file = join(dir, `${envelope.platform}.json`);
      writeFileSync(file, envelope.body);
      // The pointer changes on every release, so it is not cached. The bytes it
      // names are immutable and cached by the artifact host instead.
      run(
        [
          "r2",
          "object",
          "put",
          `${BUCKET}/${envelope.key}`,
          "--file",
          file,
          "--content-type",
          "application/json",
          "--cache-control",
          "no-store",
          "--remote",
        ],
        args.dryRun,
      );
      console.log(`${envelope.platform} → ${args.channel} ${args.version}`);
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

try {
  main();
} catch (error) {
  console.error(`channel publish failed: ${error.message}`);
  process.exit(1);
}
