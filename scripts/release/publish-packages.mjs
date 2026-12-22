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
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from "node:fs";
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

async function download(url, dest, expectedSha256) {
  const bytes = await fetchOptional(url);
  if (bytes === null) fail(`${url} is named by the index but returned 404`);
  if (expectedSha256) {
    const actual = createHash("sha256").update(bytes).digest("hex");
    if (actual !== expectedSha256.toLowerCase()) {
      fail(`${url} sha256 is ${actual}, index names ${expectedSha256}`);
    }
  }
  mkdirSync(dirname(dest), { recursive: true });
  writeFileSync(dest, bytes);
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

export function parseRepomdPrimary(xml) {
  const match = /<data\s+type="primary"[^>]*>[\s\S]*?<location\s+href="([^"]+)"/.exec(xml);
  return match ? match[1] : null;
}

async function fetchRepository(args) {
  const kind = requireValue(args, "kind");
  const base = requireValue(args, "base-url").replace(/\/+$/, "");
  const out = resolve(requireValue(args, "out"));
  const allowEmpty = Boolean(args["allow-empty"]);
  mkdirSync(out, { recursive: true });
  let packages = 0;
  let sawIndex = false;
  if (kind === "apt") {
    for (const arch of ["amd64", "arm64"]) {
      const indexPath = `dists/stable/main/binary-${arch}/Packages`;
      const text = await fetchOptional(`${base}/${indexPath}`);
      if (!text) continue;
      sawIndex = true;
      const entries = parseAptPackages(text.toString("utf8"));
      for (const entry of entries) {
        if (entry.filename.includes("..") || entry.filename.startsWith("/")) {
          fail(`unsafe package path in ${indexPath}: ${entry.filename}`);
        }
        if (!entry.sha256 || !/^[0-9a-f]{64}$/i.test(entry.sha256)) {
          fail(`${indexPath} names ${entry.filename} without a SHA256 checksum`);
        }
        await download(`${base}/${entry.filename}`, join(out, entry.filename), entry.sha256);
        packages += 1;
      }
    }
  } else if (kind === "rpm") {
    for (const arch of ["x86_64", "aarch64"]) {
      const repomd = await fetchOptional(`${base}/${arch}/repodata/repomd.xml`);
      if (!repomd) continue;
      sawIndex = true;
      const primaryHref = parseRepomdPrimary(repomd.toString("utf8"));
      if (!primaryHref) fail(`${base}/${arch}/repodata/repomd.xml names no primary metadata`);
      const primaryBytes = await fetchOptional(`${base}/${arch}/${primaryHref}`);
      if (!primaryBytes) fail(`${base}/${arch}/${primaryHref} returned 404`);
      let xml;
      if (primaryHref.endsWith(".gz")) {
        xml = gunzipSync(primaryBytes).toString("utf8");
      } else {
        fail(`unsupported primary metadata compression: ${primaryHref} (expected .gz)`);
      }
      for (const entry of parseRpmPrimary(xml)) {
        if (entry.href.includes("..") || entry.href.startsWith("/")) {
          fail(`unsafe package path in ${arch} primary metadata: ${entry.href}`);
        }
        if (!entry.sha256) {
          fail(`${arch} primary metadata names ${entry.href} without a sha256 checksum`);
        }
        await download(`${base}/${arch}/${entry.href}`, join(out, arch, entry.href), entry.sha256);
        packages += 1;
      }
    }
  } else {
    fail("--kind must be apt or rpm");
  }
  if (!sawIndex && !allowEmpty) {
    fail(`no published repository index at ${base}; pass --allow-empty only for a first publication`);
  }
  console.log(`fetched ${packages} package(s) from ${base}`);
}

export function classifyUpload(rel) {
  const clean = rel.split(sep).join("/");
  const base = clean.split("/").pop();
  if (/\.(deb|rpm)$/.test(clean) || clean.startsWith("pool/")) return 0;
  if (/marula-archive-keyring\./.test(clean)) return 1;
  if (base === "Packages" || base === "Packages.gz") return 3;
  if (base === "Release") return 4;
  if (base === "Release.gpg") return 5;
  if (base === "InRelease") return 6;
  if (base === "repomd.xml") return 4;
  if (base === "repomd.xml.asc") return 5;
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

function uploadRepository(args) {
  const dir = resolve(requireValue(args, "dir"));
  const bucket = requireValue(args, "bucket");
  const prefix = args.prefix ? args.prefix.replace(/^\/+|\/+$/g, "") : "";
  if (!existsSync(dir)) fail(`repository directory is missing: ${dir}`);
  const files = walk(dir)
    .map((rel) => ({ rel: rel.split(sep).join("/"), order: classifyUpload(rel.split(sep).join("/")) }))
    .sort((a, b) => a.order - b.order || (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0));
  if (files.length === 0) fail(`${dir} holds no repository files`);
  if (args["dry-run"]) {
    for (const file of files) {
      const key = prefix ? `${prefix}/${file.rel}` : file.rel;
      console.log(`would upload ${key} (${contentType(file.rel)}; ${cacheControl(file.rel)})`);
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
    '<data type="primary"><location href="repodata/abc-primary.xml.gz"/></data>',
  );
  if (repomd !== "repodata/abc-primary.xml.gz") fail("self-test: repomd primary lookup failed");
  if (classifyUpload("pool/main/m/marula/marula_1.0.0_amd64.deb") >= classifyUpload("dists/stable/InRelease")) {
    fail("self-test: package payloads must upload before indexes");
  }
  if (classifyUpload("x86_64/repodata/repomd.xml") >= classifyUpload("x86_64/repodata/repomd.xml.asc")) {
    fail("self-test: repomd.xml must upload before its signature");
  }
  if (classifyUpload("dists/stable/main/binary-amd64/Packages") >= classifyUpload("dists/stable/InRelease")) {
    fail("self-test: InRelease must upload after Packages");
  }
  console.log("self-test: ok");
}

const USAGE = `Usage
  node scripts/release/publish-packages.mjs fetch --kind apt|rpm --base-url URL --out DIR
  node scripts/release/publish-packages.mjs upload --bucket NAME --dir DIR [--prefix P] [--dry-run]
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
        out: "value",
        "allow-empty": "boolean",
      }),
    );
  } else if (command === "upload") {
    uploadRepository(
      parseArgs(rest, { bucket: "value", dir: "value", prefix: "value", "dry-run": "boolean" }),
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
