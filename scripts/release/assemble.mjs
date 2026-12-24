#!/usr/bin/env node
/**
 * assemble.mjs — turn a built tree into the directory a release ships.
 *
 * Wave 60 lane W60-4 (`p60-installer-artifact`). One release leg of the
 * matrix builds two things (the `marula` CLI and the installer app) and this
 * script lays them out the way the rest of the release path expects:
 *
 *   dist/release/marula-<version>-<os>-<arch>/
 *     marula                     the CLI (marula.exe on Windows)
 *     installers/<kind>/…        the Tauri bundles the platform produced
 *     installers/portable/…      the installer app binary, for package builds
 *     apps/installer/dist/       the wizard front-end, at the path
 *                                `marula install --ui` looks in by default
 *     deploy/                    the compose files and everything they mount
 *     install.sh                 the bundle's front door: checks SHA256SUMS,
 *                                then hands to `marula install` (root-relative,
 *                                because that is where a person types it)
 *     env.example                the eight values, for the compose path
 *     gen-env.sh                 writes those values with real secrets, so a
 *                                compose install from the bundle needs no checkout
 *     LICENSE, README.md         what the AGPL asks a distribution to carry
 *     release.json               what this directory is, for a machine —
 *                                including the published image digests when
 *                                `--images` names them, because this archive
 *                                is downloaded and installed on its own
 *     SHA256SUMS                 every file above, sorted, `sha256sum -c` shaped
 *
 * and, beside the directory, the two files the download path needs:
 *
 *   marula-<version>-<os>-<arch>.tar.gz   the directory, archived
 *   SHA256SUMS-<os>-<arch>                one line for that archive, for the
 *                                         release job to sign (this script
 *                                         holds no key and signs nothing)
 *
 * `--manifest`, run once after every leg has assembled, writes the release-set
 * `release.json`: one asset per platform with its download address and the
 * checksum from that platform's signed sums line, plus `channel`, `advisories`
 * and `revoked_below`. `marula update --check` reads that document directly, so
 * the release's advisories and its revocation floor reach the operator without a
 * second file to fetch or a converter to run.
 *
 * Why the tree carries its own SHA256SUMS *and* the archive gets a separate
 * one-line file: the tree-level list is what `sha256sum -c` checks after an
 * extraction, while the archive needs a checksum that a signature can cover
 * before anything is unpacked. One signed list per platform keeps each
 * download verifiable on its own; the release job also publishes a combined
 * list over every asset.
 *
 * A hidden file never enters the tree, and the assembler refuses if one does.
 * `actions/upload-artifact` skips hidden files by default, so a tree carrying
 * one would have a SHA256SUMS entry for bytes the downloaded artifact does not
 * have, and every consumer that checks the list would fail on a file nobody
 * wrote. `deploy/.gitkeep` did that to the v0.5.0 offline bundles.
 *
 *   node scripts/release/assemble.mjs --version 0.3.1 --os linux --arch x64
 *   node scripts/release/assemble.mjs --version 0.3.1 --os windows --arch x64 \
 *        --target-triple x86_64-pc-windows-msvc
 *   node scripts/release/assemble.mjs --self-test
 *
 * Idempotent: a re-run replaces the directory and reproduces the same file
 * set and the same SHA256SUMS. It refuses, naming the absolute path, when any
 * required input is absent or empty (a release that silently omits the wizard
 * or the installer is worse than a red job).
 *
 * Non-purpose: it builds nothing, signs nothing, and knows no network. The
 * workflow calls it after cargo; `offline-bundle.sh` calls it indirectly by
 * consuming its output.
 */
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  closeSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, join, relative, resolve, sep } from "node:path";
import { platform } from "node:os";

const ROOT = resolve(import.meta.dirname, "..", "..");

/** The two names the release path uses, and nothing else. */
const OS_NAMES = ["linux", "macos", "windows"];
const ARCH_NAMES = ["arm64", "x64"];

/** The one allowed release version: plain X.Y.Z. Prerelease and build suffixes
 * are refused so the resolver, images, packaging and installers cannot drift
 * into accepting a tag some other step rejects. */
const RELEASE_VERSION = /^\d+\.\d+\.\d+$/;

/** The revocation cutoff is not a release tag: update clients compare it
 * against candidates that can carry prerelease and build suffixes, so keep the
 * wider grammar for --revoked-below independently of the tag rule. */
const REVOCATION_VERSION = /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/;

/** Which Tauri bundle directories each platform's config can produce. */
const BUNDLE_DIRS = {
  linux: ["deb", "rpm", "appimage"],
  macos: ["macos", "dmg"],
  windows: ["nsis", "msi"],
};

/**
 * The one bundle directory a platform cannot ship without. `deb` on Linux,
 * the `.app` on macOS, and the NSIS setup on Windows are the installers the
 * docs teach; RPM/AppImage/DMG/MSI are extras when the runner can make them.
 */
const PRIMARY_BUNDLE = { linux: "deb", macos: "macos", windows: "nsis" };

/**
 * Paths under `deploy/` a release never carries. `dev.env` is a developer's
 * local settings, `install.sh` is copied to the archive root (a second copy
 * inside `deploy/` would be a trap: it refuses to run outside the root), and
 * hidden files are git plumbing: none is something an installed release reads.
 */
const DEPLOY_EXCLUDED = new Set(["dev.env", "install.sh"]);

/**
 * True when any segment of a relative path starts with a dot. The artifact
 * upload ignores such files, so nothing they cover can be trusted to survive
 * the trip from the build leg to the jobs that consume it.
 */
const isHidden = (rel) => rel.split("/").some((segment) => segment.startsWith("."));

/** Raised when an input the release cannot guess at is absent. */
export class MissingInput extends Error {
  constructor(what, path) {
    super(`${what} is missing: ${path}`);
    this.name = "MissingInput";
    this.what = what;
    this.path = path;
  }
}

function requireFile(path, what) {
  if (!existsSync(path) || !statSync(path).isFile()) throw new MissingInput(what, path);
  return path;
}

function requireDir(path, what) {
  if (!existsSync(path) || !statSync(path).isDirectory()) throw new MissingInput(what, path);
  return path;
}

/** sha256 of a file, read in chunks so a 100 MB binary stays off the heap. */
export function sha256File(path) {
  const hash = createHash("sha256");
  const fd = openSync(path, "r");
  const buffer = Buffer.allocUnsafe(1 << 20);
  try {
    for (;;) {
      const read = readSync(fd, buffer, 0, buffer.length, null);
      if (read === 0) break;
      hash.update(buffer.subarray(0, read));
    }
  } finally {
    closeSync(fd);
  }
  return hash.digest("hex");
}

/** Every regular file under `dir`, relative paths in posix form, sorted. */
export function walkFiles(dir) {
  const found = [];
  const walk = (current) => {
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      const abs = join(current, entry.name);
      if (entry.isDirectory()) walk(abs);
      else if (entry.isFile()) found.push(abs);
      // Symlinks are neither: the sums are over bytes, and a link has no bytes
      // of its own. Nothing in the inputs is expected to be one.
      else if (entry.isSymbolicLink()) {
        throw new Error(`${abs} is a symlink; the release tree is plain files only`);
      }
    }
  };
  walk(dir);
  return found
    .map((abs) => relative(dir, abs).split(sep).join("/"))
    .sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

/** `sha256sum` format: hash, two spaces, path — sorted, one line per file. */
export function renderSums(pairs) {
  return `${pairs.map(([hash, path]) => `${hash}  ${path}`).join("\n")}\n`;
}

/** Parse a sums file back into pairs, refusing a line it cannot read. */
export function parseSums(text) {
  const lines = text.split("\n").filter((line) => line.trim() !== "");
  return lines.map((line) => {
    const match = /^([0-9a-f]{64}) [ *](.+)$/.exec(line);
    if (!match) throw new Error(`not a sha256sum line: ${JSON.stringify(line)}`);
    return [match[1], match[2]];
  });
}

function defaultTargetDir(root) {
  const configured = process.env.CARGO_TARGET_DIR;
  if (configured && configured.trim() !== "") {
    return resolve(root, configured);
  }
  return join(root, "target");
}

/**
 * Assemble one platform's release directory.
 *
 * @param {object} options
 * @param {string} options.version    semver without the `v`
 * @param {string} options.os         linux | macos | windows
 * @param {string} options.arch       arm64 | x64
 * @param {string} [options.root]     repository root
 * @param {string} [options.out]      parent directory, default `<root>/dist/release`
 * @param {string} [options.targetDir] cargo target directory
 * @param {string} [options.triple]   cross-compilation triple, when used
 * @param {string} [options.binary]   explicit path to the CLI binary
 * @param {string} [options.commit]   commit the artifacts were built from
 * @param {boolean} [options.archive] write the `.tar.gz`, default true
 */
export function assemble(options) {
  const { version, os, arch } = options;
  if (!OS_NAMES.includes(os)) {
    throw new Error(`--os must be one of ${OS_NAMES.join(", ")} (got ${JSON.stringify(os)})`);
  }
  if (!ARCH_NAMES.includes(arch)) {
    throw new Error(`--arch must be one of ${ARCH_NAMES.join(", ")} (got ${JSON.stringify(arch)})`);
  }
  if (!RELEASE_VERSION.test(version ?? "")) {
    throw new Error(`--version must be a plain X.Y.Z semver release (got ${JSON.stringify(version)})`);
  }

  const root = resolve(options.root ?? ROOT);
  const out = resolve(options.out ?? join(root, "dist", "release"));
  const targetDir = resolve(options.targetDir ?? defaultTargetDir(root));
  const profileDir = options.triple
    ? join(targetDir, options.triple, "release")
    : join(targetDir, "release");

  const name = `marula-${version}-${os}-${arch}`;
  const binaryName = os === "windows" ? "marula.exe" : "marula";

  // ── inputs, each one named if it is not there ───────────────────────────
  const binary = requireFile(
    resolve(options.binary ?? join(profileDir, binaryName)),
    `the ${binaryName} binary (build it with ` +
      "`cargo build --release -p marula-core-cli`)",
  );
  const uiDist = requireDir(
    join(root, "apps", "installer", "dist"),
    "the wizard front-end (build it with `pnpm --dir apps/installer build`)",
  );
  requireFile(join(uiDist, "index.html"), "the wizard front-end entry point");
  const compose = requireFile(
    join(root, "deploy", "docker-compose.yml"),
    "the base compose file",
  );
  const composeAllInOne = requireFile(
    join(root, "deploy", "docker-compose.all-in-one.yml"),
    "the all-in-one compose override",
  );
  const license = requireFile(join(root, "LICENSE"), "the licence text");
  const readme = requireFile(join(root, "README.md"), "the README");

  const bundleRoot = join(profileDir, "bundle");
  const presentBundles = BUNDLE_DIRS[os].filter((kind) => {
    const dir = join(bundleRoot, kind);
    return existsSync(dir) && readdirSync(dir).length > 0;
  });
  const primary = PRIMARY_BUNDLE[os];
  requireDir(
    join(bundleRoot, primary),
    `the ${primary} installer bundle (build it with ` +
      "`pnpm exec tauri bundle`; the platform-specific tauri.<os>.conf.json " +
      "decides which bundles exist)",
  );
  if (!presentBundles.includes(primary)) {
    throw new MissingInput(`the ${primary} installer bundle`, join(bundleRoot, primary));
  }

  // ── staging tree, so a failed run leaves the previous release intact ─────
  mkdirSync(out, { recursive: true });
  const staging = join(out, `.assemble-${process.pid}-${name}`);
  rmSync(staging, { recursive: true, force: true });
  mkdirSync(staging, { recursive: true });

  try {
    cpSync(binary, join(staging, binaryName));
    for (const kind of presentBundles) {
      cpSync(join(bundleRoot, kind), join(staging, "installers", kind), { recursive: true });
    }
    // The winget Windows package needs the installer app as a file it can
    // place beside the deploy tree; the Linux packaging extracts the nested
    // .deb instead. The build leg already compiled the binary, and Windows
    // requires it here so a published archive cannot silently omit it.
    const installerBinaryName = os === "windows" ? "marula-installer.exe" : "marula-installer";
    const installerBinary =
      os === "windows"
        ? requireWindowsInstaller(profileDir)
        : join(profileDir, "marula-installer");
    if (existsSync(installerBinary)) {
      const portable = join(staging, "installers", "portable");
      mkdirSync(portable, { recursive: true });
      cpSync(installerBinary, join(portable, installerBinaryName));
    }
    cpSync(uiDist, join(staging, "apps", "installer", "dist"), { recursive: true });
    cpSync(join(root, "deploy"), join(staging, "deploy"), {
      recursive: true,
      filter: (source) => {
        const rel = relative(join(root, "deploy"), source).split(sep).join("/");
        // `rel` is empty for `deploy/` itself, whose hidden check is false.
        return !DEPLOY_EXCLUDED.has(rel) && !isHidden(rel);
      },
    });
    cpSync(license, join(staging, "LICENSE"));
    cpSync(readme, join(staging, "README.md"));
    for (const extra of options.extra ?? []) {
      const file = requireFile(resolve(extra), `the extra file ${extra}`);
      cpSync(file, join(staging, basename(file)));
    }

    // The install script and the env template sit beside the binary, where a
    // person runs `./install.sh` and where the docs point. They live in
    // `deploy/` in the repository so the compose files and the script that
    // drives them stay together.
    // cpSync keeps the source mode, and the script is committed executable.
    cpSync(
      requireFile(join(root, "deploy", "install.sh"), "the install script"),
      join(staging, "install.sh"),
    );
    cpSync(
      requireFile(join(root, "deploy", "env.example"), "the env template"),
      join(staging, "env.example"),
    );
    cpSync(
      requireFile(join(root, "scripts", "gen-env.sh"), "the env generator"),
      join(staging, "gen-env.sh"),
    );

    // A hidden file that reached the tree any other way (the wizard's build
    // output is the likely source) would be dropped by the artifact upload,
    // leaving SHA256SUMS describing a tree no downloader receives. Refuse here,
    // naming the files, rather than letting three later jobs fail on a checksum
    // the build leg rendered correctly.
    const hidden = walkFiles(staging).filter(isHidden);
    if (hidden.length > 0) {
      throw new Error(
        "the release tree holds hidden files, which the artifact upload drops:\n  " +
          `${hidden.join("\n  ")}\n` +
          "exclude them from the tree, or the uploaded artifact will disagree with SHA256SUMS",
      );
    }

    // Published digests belong in THIS manifest too, not only in the release
    // set's: a platform archive is downloaded on its own, and the installer
    // reads the `release.json` beside it. Without the map a registry install
    // from that archive is refused, so the digests have to be known before the
    // directory is written and archived.
    const images =
      options.images === undefined
        ? undefined
        : typeof options.images === "string"
          ? readImages(options.images)
          : options.images;

    const manifest = {
      schema: "marula.release/1",
      version,
      os,
      arch,
      binary: binaryName,
      bundles: presentBundles,
      compose: [
        "deploy/docker-compose.yml",
        "deploy/docker-compose.all-in-one.yml",
      ],
      ui: "apps/installer/dist",
      ...(options.commit ? { commit: options.commit } : {}),
      ...(images ? { images } : {}),
    };
    writeFileSync(join(staging, "release.json"), `${JSON.stringify(manifest, null, 2)}\n`);

    // ── the tree's own sums: everything above, sorted ─────────────────────
    const pairs = walkFiles(staging)
      .filter((rel) => rel !== "SHA256SUMS")
      .map((rel) => [sha256File(join(staging, rel)), rel]);
    writeFileSync(join(staging, "SHA256SUMS"), renderSums(pairs));

    const final = join(out, name);
    rmSync(final, { recursive: true, force: true });
    renameSync(staging, final);

    // ── the archive, and the one-line list a release job signs ────────────
    let archive = null;
    let archiveSums = null;
    if (options.archive !== false) {
      archive = join(out, `${name}.tar.gz`);
      rmSync(archive, { force: true });
      // `tar` is on macOS, Linux and Windows 10+ (bsdtar). The path is passed
      // relative to `-C` so the archive unpacks into a directory named after
      // the release rather than into a developer's home directory. On Windows
      // the tar in PATH is GNU tar, which reads `D:\a\...` as a remote host —
      // --force-local pins it to a local file. bsdtar ignores the flag.
      const args = ["-czf", archive, "-C", out, name];
      if (platform() === "win32") args.unshift("--force-local");
      execFileSync("tar", args, { stdio: "inherit" });
      archiveSums = join(out, `SHA256SUMS-${os}-${arch}`);
      writeFileSync(archiveSums, renderSums([[sha256File(archive), basename(archive)]]));
    }

    return {
      name,
      dir: final,
      archive,
      archiveSums,
      files: pairs.length,
      bundles: presentBundles,
      composeFiles: [compose, composeAllInOne],
    };
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

/**
 * Write the release manifest and the combined checksum list.
 *
 * Called once, by the publishing job, after every platform leg has assembled
 * its directory and archived it into one output directory. The manifest is
 * discovery data (which version this directory is, which files belong to which
 * platform); the security decisions live in the signed `SHA256SUMS-<os>-<arch>`
 * files, each of which covers exactly the archive a downloader fetches.
 *
 * @param {object} options
 * @param {string} options.version  semver without the `v`
 * @param {string} [options.commit] commit the artifacts were built from
 * @param {string} [options.out]    directory holding the assets
 */

export function writeManifest(options) {
  const { version } = options;
  if (!RELEASE_VERSION.test(version ?? "")) {
    throw new Error(`--version must be a plain X.Y.Z semver release (got ${JSON.stringify(version)})`);
  }
  const out = resolve(options.out ?? join(ROOT, "dist", "release"));
  requireDir(out, "the directory holding the release assets");

  // The channel, the advisories and the revocation floor travel with the
  // release that publishes them. `marula update --check` reads this document
  // directly, so a field left out here is a sentence it cannot say.
  const channel = String(options.channel ?? "stable").trim();
  if (!channel) throw new Error("--channel must name a channel");
  const advisories = options.advisories ? readAdvisories(options.advisories) : [];
  const revokedBelow =
    options.revokedBelow === undefined ? undefined : String(options.revokedBelow).trim();
  if (revokedBelow !== undefined && !REVOCATION_VERSION.test(revokedBelow)) {
    throw new Error(
      `--revoked-below must be a version (got ${JSON.stringify(options.revokedBelow)})`,
    );
  }
  // The address a downloader fetches, the same one the bootstrap builds. A
  // mirror passes `--release-url`, and the address it writes is the one the
  // signature covers.
  const downloadRoot = (
    options.releaseUrl ?? `https://github.com/MarulaHQ/marula-core/releases/download/v${version}`
  ).replace(/\/+$/, "");
  let base;
  try {
    base = new URL(downloadRoot);
  } catch {
    throw new Error(
      `--release-url must be an absolute http(s) address (got ${JSON.stringify(options.releaseUrl)})`,
    );
  }
  if (!["http:", "https:"].includes(base.protocol) || !base.hostname) {
    throw new Error(
      `--release-url must name a host (got ${JSON.stringify(options.releaseUrl)})`,
    );
  }
  // The archive name is appended to this value, so a query or fragment would
  // turn the filename into part of the query instead of the path.
  if (base.search || base.hash) {
    throw new Error(
      `--release-url must be a base address without a query or fragment (got ${JSON.stringify(options.releaseUrl)})`,
    );
  }

  /** @type {Record<string, {archive: string, sums: string, signature: string, offline?: string}>} */
  const assets = {};
  for (const os of OS_NAMES) {
    for (const arch of ARCH_NAMES) {
      const key = `${os}-${arch}`;
      const archive = join(out, `marula-${version}-${os}-${arch}.tar.gz`);
      if (!existsSync(archive)) continue;
      const entry = {
        archive: basename(archive),
        sums: `SHA256SUMS-${os}-${arch}`,
        signature: `SHA256SUMS-${os}-${arch}.sig`,
      };
      const offline = join(out, `marula-${version}-offline-${os}-${arch}.tar.zst`);
      if (existsSync(offline)) entry.offline = basename(offline);
      // The one-line sums file the release job signs is the archive's checksum.
      // Copying it here rather than re-hashing the archive means the document
      // and the signed line cannot describe different bytes.
      const { digest, name } = checksumLine(join(out, entry.sums));
      if (name !== entry.archive) {
        throw new Error(`${entry.sums} names ${name}, and the manifest names ${entry.archive}`);
      }
      entry.url = `${downloadRoot}/${entry.archive}`;
      entry.sha256 = digest;
      assets[key] = entry;
    }
  }
  const platforms = Object.keys(assets);
  if (platforms.length === 0) {
    throw new MissingInput(
      "at least one platform archive",
      join(out, `marula-${version}-<os>-<arch>.tar.gz`),
    );
  }

  // The images are merged here rather than appended to the file afterwards:
  // SHA256SUMS covers release.json and the release job signs that list, so a
  // digest added after this point would sit outside both.
  const images = options.images ? readImages(options.images) : undefined;
  const manifest = {
    schema: "marula.release/1",
    version,
    channel,
    ...(options.commit ? { commit: options.commit } : {}),
    ...(images ? { images } : {}),
    ...(revokedBelow ? { revoked_below: revokedBelow } : {}),
    advisories,
    assets,
  };
  writeFileSync(join(out, "release.json"), `${JSON.stringify(manifest, null, 2)}\n`);

  // The combined list covers every asset a person downloads by hand, the
  // per-platform sums a bootstrap fetches, and the manifest itself. Detached
  // signatures are not listed: each one is checked against the file it signs.
  const listed = walkFiles(out).filter(
    (rel) =>
      rel !== "SHA256SUMS" &&
      !rel.endsWith(".sig") &&
      (rel === "release.json" ||
        rel.startsWith(`marula-${version}-`) ||
        rel.startsWith("SHA256SUMS-")),
  );
  const pairs = listed.map((rel) => [sha256File(join(out, rel)), rel]);
  writeFileSync(join(out, "SHA256SUMS"), renderSums(pairs));

  return { out, platforms, files: pairs.length, manifest };
}

/**
 * The `images` map a release manifest carries, read from what `images.mjs` wrote.
 *
 * Accepts either the whole `release.json` that step produced or a bare
 * service → reference map, because both are natural things to hand it. Every
 * value must pin a digest: this is the field that decides what an install pulls,
 * and a tag in it is the mistake the digest requirement exists to prevent.
 */
export function readImages(path) {
  const parsed = JSON.parse(readFileSync(path, "utf8"));
  const raw =
    parsed && typeof parsed === "object" && !Array.isArray(parsed) && "images" in parsed
      ? parsed.images
      : parsed;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`${path} names no images map`);
  }
  const images = {};
  for (const [service, reference] of Object.entries(raw)) {
    if (typeof reference !== "string" || !/@sha256:[0-9a-f]{64}$/.test(reference)) {
      throw new Error(
        `${path}: the image for ${service} is ${JSON.stringify(reference)}, which pins no digest`,
      );
    }
    images[service] = reference;
  }
  if (Object.keys(images).length === 0) throw new Error(`${path} names no images`);
  return images;
}

/**
 * The digest a one-line `SHA256SUMS-<os>-<arch>` records for its archive.
 *
 * The release job signs that line, so it — not a second hash of the archive
 * here — is what the manifest publishes. One checksum, one file it signs.
 */
export function checksumLine(path) {
  const text = readFileSync(path, "utf8").trim();
  const [digest, name] = text.split(/\s+/);
  if (!/^[0-9a-f]{64}$/.test(digest ?? "")) {
    throw new Error(`${path} does not start with a sha256 digest: ${JSON.stringify(text)}`);
  }
  if (!name) throw new Error(`${path} names no archive`);
  return { digest, name };
}

/**
 * The advisories a release publishes, from a JSON array or a document with an
 * `advisories` key.
 *
 * Every field `marula update --check` quotes is required here, so a release
 * cannot publish a security advisory that the updater renders as a blank line.
 */
export function readAdvisories(path) {
  const parsed = JSON.parse(readFileSync(path, "utf8"));
  const raw = Array.isArray(parsed) ? parsed : parsed?.advisories;
  if (!Array.isArray(raw)) throw new Error(`${path} names no advisories array`);
  return raw.map((advisory, index) => {
    const where = `${path}: advisory ${index + 1}`;
    if (!advisory || typeof advisory !== "object" || Array.isArray(advisory)) {
      throw new Error(`${where} is not an object`);
    }
    const id = String(advisory.id ?? "").trim();
    const summary = String(advisory.summary ?? "").trim();
    const fixedIn = String(advisory.fixed_in ?? "").trim();
    const severity = String(advisory.severity ?? "").trim();
    if (!id) throw new Error(`${where} has no id`);
    if (!summary) throw new Error(`${where} has no summary`);
    if (!fixedIn) throw new Error(`${where} has no fixed_in`);
    if (!["normal", "high", "security"].includes(severity)) {
      throw new Error(`${where} has severity ${JSON.stringify(severity)}`);
    }
    const affects = advisory.affects ?? [];
    if (!Array.isArray(affects) || affects.some((version) => typeof version !== "string")) {
      throw new Error(`${where} has an affects list that is not an array of versions`);
    }
    return { id, severity, summary, affects, fixed_in: fixedIn };
  });
}

/** The Windows leg's installer binary is required; other platforms include it when built. */
export function requireWindowsInstaller(profileDir) {
  const path = join(profileDir, "marula-installer.exe");
  return requireFile(
    path,
    "the Windows installer app binary (build the wizard with " +
      "`pnpm --dir apps/installer build`, then `cargo build --release " +
      "--manifest-path installer/Cargo.toml`; the binary lands in the " +
      "target release directory assemble reads)",
  );
}

/** The fewest assertions that prove the layout rules, without cargo. */
function selfTest() {  const assert = (condition, message) => {
    if (!condition) throw new Error(`self-test: ${message}`);
  };
  const log = (line) => process.stdout.write(`  ${line}\n`);
  const fail = (fn, expected) => {
    try {
      fn();
    } catch (error) {
      if (error instanceof MissingInput && error.message.includes(expected)) return error.path;
      throw error;
    }
    throw new Error(`self-test: expected a refusal naming ${expected}`);
  };
  const refusesVersion = (fn, message) => {
    try {
      fn();
    } catch (error) {
      assert(
        error.message.includes("plain X.Y.Z"),
        `${message}: unexpected error ${error.message}`,
      );
      return;
    }
    throw new Error(`self-test: ${message} (expected a refusal)`);
  };

  const temp = join(
    process.env.TMPDIR ?? "/tmp",
    `assemble-selftest-${process.pid}-${Date.now()}`,
  );
  const fake = join(temp, "repo");
  const out = join(temp, "out");
  mkdirSync(join(fake, "target", "release", "bundle", "deb"), { recursive: true });
  mkdirSync(join(fake, "apps", "installer", "dist"), { recursive: true });
  mkdirSync(join(fake, "deploy", "pooler"), { recursive: true });
  writeFileSync(join(fake, "target", "release", "marula"), "#!/bin/sh\necho fake\n", {
    mode: 0o755,
  });
  writeFileSync(join(fake, "target", "release", "marula-installer"), "#!/bin/sh\necho fake\n", {
    mode: 0o755,
  });
  writeFileSync(join(fake, "target", "release", "bundle", "deb", "marula.deb"), "deb\n");
  writeFileSync(join(fake, "apps", "installer", "dist", "index.html"), "<!doctype html>\n");
  writeFileSync(join(fake, "apps", "installer", "dist", "app.js"), "console.log(1)\n");
  writeFileSync(join(fake, "deploy", "install.sh"), "#!/bin/sh\necho fake\n", { mode: 0o755 });
  writeFileSync(join(fake, "deploy", "env.example"), "JWT_SECRET=change-me\n");
  mkdirSync(join(fake, "scripts"), { recursive: true });
  writeFileSync(join(fake, "scripts", "gen-env.sh"), "#!/bin/sh\necho fake\n", { mode: 0o755 });
  writeFileSync(join(fake, "deploy", "docker-compose.yml"), "services: {}\n");
  writeFileSync(join(fake, "deploy", "docker-compose.all-in-one.yml"), "services: {}\n");
  writeFileSync(join(fake, "deploy", "dev.env"), "MARULA_DEV_TOOLS=1\n");
  writeFileSync(join(fake, "deploy", ".gitkeep"), "");
  mkdirSync(join(fake, "deploy", "edge", "certs"), { recursive: true });
  writeFileSync(join(fake, "deploy", "edge", "certs", ".gitignore"), "");
  writeFileSync(join(fake, "deploy", "pooler", "pgbouncer.ini"), "[databases]\n");
  writeFileSync(join(fake, "LICENSE"), "AGPL-3.0\n");
  writeFileSync(join(fake, "README.md"), "# fake\n");

  const base = { version: "9.9.9", os: "linux", arch: "x64", root: fake, out };

  for (const bad of ["9.9.9-rc.1", "9.9.9+build.7", "9.9.9garbage"]) {
    refusesVersion(() => assemble({ ...base, version: bad }), `assemble refuses ${bad}`);
    refusesVersion(() => writeManifest({ version: bad, out: fake }), `writeManifest refuses ${bad}`);
  }

  try {
    // A missing input is refused by name, and the name is a real path.
    const binaryPath = join(fake, "target", "release", "marula");
    renameSync(binaryPath, `${binaryPath}.away`);
    const named = fail(() => assemble(base), binaryPath);
    log(`missing binary refused, naming ${named}`);
    renameSync(`${binaryPath}.away`, binaryPath);

    const installerPath = join(fake, "target", "release", "marula-installer.exe");
    const namedInstaller = fail(() => requireWindowsInstaller(join(fake, "target", "release")), installerPath);
    log(`missing Windows installer binary refused, naming ${namedInstaller}`);
    writeFileSync(installerPath, "MZ\n");
    assert(requireWindowsInstaller(join(fake, "target", "release")) === installerPath, "present Windows installer binary");
    rmSync(installerPath);

    const distPath = join(fake, "apps", "installer", "dist");
    renameSync(distPath, `${distPath}.away`);
    fail(() => assemble(base), distPath);
    log("missing front-end refused, naming its directory");
    renameSync(`${distPath}.away`, distPath);

    const bundlePath = join(fake, "target", "release", "bundle", "deb");
    renameSync(bundlePath, `${bundlePath}.away`);
    fail(() => assemble(base), bundlePath);
    log("missing installer bundle refused, naming its directory");
    renameSync(`${bundlePath}.away`, bundlePath);

    // The happy path.
    const first = assemble({ ...base, commit: "0".repeat(40) });
    assert(first.name === "marula-9.9.9-linux-x64", "release directory name");
    for (const rel of [
      "marula",
      "installers/deb/marula.deb",
      "installers/portable/marula-installer",
      "apps/installer/dist/index.html",
      "deploy/docker-compose.yml",
      "deploy/docker-compose.all-in-one.yml",
      "deploy/pooler/pgbouncer.ini",
      "install.sh",
      "env.example",
      "gen-env.sh",
      "LICENSE",
      "README.md",
      "release.json",
      "SHA256SUMS",
    ]) {
      assert(existsSync(join(first.dir, rel)), `expected ${rel} in the release directory`);
    }
    assert(
      (statSync(join(first.dir, "install.sh")).mode & 0o111) !== 0,
      "the install script keeps its execute bit",
    );
    assert(!existsSync(join(first.dir, "deploy", "dev.env")), "dev.env is not shipped");
    assert(
      !existsSync(join(first.dir, "deploy", "install.sh")),
      "the archive has one front door, not a second copy inside deploy/ that refuses to run",
    );
    for (const rel of [".gitkeep", "edge/certs/.gitignore"]) {
      assert(
        !existsSync(join(first.dir, "deploy", rel)),
        `the hidden deploy/${rel} is not shipped`,
      );
    }
    assert(
      (statSync(join(first.dir, "marula")).mode & 0o111) !== 0,
      "the binary keeps its execute bit",
    );
    log("layout is complete, and dev.env and .gitkeep stay behind");

    // The artifact upload drops hidden files, so a tree that carried one would
    // upload bytes that SHA256SUMS does not describe. That cost two offline
    // legs on v0.5.0, so the assembler refuses instead.
    const stray = join(fake, "apps", "installer", "dist", ".vite");
    writeFileSync(stray, "");
    let hiddenRefusal = null;
    try {
      assemble(base);
    } catch (error) {
      hiddenRefusal = error.message;
    }
    rmSync(stray, { force: true });
    assert(
      hiddenRefusal?.includes(".vite"),
      "a hidden file in the tree is refused, naming it",
    );
    log("a hidden file anywhere in the tree is refused, by name");

    // A platform archive is installed on its own, so its manifest has to carry
    // the image digests. Without `--images` it must not invent one.
    const bare = JSON.parse(readFileSync(join(first.dir, "release.json"), "utf8"));
    assert(!("images" in bare), "no images map without --images");

    const digestsFile = join(temp, "images.json");
    writeFileSync(
      digestsFile,
      JSON.stringify({
        "core-api": `ghcr.io/marulahq/marula-core-api@sha256:${"a".repeat(64)}`,
      }),
    );
    const pinned = assemble({ ...base, commit: "0".repeat(40), images: digestsFile });
    const withImages = JSON.parse(readFileSync(join(pinned.dir, "release.json"), "utf8"));
    assert(
      withImages.images?.["core-api"]?.includes("@sha256:"),
      "the platform manifest carries the digests it was given",
    );
    const pinnedSums = parseSums(readFileSync(join(pinned.dir, "SHA256SUMS"), "utf8"));
    const listed = pinnedSums.find(([, path]) => path === "release.json");
    assert(
      listed && listed[0] === sha256File(join(pinned.dir, "release.json")),
      "the tree sums cover the manifest that names the digests",
    );
    log("the platform manifest carries the digests, and its sums cover it");

    // The sums are sha256sum-shaped, sorted, and match the bytes.
    const parsed = parseSums(readFileSync(join(first.dir, "SHA256SUMS"), "utf8"));
    assert(parsed.length === first.files, "one line per file");
    const paths = parsed.map(([, path]) => path);
    assert(
      paths.join("\n") === [...paths].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0)).join("\n"),
      "the sums are sorted",
    );
    for (const [hash, path] of parsed) {
      assert(sha256File(join(first.dir, path)) === hash, `hash of ${path}`);
    }
    assert(!paths.includes("SHA256SUMS"), "the sums never list themselves");
    assert(!paths.some(isHidden), "the sums cover no hidden path, which could not be uploaded");
    log(`${parsed.length} files summed, sorted, and re-hashing clean`);

    // Idempotent: a second run reproduces the same list.
    const second = assemble({ ...base, commit: "0".repeat(40) });
    assert(
      readFileSync(join(first.dir, "SHA256SUMS"), "utf8") ===
        readFileSync(join(second.dir, "SHA256SUMS"), "utf8"),
      "a re-run reproduces the same SHA256SUMS",
    );
    log("a re-run reproduces the same SHA256SUMS");

    // The archive and its one-line list agree.
    assert(existsSync(first.archive), "the archive exists");
    const [line] = parseSums(readFileSync(first.archiveSums, "utf8"));
    assert(line[0] === sha256File(first.archive), "the archive line matches the archive");
    assert(line[1] === basename(first.archive), "the archive line names the archive");
    log("the archive line matches the archive");

    // `sha256sum -c` (or macOS's `shasum`) accepts the tree list. This is the
    // claim the docs make, so the self-test makes it against the tool at hand.
    const checker = ["sha256sum", "shasum"].find((tool) => {
      try {
        execFileSync("sh", ["-c", `command -v ${tool}`], { stdio: "ignore" });
        return true;
      } catch {
        return false;
      }
    });
    if (checker) {
      const args = checker === "sha256sum" ? ["-c", "SHA256SUMS"] : ["-a", "256", "-c", "SHA256SUMS"];
      execFileSync(checker, args, { cwd: first.dir, stdio: ["ignore", "ignore", "pipe"] });
      log(`${checker} -c accepts the tree's SHA256SUMS`);
    } else {
      log("neither sha256sum nor shasum is here; skipped the -c check");
    }

    // The publishing step: every platform leg's archive in one directory, one
    // manifest, one combined list.
    writeFileSync(join(out, "marula-9.9.9-macos-arm64.tar.gz"), "fake-macos-archive\n");
    writeFileSync(join(out, "marula-9.9.9-offline-linux-x64.tar.zst"), "fake-offline\n");
    // Each leg writes its own one-line sums file; the publishing job signs them.
    writeFileSync(
      join(out, "SHA256SUMS-macos-arm64"),
      renderSums([
        [sha256File(join(out, "marula-9.9.9-macos-arm64.tar.gz")), "marula-9.9.9-macos-arm64.tar.gz"],
      ]),
    );
    const published = writeManifest({ version: "9.9.9", out, commit: "0".repeat(40) });
    assert(published.platforms.length === 2, "two platform archives are discovered");
    const manifest = JSON.parse(readFileSync(join(out, "release.json"), "utf8"));
    assert(
      manifest.assets["linux-x64"].archive === "marula-9.9.9-linux-x64.tar.gz",
      "the manifest names linux-x64's archive",
    );
    assert(
      manifest.assets["linux-x64"].offline === "marula-9.9.9-offline-linux-x64.tar.zst",
      "the manifest names the offline bundle when there is one",
    );
    assert(manifest.assets["macos-arm64"], "the manifest names macos-arm64");
    // The update engine reads this document directly, so the address and the
    // checksum an operator's `--check` quotes have to be in it.
    assert(
      manifest.assets["linux-x64"].url ===
        "https://github.com/MarulaHQ/marula-core/releases/download/v9.9.9/marula-9.9.9-linux-x64.tar.gz",
      `the manifest names where linux-x64 downloads from: ${manifest.assets["linux-x64"].url}`,
    );
    assert(
      manifest.assets["linux-x64"].sha256 === sha256File(join(out, "marula-9.9.9-linux-x64.tar.gz")),
      "the manifest publishes the archive's checksum",
    );
    assert(manifest.channel === "stable", "a release belongs to a channel");
    assert(Array.isArray(manifest.advisories), "a release carries advisories, empty or not");
    fail(() => writeManifest({ version: "8.8.8", out }), "marula-8.8.8-");
    log("the manifest covers every platform it finds, with its download address and checksum");

    const combined = parseSums(readFileSync(join(out, "SHA256SUMS"), "utf8"));
    assert(
      combined.some(([, path]) => path === "release.json"),
      "the combined list covers the manifest",
    );
    assert(
      !combined.some(([, path]) => path.endsWith(".sig")),
      "the combined list never claims a signature's hash",
    );
    for (const [hash, path] of combined) {
      assert(sha256File(join(out, path)) === hash, `combined hash of ${path}`);
    }
    if (checker) {
      const args = checker === "sha256sum" ? ["-c", "SHA256SUMS"] : ["-a", "256", "-c", "SHA256SUMS"];
      execFileSync(checker, args, { cwd: out, stdio: ["ignore", "ignore", "pipe"] });
      log(`${checker} -c accepts the combined SHA256SUMS`);
    }
    // The digests a release publishes ride in the manifest the checksum list
    // covers, and a tag in that field is refused rather than shipped.
    const digest = (service) =>
      `ghcr.io/marulahq/marula-${service}@sha256:${"a".repeat(64)}`;
    const imagesFile = join(out, "images.json");
    writeFileSync(imagesFile, JSON.stringify({ images: { "core-api": digest("core-api") } }));
    const advisoriesFile = join(out, "advisories.json");
    writeFileSync(
      advisoriesFile,
      JSON.stringify([
        {
          id: "M-9",
          severity: "security",
          summary: "a token can be read in the worker's debug log",
          affects: ["9.9.8"],
          fixed_in: "9.9.9",
        },
      ]),
    );
    writeManifest({
      version: "9.9.9",
      out,
      commit: "0".repeat(40),
      images: imagesFile,
      advisories: advisoriesFile,
      revokedBelow: "9.9.0",
    });
    const merged = JSON.parse(readFileSync(join(out, "release.json"), "utf8"));
    assert(
      merged.images["core-api"] === digest("core-api"),
      "the manifest carries the digest it was given",
    );
    assert(
      merged.advisories?.[0]?.id === "M-9" && merged.advisories[0].severity === "security",
      "the manifest carries the advisories it was given",
    );
    assert(merged.revoked_below === "9.9.0", "the manifest carries the revocation floor");
    writeManifest({ version: "9.9.9", out, revokedBelow: "9.9.0-rc.1" });
    assert(
      JSON.parse(readFileSync(join(out, "release.json"), "utf8")).revoked_below === "9.9.0-rc.1",
      "the revocation floor keeps the prerelease grammar update clients understand",
    );
    writeFileSync(
      join(out, "bad-advisories.json"),
      JSON.stringify([{ id: "M-10", severity: "urgent", summary: "x", fixed_in: "9.9.9" }]),
    );
    let refusedAdvisory = null;
    try {
      writeManifest({ version: "9.9.9", out, advisories: join(out, "bad-advisories.json") });
    } catch (error) {
      refusedAdvisory = error.message;
    }
    assert(
      refusedAdvisory?.includes("severity"),
      "an advisory whose severity the updater cannot order is refused",
    );
    let refusedUrl = null;
    try {
      writeManifest({ version: "9.9.9", out, releaseUrl: "" });
    } catch (error) {
      refusedUrl = error.message;
    }
    assert(
      refusedUrl?.includes("absolute"),
      "a download address that resolves to a bare path is refused",
    );
    let refusedQuery = null;
    try {
      writeManifest({
        version: "9.9.9",
        out,
        releaseUrl: "https://mirror.example/releases?mirror=1",
      });
    } catch (error) {
      refusedQuery = error.message;
    }
    assert(
      refusedQuery?.includes("query"),
      "a release root with a query string would swallow the archive name",
    );
    let refusedHost = null;
    try {
      writeManifest({ version: "9.9.9", out, releaseUrl: "https://:443/releases" });
    } catch (error) {
      refusedHost = error.message;
    }
    assert(
      refusedHost?.includes("http") || refusedHost?.includes("host"),
      "a release root with no host publishes an archive address nobody can fetch",
    );
    assert(
      parseSums(readFileSync(join(out, "SHA256SUMS"), "utf8")).some(([, path]) => path === "release.json"),
      "the digest-bearing manifest is the one the checksum list covers",
    );
    writeFileSync(
      join(out, "tagged.json"),
      JSON.stringify({ "core-api": "ghcr.io/marulahq/marula-core-api:9.9.9" }),
    );
    let refused = null;
    try {
      writeManifest({ version: "9.9.9", out, images: join(out, "tagged.json") });
    } catch (error) {
      refused = error.message;
    }
    assert(
      refused !== null && refused.includes("pins no digest"),
      "a tag in the images map is refused rather than shipped",
    );
    log("the manifest carries image digests, and refuses a tag in that field");

    process.stdout.write("self-test: ok\n");
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

function parseArgs(argv) {
  const options = {};
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    const value = () => {
      const next = argv[index + 1];
      if (next === undefined || next.startsWith("--")) {
        throw new Error(`${flag} needs a value`);
      }
      index += 1;
      return next;
    };
    switch (flag) {
      case "--version":
        options.version = value();
        break;
      case "--os":
        options.os = value();
        break;
      case "--arch":
        options.arch = value();
        break;
      case "--root":
        options.root = value();
        break;
      case "--out":
        options.out = value();
        break;
      case "--target-dir":
        options.targetDir = value();
        break;
      case "--target-triple":
        options.triple = value();
        break;
      case "--binary":
        options.binary = value();
        break;
      case "--commit":
        options.commit = value();
        break;
      case "--extra":
        // A file the binary needs beside it that the workspace does not build:
        // on Windows the OpenSSL DLLs the CLI links against. Repeatable, and it
        // lands in the checksum list like every other file.
        options.extra = [...(options.extra ?? []), value()];
        break;
      case "--no-archive":
        options.archive = false;
        break;
      case "--manifest":
        options.manifest = true;
        break;
      case "--images":
        // The digests `images.mjs` recorded, merged into the manifest this step
        // writes. Without it a bundle ships no `images` map, and an install that
        // pulls published images has nothing to pin.
        options.images = value();
        break;
      case "--channel":
        options.channel = value();
        break;
      case "--advisories":
        // A JSON array (or a document with an `advisories` key) describing the
        // advisories this release fixes. `marula update --check` quotes them,
        // and SHA256SUMS and the release key cover the result.
        options.advisories = value();
        break;
      case "--revoked-below":
        options.revokedBelow = value();
        break;
      case "--release-url":
        // Where the archives are downloaded from, for a mirror. The address is
        // published in a signed document, so it is a release decision.
        options.releaseUrl = value();
        break;
      case "--self-test":
        options.selfTest = true;
        break;
      case "-h":
      case "--help":
        options.help = true;
        break;
      default:
        throw new Error(`unknown flag ${flag}`);
    }
  }
  return options;
}

function usage() {
  return [
    "usage: assemble.mjs --version <semver> --os <linux|macos|windows> --arch <arm64|x64>",
    "                    [--out <dir>] [--root <repo>] [--target-dir <dir>]",
    "                    [--target-triple <triple>] [--binary <path>] [--commit <sha>]",
    "                    [--images <images.json>] [--no-archive]",
    "       assemble.mjs --manifest --version <semver> [--out <dir>] [--commit <sha>]",
    "                    [--images <images.json>] [--channel <name>]",
    "                    [--advisories <advisories.json>] [--revoked-below <version>]",
    "                    [--release-url <url>]",
    "       assemble.mjs --self-test",
  ].join("\n");
}

if (import.meta.filename === process.argv[1]) {
  let options;
  try {
    options = parseArgs(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`${error.message}\n${usage()}\n`);
    process.exit(2);
  }
  if (options.help) {
    process.stdout.write(`${usage()}\n`);
    process.exit(0);
  }
  if (options.selfTest) {
    try {
      selfTest();
    } catch (error) {
      process.stderr.write(`${error.message}\n`);
      process.exit(1);
    }
    process.exit(0);
  }
  if (options.manifest) {
    if (!options.version) {
      process.stderr.write(`--manifest needs --version\n${usage()}\n`);
      process.exit(2);
    }
    try {
      const published = writeManifest(options);
      process.stdout.write(
        `release.json names ${published.platforms.join(", ")}\n` +
          `combined SHA256SUMS covers ${published.files} files in ${published.out}\n`,
      );
    } catch (error) {
      process.stderr.write(`assemble: ${error.message}\n`);
      process.exit(1);
    }
    process.exit(0);
  }
  if (!options.version || !options.os || !options.arch) {
    process.stderr.write(`--version, --os and --arch are required\n${usage()}\n`);
    process.exit(2);
  }
  try {
    const result = assemble(options);
    process.stdout.write(
      [
        `assembled ${result.files} files into ${result.dir}`,
        `bundles: ${result.bundles.join(", ")}`,
        result.archive ? `archive: ${result.archive}` : "archive: skipped",
        result.archiveSums ? `sums for the release job to sign: ${result.archiveSums}` : "",
        `verify with: (cd ${result.dir} && sha256sum -c SHA256SUMS)`,
      ]
        .filter(Boolean)
        .join("\n") + "\n",
    );
  } catch (error) {
    process.stderr.write(`assemble: ${error.message}\n`);
    process.exit(1);
  }
}
