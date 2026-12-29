#!/usr/bin/env node
/**
 * Fetch a published dnf repository, then dry-run a later PQ-enabled upload
 * and a classical-only upload.
 *
 * The mock repository is served over localhost and signed by an ephemeral GPG
 * key. The test asserts that fetching an old RPM also fetches its detached
 * post-quantum sidecar, that a PQ-enabled upload keeps that sidecar and uploads
 * a new package's sidecar, and that only --classical-only deletes old per-RPM
 * sidecars.
 */
import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";

const execFileAsync = promisify(execFile);

function fail(message) {
  throw new Error(message);
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function run(command, args, options = {}) {
  return execFileSync(command, args, { encoding: "utf8", ...options }).trim();
}

function sign(keyring, input, output, clearsign = false) {
  const args = [
    "--batch",
    "--yes",
    "--pinentry-mode",
    "loopback",
    "--passphrase",
    "",
    clearsign ? "--clearsign" : "--detach-sign",
    "--armor",
    "--output",
    output,
    input,
  ];
  execFileSync("gpg", ["--homedir", keyring, ...args], { stdio: ["ignore", "pipe", "pipe"] });
}

const root = dirname(dirname(dirname(fileURLToPath(import.meta.url))));
const publisher = join(root, "scripts/release/publish-packages.mjs");
const work = mkdtempSync(join(tmpdir(), "marula-publish-test-"));
const keyring = join(work, "gnupg");
mkdirSync(keyring, { recursive: true, mode: 0o700 });
let server = null;

async function main() {
  const env = { ...process.env, GNUPGHOME: keyring };
  execFileSync(
    "gpg",
    [
      "--batch",
      "--pinentry-mode",
      "loopback",
      "--passphrase",
      "",
      "--quick-generate-key",
      "Marula Package Test <packages@getmarula.com>",
      "ed25519",
      "sign",
      "1d",
    ],
    { env, stdio: ["ignore", "pipe", "pipe"] },
  );
  const publicKey = join(work, "public.asc");
  writeFileSync(publicKey, run("gpg", ["--homedir", keyring, "--armor", "--export"], { env }));

  const repo = join(work, "repo");
  mkdirSync(join(repo, "recovery"), { recursive: true });
  writeFileSync(join(repo, "marula-archive-keyring.asc"), readFileSync(publicKey));
  const manifest = { schema: "marula.rpm-recovery/1", generation: "test", architectures: {} };
  for (const arch of ["x86_64", "aarch64"]) {
    const href = `old-1.0.0-1.${arch}.rpm`;
    const pkgDir = join(repo, arch);
    mkdirSync(join(pkgDir, "repodata"), { recursive: true });
    const pkgBytes = Buffer.from(`old package ${arch}\n`);
    writeFileSync(join(pkgDir, href), pkgBytes);
    const sidecar = `old post-quantum signature ${arch}\n`;
    writeFileSync(join(pkgDir, `${href}.pq.asc`), sidecar);
    const primary = gzipSync(
      `<metadata><package><name>old</name><checksum type="sha256">${sha256(pkgBytes)}</checksum>` +
        `<location href="${href}"/></package></metadata>`,
    );
    writeFileSync(join(pkgDir, "repodata/primary.xml.gz"), primary);
    const repomd = Buffer.from(
      `<?xml version="1.0"?><repomd><data type="primary">` +
        `<checksum type="sha256">${sha256(primary)}</checksum>` +
        `<location href="repodata/primary.xml.gz"/></data></repomd>\n`,
    );
    const repomdFile = join(pkgDir, "repodata/repomd.xml");
    writeFileSync(repomdFile, repomd);
    sign(keyring, repomdFile, `${repomdFile}.asc`);
    const recoveryRel = `recovery/test/${arch}/repomd.xml`;
    mkdirSync(dirname(join(repo, recoveryRel)), { recursive: true });
    writeFileSync(join(repo, recoveryRel), repomd);
    sign(keyring, join(repo, recoveryRel), join(repo, `${recoveryRel}.asc`));
    manifest.architectures[arch] = { repomd: recoveryRel, sha256: sha256(repomd) };
  }
  const manifestFile = join(work, "manifest.json");
  writeFileSync(manifestFile, `${JSON.stringify(manifest)}\n`);
  sign(keyring, manifestFile, join(repo, "recovery/current.asc"), true);

  server = createServer((request, response) => {
    const rel = decodeURIComponent((request.url || "/").split("?")[0]).replace(/^\/+/, "");
    const file = join(repo, rel);
    if (!file.startsWith(`${repo}${sep}`) || !existsSync(file)) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200).end(readFileSync(file));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  const out = join(work, "out");
  await execFileAsync("node", [
    publisher,
    "fetch",
    "--kind",
    "rpm",
    "--base-url",
    baseUrl,
    "--public-key",
    publicKey,
    "--out",
    out,
  ]);
  for (const arch of ["x86_64", "aarch64"]) {
    const fetched = join(out, arch, `old-1.0.0-1.${arch}.rpm.pq.asc`);
    if (!existsSync(fetched)) fail(`fetch did not preserve the old ${arch} RPM sidecar`);
    if (readFileSync(fetched, "utf8") !== `old post-quantum signature ${arch}\n`) {
      fail(`fetch changed the old ${arch} RPM sidecar`);
    }
  }

  const newRpm = join(out, "x86_64/new-2.0.0-1.x86_64.rpm");
  writeFileSync(newRpm, "new package\n");
  writeFileSync(`${newRpm}.pq.asc`, "new post-quantum signature\n");

  const plan = run("node", [
    publisher,
    "upload",
    "--bucket",
    "marula-test",
    "--dir",
    out,
    "--dry-run",
  ]);
  if (!plan.includes("would upload x86_64/old-1.0.0-1.x86_64.rpm.pq.asc ")) {
    fail("PQ-enabled upload did not keep the fetched old RPM sidecar");
  }
  if (plan.includes("would delete x86_64/old-1.0.0-1.x86_64.rpm.pq.asc ")) {
    fail("PQ-enabled upload deleted the fetched old RPM sidecar");
  }
  if (!plan.includes("would upload x86_64/new-2.0.0-1.x86_64.rpm.pq.asc ")) {
    fail("PQ-enabled upload did not upload the new RPM sidecar");
  }

  rmSync(`${newRpm}.pq.asc`);
  rmSync(join(out, "x86_64/old-1.0.0-1.x86_64.rpm.pq.asc"));
  const pqWithoutSidecar = run("node", [
    publisher,
    "upload",
    "--bucket",
    "marula-test",
    "--dir",
    out,
    "--dry-run",
  ]);
  if (pqWithoutSidecar.includes("would delete x86_64/old-1.0.0-1.x86_64.rpm.pq.asc ")) {
    fail("PQ-enabled upload deleted a per-RPM sidecar absent from the local tree");
  }
  const classical = run("node", [
    publisher,
    "upload",
    "--bucket",
    "marula-test",
    "--dir",
    out,
    "--dry-run",
    "--classical-only",
  ]);
  if (!classical.includes("would delete x86_64/old-1.0.0-1.x86_64.rpm.pq.asc ")) {
    fail("classical-only upload did not delete the old per-RPM sidecar");
  }
  console.log("test-publish-packages: ok");
}

try {
  await main();
} finally {
  if (server) await new Promise((resolve) => server.close(resolve));
  rmSync(work, { recursive: true, force: true });
}
