#!/usr/bin/env node
/**
 * publish-packages.mjs — move apt/dnf package repositories into object storage.
 *
 * Two subcommands keep a release incremental without needing a local mirror:
 *
 *   fetch   download the pool and package files named by the currently
 *           published indexes, so the new release can be layered over them
 *   upload  put a finished repository into an R2 bucket through wrangler,
 *           package payloads first and indexes last
 *
 * The upload order matters: a client that reads a new Packages or repomd.xml
 * must never see it before the package file it names. `--dry-run` prints the
 * plan without calling wrangler.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { gunzipSync } from "node:zlib";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";

function fail(message) {
  throw new Error(message);
}

function parseArgs(argv, allowed) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (!flag.startsWith("--")) fail(`unexpected argument ${flag}`);
    const key = flag.slice(2);
    if (!(key in allowed)) fail(`unknown flag ${flag}`);
    if (allowed[key] === "boolean") {
      out[key] = true;
      continue;
    }
    const value = argv[i + 1];
    if (value === undefined || value.startsWith("--")) fail(`${flag} needs a value`);
    out[key] = value;
    i += 1;
  }
  return out;
}

function requireValue(args, name) {
  if (!args[name]) fail(`--${name} is required`);
  return args[name];
}

async function fetchOptional(url) {
  let response;
  try {
    response = await fetch(url, { redirect: "follow" });
  } catch (error) {
    fail(`${url} could not be reached: ${error.message}`);
  }
  if (response.status === 404) return null;
  if (!response.ok) fail(`${url} answered HTTP ${response.status}`);
  return Buffer.from(await response.arrayBuffer());
}

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function createObjectReader(base, r2Bucket) {
  if (!r2Bucket) {
    return {
      label: base,
      async get(rel) {
        return fetchOptional(`${base}/${rel}`);
      },
      close() {},
    };
  }
  const work = mkdtempSync(join(tmpdir(), "marula-r2-read-"));
  let counter = 0;
  return {
    label: `r2://${r2Bucket}`,
    async get(rel) {
      counter += 1;
      const dest = join(work, `object-${counter}`);
      try {
        execFileSync("wrangler", ["r2", "object", "get", `${r2Bucket}/${rel}`, "--remote", "--file", dest], {
          stdio: ["ignore", "pipe", "pipe"],
        });
      } catch (error) {
        const stderr = error.stderr?.toString() || "";
        rmSync(dest, { force: true });
        if (/specified key does not exist/i.test(stderr)) return null;
        fail(`could not read ${r2Bucket}/${rel} through wrangler: ${stderr.trim() || error.message}`);
      }
      const bytes = readFileSync(dest);
      rmSync(dest, { force: true });
      return bytes;
    },
    close() {
      rmSync(work, { recursive: true, force: true });
    },
  };
}

async function download(reader, rel, dest, expectedSha256) {
  const bytes = await reader.get(rel);
  if (bytes === null) fail(`${reader.label}/${rel} is named by the index but is missing`);
  if (expectedSha256) {
    const actual = sha256Hex(bytes);
    if (actual !== expectedSha256.toLowerCase()) {
      fail(`${reader.label}/${rel} sha256 is ${actual}, index names ${expectedSha256}`);
    }
  }
  mkdirSync(dirname(dest), { recursive: true });
  writeFileSync(dest, bytes);
}

function createSignatureVerifier(publicKeyPath) {
  if (!existsSync(publicKeyPath)) fail(`public key is missing: ${publicKeyPath}`);
  const home = mkdtempSync(join(tmpdir(), "marula-pkg-verify-"));
  chmodSync(home, 0o700);
  try {
    execFileSync("gpg", ["--batch", "--homedir", home, "--import", publicKeyPath], {
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (error) {
    rmSync(home, { recursive: true, force: true });
    fail(`could not import the trusted package key ${publicKeyPath}: ${error.stderr?.toString().trim() || error.message}`);
  }
  let counter = 0;
  const nextPath = (prefix) => {
    counter += 1;
    return join(home, `${prefix}-${counter}`);
  };
  const run = (args, label) => {
    try {
      execFileSync("gpg", ["--batch", "--homedir", home, ...args], {
        stdio: ["ignore", "pipe", "pipe"],
      });
    } catch (error) {
      const detail = error.stderr?.toString().trim() || error.message;
      fail(`${label} did not verify with ${publicKeyPath}: ${detail}`);
    }
  };
  const requireValidSig = (statusPath, label) => {
    const status = readFileSync(statusPath, "utf8");
    if (!/^\[GNUPG:\] VALIDSIG /m.test(status)) {
      fail(`${label} did not produce a verified signature with ${publicKeyPath}`);
    }
  };
  return {
    verifyDetached(bytes, signature, label) {
      const dataPath = nextPath("data");
      const signaturePath = nextPath("signature");
      const statusPath = nextPath("status");
      writeFileSync(dataPath, bytes);
      writeFileSync(signaturePath, signature);
      run(["--status-file", statusPath, "--verify", signaturePath, dataPath], label);
      requireValidSig(statusPath, label);
    },
    verifyClearsigned(bytes, label) {
      const text = bytes.toString("utf8");
      const begin = "-----BEGIN PGP SIGNED MESSAGE-----";
      const signatureBegin = "-----BEGIN PGP SIGNATURE-----";
      const signatureEnd = "-----END PGP SIGNATURE-----";
      if (!text.startsWith(`${begin}\n`) && !text.startsWith(`${begin}\r\n`)) {
        fail(`${label} is not a clearsigned message`);
      }
      const signatureBeginAt = text.indexOf(signatureBegin);
      const signatureEndAt = text.indexOf(signatureEnd);
      if (
        signatureBeginAt < 0 ||
        signatureEndAt < 0 ||
        text.indexOf(signatureBegin, signatureBeginAt + 1) !== -1 ||
        text.indexOf(signatureEnd, signatureEndAt + 1) !== -1 ||
        text.slice(signatureEndAt + signatureEnd.length).trim() !== ""
      ) {
        fail(`${label} carries unsigned data outside its clearsigned message`);
      }
      const signedPath = nextPath("signed");
      const statusPath = nextPath("status");
      const outputPath = nextPath("plain");
      writeFileSync(signedPath, bytes);
      run(["--status-file", statusPath, "--output", outputPath, "--decrypt", signedPath], label);
      requireValidSig(statusPath, label);
      return readFileSync(outputPath, "utf8");
    },
    close() {
      rmSync(home, { recursive: true, force: true });
    },
  };
}

export function parseReleaseHashes(text, algorithm = "SHA256") {
  const hashes = {};
  let inSection = false;
  for (const line of text.split(/\r?\n/)) {
    if (line && !/^[ \t]/.test(line)) {
      inSection = line.startsWith(`${algorithm}:`);
      continue;
    }
    if (!inSection) continue;
    const match = /^[ \t]+([0-9a-fA-F]+)[ \t]+\d+[ \t]+(.+)$/.exec(line);
    if (match) hashes[match[2].trim()] = match[1].toLowerCase();
  }
  return hashes;
}

export function parseAptPackages(text) {
  const entries = [];
  for (const stanza of text.split(/\n\s*\n/)) {
    if (!stanza.trim()) continue;
    const fields = {};
    let current = "";
    for (const line of stanza.split("\n")) {
      if (/^[ \t]/.test(line) && current) {
        fields[current] += `\n${line}`;
      } else {
        const match = /^([A-Za-z0-9-]+):\s*(.*)$/.exec(line);
        if (match) {
          current = match[1];
          fields[current] = match[2];
        }
      }
    }
    if (fields.Filename) entries.push({ filename: fields.Filename, sha256: fields.SHA256 });
  }
  return entries;
}

export function parseRpmPrimary(xml) {
  const entries = [];
  for (const pkg of xml.matchAll(/<package\b[^>]*>[\s\S]*?<\/package>/g)) {
    const block = pkg[0];
    const location = /<location\s+href="([^"]+\.rpm)"/.exec(block);
    if (!location) continue;
    const checksum =
      /<checksum[^>]*\btype="sha256"[^>]*>([0-9a-fA-F]{64})<\/checksum>/.exec(block) ||
      /<checksum[^>]*>([0-9a-fA-F]{64})<\/checksum>/.exec(block);
    entries.push({
      href: location[1],
      sha256: checksum ? checksum[1].toLowerCase() : null,
    });
  }
  return entries;
}

export function parseRepomdPrimaryData(xml) {
  const block = /<data\s+type="primary"[^>]*>([\s\S]*?)<\/data>/.exec(xml);
  if (!block) return null;
  const location = /<location\s+href="([^"]+)"/.exec(block[1]);
  const checksum =
    /<checksum[^>]*\btype="sha256"[^>]*>([0-9a-fA-F]{64})<\/checksum>/.exec(block[1]) ||
    /<checksum[^>]*>([0-9a-fA-F]{64})<\/checksum>/.exec(block[1]);
  return {
    href: location ? location[1] : null,
    sha256: checksum ? checksum[1].toLowerCase() : null,
  };
}

export function parseRepomdPrimary(xml) {
  const data = parseRepomdPrimaryData(xml);
  return data ? data.href : null;
}

async function fetchRepository(args) {
  const kind = requireValue(args, "kind");
  const base = requireValue(args, "base-url").replace(/\/+$/, "");
  const r2Bucket = args["r2-bucket"] || null;
  const out = resolve(requireValue(args, "out"));
  const allowEmpty = Boolean(args["allow-empty"]);
  const reader = createObjectReader(base, r2Bucket);
  let verifier = null;
  mkdirSync(out, { recursive: true });
  let packages = 0;
  try {
    verifier = createSignatureVerifier(resolve(requireValue(args, "public-key")));
    if (kind === "apt") {
      const distRoot = "dists/stable";
      const [inRelease, release, releaseGpg, keyring] = await Promise.all([
        reader.get(`${distRoot}/InRelease`),
        reader.get(`${distRoot}/Release`),
        reader.get(`${distRoot}/Release.gpg`),
        reader.get("marula-archive-keyring.asc"),
      ]);
      let releaseText = null;
      if (inRelease) {
        releaseText = verifier.verifyClearsigned(inRelease, `${reader.label}/${distRoot}/InRelease`);
      } else if (release || releaseGpg || keyring) {
        fail(
          `existing repository at ${reader.label} has metadata but no signed InRelease; refusing to replace its indexes`,
        );
      } else if (!allowEmpty) {
        fail(`no published repository index at ${reader.label}; pass --allow-empty only for a first publication`);
      }
      if (releaseText !== null) {
        const hashes = parseReleaseHashes(releaseText, "SHA256");
        for (const arch of ["amd64", "arm64"]) {
          const indexPath = `main/binary-${arch}/Packages`;
          const expected = hashes[indexPath];
          if (!expected) fail(`${reader.label}/${distRoot}/InRelease names no SHA256 for ${indexPath}`);
          const byHashRel = `${distRoot}/main/binary-${arch}/by-hash/SHA256/${expected}`;
          const indexBytes = await reader.get(byHashRel);
          if (!indexBytes) {
            fail(
              `${reader.label}/${byHashRel} is missing from an existing repository; the canonical Packages path cannot be trusted when it disagrees with the signed Release`,
            );
          }
          const actual = sha256Hex(indexBytes);
          if (actual !== expected) {
            fail(`${reader.label}/${byHashRel} sha256 is ${actual}, signed Release names ${expected}`);
          }
          const entries = parseAptPackages(indexBytes.toString("utf8"));
          for (const entry of entries) {
            if (entry.filename.includes("..") || entry.filename.startsWith("/")) {
              fail(`unsafe package path in ${indexPath}: ${entry.filename}`);
            }
            if (!entry.sha256 || !/^[0-9a-f]{64}$/i.test(entry.sha256)) {
              fail(`${indexPath} names ${entry.filename} without a SHA256 checksum`);
            }
            await download(reader, entry.filename, join(out, entry.filename), entry.sha256);
            packages += 1;
          }
        }
      }
    } else if (kind === "rpm") {
      const arches = ["x86_64", "aarch64"];
      const rootKey = await reader.get("marula-archive-keyring.asc");
      const currentSigned = await reader.get("recovery/current.asc");
      let selected = null;
      if (currentSigned) {
        const currentLabel = `${reader.label}/recovery/current.asc`;
        const manifestText = verifier.verifyClearsigned(currentSigned, currentLabel);
        let manifest;
        try {
          manifest = JSON.parse(manifestText);
        } catch (error) {
          fail(`${currentLabel} is not valid JSON: ${error.message}`);
        }
        if (
          !manifest ||
          manifest.schema !== "marula.rpm-recovery/1" ||
          typeof manifest.architectures !== "object" ||
          manifest.architectures === null
        ) {
          fail(`${currentLabel} carries an unsupported recovery manifest`);
        }
        selected = new Map();
        for (const arch of arches) {
          const entry = manifest.architectures[arch];
          if (
            !entry ||
            typeof entry.repomd !== "string" ||
            !entry.repomd.startsWith("recovery/") ||
            entry.repomd.includes("..") ||
            entry.repomd.startsWith("/") ||
            !/^[0-9a-f]{64}$/i.test(entry.sha256 ?? "")
          ) {
            fail(`${currentLabel} names no complete ${arch} generation`);
          }
          const repomd = await reader.get(entry.repomd);
          if (!repomd) fail(`${reader.label}/${entry.repomd} is missing from the selected recovery generation`);
          const actual = sha256Hex(repomd);
          if (actual !== entry.sha256.toLowerCase()) {
            fail(`${reader.label}/${entry.repomd} sha256 is ${actual}, recovery manifest names ${entry.sha256}`);
          }
          const signature = await reader.get(`${entry.repomd}.asc`);
          if (!signature) fail(`${reader.label}/${entry.repomd}.asc is missing from the selected recovery generation`);
          verifier.verifyDetached(repomd, signature, `${reader.label}/${entry.repomd}`);
          selected.set(arch, { repomd, label: `${reader.label}/${entry.repomd}` });
        }
      } else {
        const repomds = await Promise.all(
          arches.map((arch) => reader.get(`${arch}/repodata/repomd.xml`)),
        );
        const present = repomds.filter(Boolean).length;
        if (present === 0) {
          if (rootKey) {
            fail(
              `existing repository at ${reader.label} has root metadata but no signed recovery manifest or repomd.xml; refusing to replace its indexes`,
            );
          }
          if (!allowEmpty) {
            fail(`no published repository index at ${reader.label}; pass --allow-empty only for a first publication`);
          }
        } else {
          selected = new Map();
          for (let index = 0; index < arches.length; index += 1) {
            const arch = arches[index];
            const liveRel = `${arch}/repodata/repomd.xml`;
            const repomd = repomds[index];
            if (!repomd) fail(`${reader.label}/${liveRel} is missing from an existing repository`);
            const liveSignature = await reader.get(`${liveRel}.asc`);
            if (!liveSignature) {
              fail(`${reader.label}/${liveRel}.asc is missing and no signed recovery manifest is available`);
            }
            verifier.verifyDetached(repomd, liveSignature, `${reader.label}/${liveRel}`);
            selected.set(arch, { repomd, label: `${reader.label}/${liveRel}` });
          }
        }
      }
      if (selected) {
        for (const arch of arches) {
          const chosen = selected.get(arch);
          const primary = parseRepomdPrimaryData(chosen.repomd.toString("utf8"));
          if (!primary || !primary.href) fail(`${chosen.label} names no primary metadata`);
          if (!primary.sha256) fail(`${chosen.label} names no SHA256 for its primary metadata`);
          if (primary.href.includes("..") || primary.href.startsWith("/")) {
            fail(`unsafe primary metadata path in ${chosen.label}: ${primary.href}`);
          }
          if (!primary.href.endsWith(".gz")) {
            fail(`unsupported primary metadata compression: ${primary.href} (expected .gz)`);
          }
          const primaryRel = `${arch}/${primary.href}`;
          const primaryBytes = await reader.get(primaryRel);
          if (!primaryBytes) fail(`${reader.label}/${primaryRel} returned 404`);
          const actual = sha256Hex(primaryBytes);
          if (actual !== primary.sha256) {
            fail(`${reader.label}/${primaryRel} sha256 is ${actual}, repomd.xml names ${primary.sha256}`);
          }
          const xml = gunzipSync(primaryBytes).toString("utf8");
          for (const entry of parseRpmPrimary(xml)) {
            if (entry.href.includes("..") || entry.href.startsWith("/")) {
              fail(`unsafe package path in ${arch} primary metadata: ${entry.href}`);
            }
            if (!entry.sha256) {
              fail(`${arch} primary metadata names ${entry.href} without a sha256 checksum`);
            }
            await download(reader, `${arch}/${entry.href}`, join(out, arch, entry.href), entry.sha256);
            // Preserve a published detached PQ signature so a later PQ-enabled
            // release keeps it; a classical-only rebuild removes it locally.
            const sidecar = await reader.get(`${arch}/${entry.href}.pq.asc`);
            if (sidecar !== null) {
              const sidecarDest = join(out, arch, `${entry.href}.pq.asc`);
              mkdirSync(dirname(sidecarDest), { recursive: true });
              writeFileSync(sidecarDest, sidecar);
            }
            packages += 1;
          }
        }
      }
    } else {
      fail("--kind must be apt or rpm");
    }
    console.log(`fetched ${packages} package(s) from ${reader.label}`);
  } finally {
    if (verifier) verifier.close();
    reader.close();
  }
}

export function classifyUpload(rel) {
  const clean = rel.split(sep).join("/");
  const base = clean.split("/").pop();
  if (/\.(deb|rpm)$/.test(clean) || clean.startsWith("pool/")) return 0;
  if (/marula-archive-keyring[^/]*\.(asc|gpg)$/.test(clean)) return 1;
  if (/\.rpm\.pq\.asc$/.test(clean)) return 2;
  if (clean.includes("/by-hash/")) return 2;
  if (clean.startsWith("recovery/current.")) return 3;
  if (clean.startsWith("recovery/")) return 2;
  if (base === "Packages" || base === "Packages.gz") return 3;
  if (base === "Release") return 4;
  if (base === "Release.gpg" || base === "Release.pq.asc") return 5;
  if (base === "InRelease") return 6;
  if (base === "InRelease.pq.asc") return 7;
  if (base === "repomd.xml") return 4;
  if (base === "repomd.xml.asc" || base === "repomd.xml.pq.asc") return 5;
  return 2;
}

function contentType(rel) {
  const base = rel.split("/").pop();
  if (rel.endsWith(".deb")) return "application/vnd.debian.binary-package";
  if (rel.endsWith(".rpm")) return "application/x-rpm";
  if (rel.endsWith(".gz")) return "application/gzip";
  if (rel.endsWith(".xz")) return "application/x-xz";
  if (rel.endsWith(".bz2")) return "application/x-bzip2";
  if (rel.endsWith(".sqlite")) return "application/vnd.sqlite3";
  if (rel.endsWith(".asc") || rel.endsWith(".gpg") || base === "InRelease" || base === "Release" || base.startsWith("Packages")) {
    return "text/plain; charset=utf-8";
  }
  if (rel.endsWith(".xml")) return "application/xml";
  return "application/octet-stream";
}

function cacheControl(rel) {
  if (rel.startsWith("pool/") || /\.(deb|rpm)$/.test(rel)) {
    return "public, max-age=31536000, immutable";
  }
  return "no-cache";
}

function walk(dir) {
  const found = [];
  const visit = (current) => {
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      const abs = join(current, entry.name);
      if (entry.isDirectory()) visit(abs);
      else if (entry.isFile()) found.push(relative(dir, abs));
    }
  };
  visit(dir);
  return found;
}

export function obsoletePqSidecars(rels, { classicalOnly = false } = {}) {
  const present = new Set(rels.map((rel) => rel.split(sep).join("/")));
  const candidates = new Set();
  for (const rel of present) {
    if (/^dists\/[^/]+\/Release$/.test(rel)) {
      candidates.add(`${rel}.pq.asc`);
      candidates.add(rel.replace(/\/Release$/, "/InRelease.pq.asc"));
    }
    if (/^dists\/[^/]+\/InRelease$/.test(rel)) {
      candidates.add(`${rel}.pq.asc`);
    }
    if (/^[^/]+\/repodata\/repomd\.xml$/.test(rel)) {
      candidates.add(`${rel}.pq.asc`);
    }
    // Per-RPM sidecars are fetched alongside their packages when published;
    // only the explicit classical-only fallback removes them.
    if (classicalOnly && /\.rpm$/.test(rel)) candidates.add(`${rel}.pq.asc`);
    if (rel === "recovery/current.asc") candidates.add("recovery/current.pq.asc");
  }
  return [...candidates].filter((rel) => !present.has(rel)).sort();
}

function uploadRepository(args) {
  const dir = resolve(requireValue(args, "dir"));
  const bucket = requireValue(args, "bucket");
  const prefix = args.prefix ? args.prefix.replace(/^\/+|\/+$/g, "") : "";
  if (!existsSync(dir)) fail(`repository directory is missing: ${dir}`);
  const files = walk(dir)
    .map((rel) => ({ rel: rel.split(sep).join("/"), order: classifyUpload(rel.split(sep).join("/")) }))
    .sort((a, b) => a.order - b.order || (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0));
  if (files.length === 0) fail(`${dir} holds no repository files`);
  const obsolete = obsoletePqSidecars(files.map((file) => file.rel), {
    classicalOnly: Boolean(args["classical-only"]),
  });
  if (args["dry-run"]) {
    for (const file of files) {
      const key = prefix ? `${prefix}/${file.rel}` : file.rel;
      console.log(`would upload ${key} (${contentType(file.rel)}; ${cacheControl(file.rel)})`);
    }
    for (const rel of obsolete) {
      const key = prefix ? `${prefix}/${rel}` : rel;
      console.log(`would delete ${key} (obsolete post-quantum sidecar)`);
    }
    return;
  }
  for (const file of files) {
    const abs = join(dir, file.rel);
    const key = prefix ? `${prefix}/${file.rel}` : file.rel;
    execFileSync(
      "wrangler",
      [
        "r2",
        "object",
        "put",
        `${bucket}/${key}`,
        "--file",
        abs,
        "--content-type",
        contentType(file.rel),
        "--cache-control",
        cacheControl(file.rel),
        "--remote",
      ],
      { stdio: ["ignore", "pipe", "pipe"], encoding: "utf8" },
    );
    console.log(`uploaded ${bucket}/${key}`);
  }
  for (const rel of obsolete) {
    const key = prefix ? `${prefix}/${rel}` : rel;
    execFileSync("wrangler", ["r2", "object", "delete", `${bucket}/${key}`, "--remote"], {
      stdio: ["ignore", "pipe", "pipe"],
      encoding: "utf8",
    });
    console.log(`deleted obsolete ${bucket}/${key}`);
  }
}

function selfTest() {
  const apt = parseAptPackages(
    "Package: marula\nVersion: 1.0.0\nFilename: pool/main/m/marula/marula_1.0.0_amd64.deb\nSHA256: " +
      "a".repeat(64) +
      "\n\nPackage: other\nVersion: 1.0.0\nFilename: pool/main/o/other/other_1.0.0_amd64.deb\n\n",
  );
  if (apt.length !== 2 || apt[0].filename !== "pool/main/m/marula/marula_1.0.0_amd64.deb") {
    fail("self-test: apt Packages parser lost an entry");
  }
  const sum = "b".repeat(64);
  const primary = parseRpmPrimary(
    `<package><checksum type="sha256">${sum}</checksum><location href="marula-1.0.0-1.x86_64.rpm"/></package>`,
  );
  if (primary.length !== 1 || primary[0].sha256 !== sum) {
    fail("self-test: rpm primary parser lost the package checksum");
  }
  const repomd = parseRepomdPrimary(
    `<data type="primary"><checksum type="sha256">${"c".repeat(64)}</checksum><location href="repodata/abc-primary.xml.gz"/></data>`,
  );
  if (repomd !== "repodata/abc-primary.xml.gz") fail("self-test: repomd primary lookup failed");
  const primaryData = parseRepomdPrimaryData(
    `<data type="primary"><checksum type="sha256">${"c".repeat(64)}</checksum><location href="repodata/abc-primary.xml.gz"/></data>`,
  );
  if (primaryData.sha256 !== "c".repeat(64)) fail("self-test: repomd primary checksum lost");
  const releaseHashes = parseReleaseHashes(
    `Origin: Marula\nSHA256:\n ${"d".repeat(64)} 123 main/binary-amd64/Packages\n ${"e".repeat(64)} 456 main/binary-arm64/Packages\n`,
  );
  if (releaseHashes["main/binary-arm64/Packages"] !== "e".repeat(64)) {
    fail("self-test: signed Release hash map lost an architecture");
  }
  if (classifyUpload("pool/main/m/marula/marula_1.0.0_amd64.deb") >= classifyUpload("dists/stable/InRelease")) {
    fail("self-test: package payloads must upload before indexes");
  }
  if (
    classifyUpload("dists/stable/main/binary-amd64/by-hash/SHA256/" + "a".repeat(64)) >=
    classifyUpload("dists/stable/InRelease")
  ) {
    fail("self-test: by-hash indexes must upload before InRelease");
  }
  if (classifyUpload("x86_64/repodata/repomd.xml") >= classifyUpload("x86_64/repodata/repomd.xml.asc")) {
    fail("self-test: repomd.xml must upload before its signature");
  }
  if (classifyUpload("x86_64/repodata/repomd.xml") >= classifyUpload("x86_64/repodata/repomd.xml.pq.asc")) {
    fail("self-test: repomd.xml must upload before its post-quantum signature");
  }
  if (
    classifyUpload("recovery/aaaaaaaa/x86_64/repomd.xml.pq.asc") >=
      classifyUpload("recovery/current.pq.asc") ||
    classifyUpload("recovery/current.pq.asc") >= classifyUpload("x86_64/repodata/repomd.xml")
  ) {
    fail("self-test: rpm recovery generation and pointer must upload before the live root");
  }
  if (
    classifyUpload("dists/stable/Release") >= classifyUpload("dists/stable/Release.pq.asc") ||
    classifyUpload("dists/stable/Release.pq.asc") >= classifyUpload("dists/stable/InRelease") ||
    classifyUpload("dists/stable/InRelease") >= classifyUpload("dists/stable/InRelease.pq.asc")
  ) {
    fail("self-test: apt metadata post-quantum signatures must follow their metadata and stay ahead of InRelease's sidecar");
  }
  if (classifyUpload("dists/stable/main/binary-amd64/Packages") >= classifyUpload("dists/stable/InRelease")) {
    fail("self-test: InRelease must upload after Packages");
  }
  if (classifyUpload("dists/stable/marula-archive-keyring-pq.asc") !== classifyUpload("dists/stable/marula-archive-keyring.asc")) {
    fail("self-test: both archive keyrings must upload before repository indexes");
  }
  const pqPresent = [
    "dists/stable/Release",
    "dists/stable/InRelease",
    "dists/stable/Release.pq.asc",
    "dists/stable/InRelease.pq.asc",
    "x86_64/repodata/repomd.xml",
    "x86_64/repodata/repomd.xml.pq.asc",
    "recovery/current.asc",
    "recovery/current.pq.asc",
  ];
  if (obsoletePqSidecars(pqPresent).length !== 0) {
    fail("self-test: live post-quantum sidecars were treated as obsolete");
  }
  const stalled = obsoletePqSidecars([
    "dists/stable/Release",
    "dists/stable/InRelease",
    "x86_64/repodata/repomd.xml",
    "x86_64/marula-1.0.0-1.x86_64.rpm",
    "recovery/current.asc",
  ]);
  for (const rel of [
    "dists/stable/Release.pq.asc",
    "dists/stable/InRelease.pq.asc",
    "x86_64/repodata/repomd.xml.pq.asc",
    "recovery/current.pq.asc",
  ]) {
    if (!stalled.includes(rel)) fail(`self-test: obsolete PQ sidecar was not selected: ${rel}`);
  }
  if (stalled.includes("x86_64/marula-1.0.0-1.x86_64.rpm.pq.asc")) {
    fail("self-test: per-RPM PQ sidecars must be preserved outside classical-only mode");
  }
  const stalledClassical = obsoletePqSidecars(
    ["x86_64/marula-1.0.0-1.x86_64.rpm"],
    { classicalOnly: true },
  );
  if (!stalledClassical.includes("x86_64/marula-1.0.0-1.x86_64.rpm.pq.asc")) {
    fail("self-test: classical-only upload must select obsolete per-RPM PQ sidecars");
  }
  if (classifyUpload("x86_64/marula-1.0.0-1.x86_64.rpm.pq.asc") <= classifyUpload("x86_64/marula-1.0.0-1.x86_64.rpm")) {
    fail("self-test: a per-RPM PQ signature must upload after its package");
  }
  console.log("self-test: ok");
}

const USAGE = `Usage
  node scripts/release/publish-packages.mjs fetch --kind apt|rpm --base-url URL --public-key FILE --out DIR [--allow-empty] [--r2-bucket NAME]
  node scripts/release/publish-packages.mjs upload --bucket NAME --dir DIR [--prefix P] [--classical-only] [--dry-run]
  node scripts/release/publish-packages.mjs --self-test`;

async function main() {
  const [command, ...rest] = process.argv.slice(2);
  if (command === "--self-test") {
    selfTest();
    return;
  }
  if (command === "fetch") {
    await fetchRepository(
      parseArgs(rest, {
        kind: "value",
        "base-url": "value",
        "public-key": "value",
        "r2-bucket": "value",
        out: "value",
        "allow-empty": "boolean",
      }),
    );
  } else if (command === "upload") {
    uploadRepository(
      parseArgs(rest, {
        bucket: "value",
        dir: "value",
        prefix: "value",
        "classical-only": "boolean",
        "dry-run": "boolean",
      }),
    );
  } else {
    console.error(USAGE);
    process.exit(command === "-h" || command === "--help" ? 0 : 1);
  }
}

if (import.meta.filename === process.argv[1]) {
  main().catch((error) => {
    console.error(`publish-packages: ${error.message}`);
    process.exit(1);
  });
}
