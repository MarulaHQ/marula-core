#!/usr/bin/env node
/**
 * packages.mjs — render the package-manager channels from release artifacts.
 *
 * One release set feeds four channels: Homebrew, winget, apt and dnf. The
 * Linux package builders live beside this file as shell scripts because they
 * call `dpkg-deb`, `rpmbuild` and `makensis`; this file owns the channels whose
 * output is text (the Homebrew formula and cask, the winget manifests) and the
 * deterministic test fixture the CI matrix packages.
 *
 *   node scripts/release/packages.mjs homebrew \
 *     --version 0.8.0 --release-dir dist/release --out dist/packages
 *   node scripts/release/packages.mjs homebrew --desktop-zip Marula-macos-arm64.zip \
 *     --desktop-version 0.8.0 ...
 *   node scripts/release/packages.mjs winget \
 *     --version 0.8.0 --installer marula-0.8.0-windows-x64-setup.exe --out dist/packages
 *   node scripts/release/packages.mjs fixture --version 0.8.0 --os linux --arch x64 --out /tmp/fixture
 *   node scripts/release/packages.mjs --self-test
 *
 * Nothing here reads a signing key. Homebrew's own sha256 check is the
 * verification at install time; the generated formula states that the
 * checksum came from the release's signed SHA256SUMS rather than claiming the
 * formula re-verifies the SSH signature.
 */
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";

const RELEASE_REPO = "MarulaHQ/marula-core";
const RELEASE_ROOT = `https://github.com/${RELEASE_REPO}/releases/download`;
const WINGET_SCHEMA = "1.28.0";
/** Plain X.Y.Z only: the release pipeline refuses prerelease and build suffixes. */
const RELEASE_VERSION = /^[0-9]+\.[0-9]+\.[0-9]+$/;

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

function requireFlag(args, name) {
  if (!args[name]) fail(`--${name} is required`);
  return args[name];
}

function requireVersion(value, name = "version") {
  if (!RELEASE_VERSION.test(value ?? "")) {
    fail(`--${name} must be a plain X.Y.Z semver without a leading v (got ${JSON.stringify(value)})`);
  }
  return value;
}

function requireFile(path, what) {
  if (!existsSync(path) || !statSync(path).isFile()) fail(`${what} is missing: ${path}`);
  return path;
}

function sha256File(path) {
  const hash = createHash("sha256");
  hash.update(readFileSync(path));
  return hash.digest("hex");
}

function write(path, content) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function requireSha256(value, what) {
  if (!/^[0-9a-f]{64}$/i.test(value ?? "")) fail(`${what} must be a 64-character hex digest`);
  return value.toLowerCase();
}

function requireHttpsUrl(value, what) {
  let url;
  try {
    url = new URL(value);
  } catch {
    fail(`${what} must be an absolute URL`);
  }
  const loopbackHttp =
    url.protocol === "http:" && ["127.0.0.1", "localhost"].includes(url.hostname);
  if (url.protocol !== "https:" && !loopbackHttp) {
    fail(`${what} must be an https address`);
  }
  return value;
}

function releaseUrl(version, asset) {
  return `${RELEASE_ROOT}/v${version}/${asset}`;
}

function desktopUrl(version, asset) {
  return `${RELEASE_ROOT}/desktop-v${version}/${asset}`;
}

function coreAsset(version, os, arch) {
  return `marula-${version}-${os}-${arch}.tar.gz`;
}

/** The three archives a Homebrew formula installs from. */
export function homebrewInputs(args) {
  const version = requireVersion(requireFlag(args, "version"));
  const dir = requireFlag(args, "release-dir");
  const macos = requireFile(join(dir, coreAsset(version, "macos", "arm64")), "macOS arm64 archive");
  const linuxX64 = requireFile(join(dir, coreAsset(version, "linux", "x64")), "Linux x64 archive");
  const linuxArm64 = requireFile(join(dir, coreAsset(version, "linux", "arm64")), "Linux arm64 archive");
  const releaseRoot = args["release-url"]
    ? requireHttpsUrl(args["release-url"], "release URL").replace(/\/+$/, "")
    : undefined;
  const urlFor = (name) => (releaseRoot ? `${releaseRoot}/${name}` : releaseUrl(version, name));
  const inputs = {
    version,
    tap: args.tap ?? "marulahq/tap",
    archives: {
      "macos-arm64": { name: basename(macos), sha256: sha256File(macos), url: urlFor(basename(macos)) },
      "linux-x64": { name: basename(linuxX64), sha256: sha256File(linuxX64), url: urlFor(basename(linuxX64)) },
      "linux-arm64": { name: basename(linuxArm64), sha256: sha256File(linuxArm64), url: urlFor(basename(linuxArm64)) },
    },
  };
  if (args["desktop-version"] || args["desktop-zip"] || args["desktop-sha256"]) {
    const desktopVersion = requireVersion(
      requireFlag(args, "desktop-version"),
      "desktop-version",
    );
    const zip = requireFile(requireFlag(args, "desktop-zip"), "desktop macOS zip");
    const sha256 = requireSha256(
      args["desktop-sha256"] ?? sha256File(zip),
      "desktop sha256",
    );
    const url = requireHttpsUrl(
      args["desktop-url"] ?? desktopUrl(desktopVersion, basename(zip)),
      "desktop URL",
    );
    inputs.cask = { version: desktopVersion, name: basename(zip), sha256, url };
  }
  return inputs;
}

/** The formula is deliberately explicit about what it does and does not verify. */
export function renderFormula(input) {
  const { version, archives } = input;
  const lines = [
    "# Generated by scripts/release/packages.mjs. Do not edit the tap copy by hand.",
    `class Marula < Formula`,
    `  desc "Open-source PSA for IT teams and MSPs"`,
    `  homepage "https://getmarula.com"`,
    `  version "${version}"`,
    `  license "AGPL-3.0-only"`,
    "",
    "  on_macos do",
    "    depends_on arch: :arm64",
    "    on_arm do",
    `      url "${archives["macos-arm64"].url}"`,
    `      sha256 "${archives["macos-arm64"].sha256}"`,
    "    end",
    "    # Intel macOS has no artifact until the bundle returns; the arch",
    "    # requirement refuses it before this URL is used.",
    "    on_intel do",
    `      url "${archives["macos-arm64"].url}"`,
    `      sha256 "${archives["macos-arm64"].sha256}"`,
    "    end",
    "  end",
    "",
    "  on_linux do",
    "    on_intel do",
    `      url "${archives["linux-x64"].url}"`,
    `      sha256 "${archives["linux-x64"].sha256}"`,
    "    end",
    "    on_arm do",
    `      url "${archives["linux-arm64"].url}"`,
    `      sha256 "${archives["linux-arm64"].sha256}"`,
    "    end",
    "  end",
    "",
    "  def install",
    '    odie "Marula has no macOS x86_64 build; Apple silicon or Linux is required." if OS.mac? && Hardware::CPU.intel?',
    '    bin.install "marula"',
    '    pkgshare.install "deploy", "release.json", "env.example", "gen-env.sh"',
    '    (pkgshare/"apps/installer").install "apps/installer/dist"',
    '    prefix.install "LICENSE", "README.md"',
    "    if OS.mac?",
    '      prefix.install "installers/macos/Marula Installer.app"',
    '      (bin/"marula-installer").write <<~SH',
    "        #!/bin/sh",
    '        export MARULA_COMPOSE_FILE="${MARULA_COMPOSE_FILE:-#{opt_pkgshare}/deploy/docker-compose.yml}"',
    '        exec "#{opt_prefix}/Marula Installer.app/Contents/MacOS/marula-installer" "$@"',
    "      SH",
    "    else",
    '      deb = Dir["installers/deb/*/data"].first',
    '      odie "the release archive carries no installer app" unless deb',
    '      libexec.install "#{deb}/usr/bin/marula-installer" => "marula-installer-bin"',
    '      gst_dir = "#{deb}/usr/lib/Marula Installer/gstreamer-1.0"',
    '      libexec.install gst_dir if Dir[gst_dir].any?',
    '      gst = "#{opt_libexec}/gstreamer-1.0"',
    "      (bin/\"marula-installer\").write <<~SH",
    "        #!/bin/sh",
    '        export MARULA_COMPOSE_FILE="${MARULA_COMPOSE_FILE:-#{opt_pkgshare}/deploy/docker-compose.yml}"',
    '        export LD_LIBRARY_PATH="#{gst}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"',
    '        exec "#{opt_libexec}/marula-installer-bin" "$@"',
    "      SH",
    "    end",
    '    chmod 0755, bin/"marula-installer"',
    "  end",
    "",
    "  def caveats",
    "    installer = OS.mac? ? \"#{opt_prefix}/Marula Installer.app\" : \"marula-installer\"",
    "    <<~EOS",
    "      The formula's sha256 is from the release's signed SHA256SUMS. Homebrew",
    "      verifies that checksum; it does not re-verify the release's SSH signature.",
    "      Installing the formula puts the CLI and the installer app on this machine",
    "      and does not deploy a stack.",
    "      Deploy with: marula install --compose-file #{opt_pkgshare}/deploy/docker-compose.yml \\\\",
    "        --ui-dir #{opt_pkgshare}/apps/installer/dist \\\\",
    "        --image-manifest #{opt_pkgshare}/release.json --images registry",
    "      The installer app is #{installer}.",
    "      Launch the installer with `marula-installer` so it receives the packaged",
    "      compose file (opening the macOS bundle directly needs",
    "      MARULA_COMPOSE_FILE=#{opt_pkgshare}/deploy/docker-compose.yml).",
    "      Removing the formula or upgrading it leaves marula.env and your data alone.",
    "    EOS",
    "  end",
    "",
    "  test do",
    '    assert_match version.to_s, shell_output("#{bin}/marula --version")',
    '    assert_path_exists bin/"marula-installer"',
    "    if OS.mac?",
    '      assert_path_exists prefix/"Marula Installer.app"',
    "    end",
    "  end",
    "end",
    "",
  ];
  return lines.join("\n");
}

export function renderCask(cask) {
  const tag = `desktop-v${cask.version}`;
  const url = cask.url.includes(tag) ? cask.url.replace(tag, "desktop-v#{version}") : cask.url;
  return [
    "# Generated by scripts/release/packages.mjs. Do not edit the tap copy by hand.",
    'cask "marula" do',
    `  version "${cask.version}"`,
    `  sha256 "${cask.sha256}"`,
    `  url "${url}"`,
    '  name "Marula"',
    '  desc "The PSA you own"',
    '  homepage "https://getmarula.com"',
    '  depends_on arch: :arm64',
    '  depends_on macos: :monterey',
    "",
    '  app "Marula.app"',
    "",
    "  zap trash: [",
    '    "~/Library/Application Support/Marula",',
    '    "~/Library/Caches/org.marula.desktop",',
    '    "~/Library/Preferences/org.marula.desktop.plist",',
    "  ]",
    "end",
    "",
  ].join("\n");
}

export function caskInputs(args) {
  const version = requireVersion(requireFlag(args, "desktop-version"), "desktop-version");
  const zip = requireFile(requireFlag(args, "desktop-zip"), "desktop macOS zip");
  return {
    version,
    name: basename(zip),
    sha256: requireSha256(args["desktop-sha256"] ?? sha256File(zip), "desktop sha256"),
    url: requireHttpsUrl(
      args["desktop-url"] ?? desktopUrl(version, basename(zip)),
      "desktop URL",
    ),
  };
}

export function renderHomebrew(input) {
  const files = {
    "Formula/marula.rb": renderFormula(input),
  };
  if (input.cask) files["Casks/marula.rb"] = renderCask(input.cask);
  return files;
}

export function renderWinget(input) {
  const files = {};
  const writePackage = (pkg, version, locale, installer) => {
    const [publisher, name] = pkg.split(".");
    const dir = `manifests/m/${publisher}/${name}/${version}`;
    files[`${dir}/${pkg}.yaml`] = [
      `# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.${WINGET_SCHEMA}.schema.json`,
      `# Generated by scripts/release/packages.mjs. Do not edit by hand.`,
      `PackageIdentifier: ${pkg}`,
      `PackageVersion: ${version}`,
      `DefaultLocale: en-US`,
      `ManifestType: version`,
      `ManifestVersion: ${WINGET_SCHEMA}`,
      "",
    ].join("\n");
    files[`${dir}/${pkg}.locale.en-US.yaml`] = [
      `# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.${WINGET_SCHEMA}.schema.json`,
      `# Generated by scripts/release/packages.mjs. Do not edit by hand.`,
      `PackageIdentifier: ${pkg}`,
      `PackageVersion: ${version}`,
      `PackageLocale: en-US`,
      `Publisher: Marula`,
      `PublisherUrl: https://getmarula.com`,
      `PublisherSupportUrl: https://github.com/${RELEASE_REPO}/issues`,
      `Author: Marula`,
      `PackageName: ${locale.name}`,
      `PackageUrl: https://getmarula.com`,
      `License: AGPL-3.0-only`,
      `LicenseUrl: https://github.com/${RELEASE_REPO}/blob/main/LICENSE`,
      `Copyright: Copyright (c) Marula contributors`,
      `ShortDescription: ${locale.short}`,
      `Description: ${locale.description}`,
      `Moniker: ${locale.moniker}`,
      `Tags:`,
      ...locale.tags.map((tag) => `- ${tag}`),
      `ReleaseNotesUrl: https://github.com/${RELEASE_REPO}/releases/tag/${locale.tag}`,
      `ManifestType: defaultLocale`,
      `ManifestVersion: ${WINGET_SCHEMA}`,
      "",
    ].join("\n");
    files[`${dir}/${pkg}.installer.yaml`] = [
      `# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.${WINGET_SCHEMA}.schema.json`,
      `# Generated by scripts/release/packages.mjs. Do not edit by hand.`,
      `PackageIdentifier: ${pkg}`,
      `PackageVersion: ${version}`,
      ...installer,
      `ManifestType: installer`,
      `ManifestVersion: ${WINGET_SCHEMA}`,
      "",
    ].join("\n");
  };

  if (!input.desktopOnly) {
    writePackage(
      "MarulaHQ.Marula",
      input.version,
      {
        name: "Marula",
        short: "Marula CLI and installer app",
        description:
          "Installs the marula command line tool and installer app. Installing the package does not pull images, write marula.env, or start a stack.",
        moniker: "marula",
        tags: ["psa", "helpdesk", "self-hosted", "cli", "installer"],
        tag: `v${input.version}`,
      },
      [
        `InstallerType: nullsoft`,
        `Scope: user`,
        `InstallModes:`,
        `- interactive`,
        `- silent`,
        `- silentWithProgress`,
        `UpgradeBehavior: install`,
        `Commands:`,
        `- marula`,
        `InstallerSwitches:`,
        `  Silent: /S`,
        `  SilentWithProgress: /S`,
        `Installers:`,
        `- Architecture: x64`,
        `  InstallerUrl: ${input.url}`,
        `  InstallerSha256: ${input.sha256.toUpperCase()}`,
      ],
    );
  }

  if (input.desktop) {
    const dver = requireVersion(input.desktop.version, "desktop-version");
    const switches =
      input.desktop.type === "nullsoft"
        ? [`InstallerType: nullsoft`, `InstallerSwitches:`, `  Silent: /S`, `  SilentWithProgress: /S`]
        : desktopTypeLines(input.desktop.type);
    writePackage(
      "MarulaHQ.MarulaDesktop",
      dver,
      {
        name: "Marula Desktop",
        short: "Marula desktop client",
        description:
          "The Marula desktop client for Windows. It connects to a Marula instance and does not deploy a stack.",
        moniker: "marula-desktop",
        tags: ["psa", "helpdesk", "desktop", "client"],
        tag: `desktop-v${dver}`,
      },
      [
        ...switches,
        `InstallModes:`,
        `- interactive`,
        `- silent`,
        `- silentWithProgress`,
        `UpgradeBehavior: install`,
        `Installers:`,
        `- Architecture: x64`,
        `  InstallerUrl: ${input.desktop.url}`,
        `  InstallerSha256: ${input.desktop.sha256.toUpperCase()}`,
      ],
    );
  }
  return files;
}

function desktopTypeLines(type) {
  if (type === "msi" || type === "wix") return [`InstallerType: wix`];
  fail(`--desktop-type must be nullsoft or msi/wix (got ${JSON.stringify(type)})`);
}

export function wingetInputs(args) {
  const desktopOnly = Boolean(args["desktop-only"]);
  const input = { desktopOnly };
  if (!desktopOnly) {
    const version = requireVersion(requireFlag(args, "version"));
    const installer = requireFile(requireFlag(args, "installer"), "Windows installer");
    const url = args.url ?? releaseUrl(version, basename(installer));
    if (!/^https:\/\//.test(url)) fail("--url must be an https address");
    const sha256 = args.sha256 ?? sha256File(installer);
    if (!/^[0-9a-f]{64}$/i.test(sha256)) fail("--sha256 must be a 64-character hex digest");
    input.version = version;
    input.url = url;
    input.sha256 = sha256;
  }
  if (args["desktop-version"] || args["desktop-artifact"] || args["desktop-url"]) {
    const desktopVersion = requireVersion(
      requireFlag(args, "desktop-version"),
      "desktop-version",
    );
    const artifact = args["desktop-artifact"]
      ? requireFile(args["desktop-artifact"], "desktop Windows artifact")
      : undefined;
    const desktopSha = requireSha256(
      args["desktop-sha256"] ?? (artifact ? sha256File(artifact) : undefined),
      "desktop sha256",
    );
    const name = artifact ? basename(artifact) : args["desktop-url"] ? basename(args["desktop-url"]) : fail("desktop artifact name is unknown");
    const type = args["desktop-type"] ?? (name.endsWith(".msi") ? "msi" : "nullsoft");
    if (!["nullsoft", "msi", "wix"].includes(type)) {
      fail(`--desktop-type must be nullsoft or msi/wix (got ${JSON.stringify(type)})`);
    }
    const desktopDownload = requireHttpsUrl(
      args["desktop-url"] ?? desktopUrlFor(desktopVersion, name),
      "desktop URL",
    );
    input.desktop = {
      version: desktopVersion,
      url: desktopDownload,
      sha256: desktopSha,
      type,
    };
  }
  if (desktopOnly && !input.desktop) {
    fail("--desktop-only needs --desktop-version and --desktop-artifact");
  }
  return input;
}

function desktopUrlFor(version, name) {
  return `${RELEASE_ROOT}/desktop-v${version}/${name}`;
}

/** Write a synthetic unpacked release tree for the package CI matrix. */
export function writeFixture(args) {
  const version = requireVersion(requireFlag(args, "version"));
  const os = requireFlag(args, "os");
  const arch = requireFlag(args, "arch");
  if (!["linux", "macos", "windows"].includes(os)) fail("--os must be linux, macos or windows");
  if (!["x64", "arm64"].includes(arch)) fail("--arch must be x64 or arm64");
  const out = resolve(requireFlag(args, "out"));
  const installerVersion = args["installer-version"] ?? "0.3.3";
  const desktopVersion = args["desktop-version"];
  const name = `marula-${version}-${os}-${arch}`;
  const root = join(out, name);
  rmSync(root, { recursive: true, force: true });
  mkdirSync(join(root, "deploy"), { recursive: true });
  mkdirSync(join(root, "apps", "installer", "dist"), { recursive: true });
  write(join(root, "deploy", "docker-compose.yml"), "services: {}\n")
  write(join(root, "deploy", "Dockerfile"), "FROM scratch\n");
  write(join(root, "apps", "installer", "dist", "index.html"), "<!doctype html><title>Marula Installer</title>\n");
  write(join(root, "env.example"), "MARULA_PROFILE=split\n");
  write(join(root, "gen-env.sh"), "#!/bin/sh\necho fixture\n");
  write(join(root, "README.md"), "# Marula fixture\n");
  write(join(root, "install.sh"), "#!/bin/sh\nexit 0\n");
  write(join(root, "LICENSE"), "AGPL-3.0-only fixture\n");
  const binaryName = os === "windows" ? "marula.exe" : "marula";
  const binary = join(root, binaryName);
  write(binary, os === "windows" ? "fixture windows binary\n" : `#!/bin/sh\necho "marula ${version}"\n`);
  chmodSync(binary, 0o755);
  chmodSync(join(root, "gen-env.sh"), 0o755);
  chmodSync(join(root, "install.sh"), 0o755);
  const manifest = {
    schema: "marula.release/1",
    version,
    os,
    arch,
    binary: binaryName,
    bundles: os === "linux" ? ["deb"] : os === "macos" ? ["macos", "dmg"] : ["nsis"],
    compose: ["deploy/docker-compose.yml", "deploy/docker-compose.all-in-one.yml"],
    ui: "apps/installer/dist",
  };
  if (desktopVersion) manifest.desktop_version = desktopVersion;
  write(join(root, "release.json"), `${JSON.stringify(manifest, null, 2)}\n`);

  if (os === "linux") {
    const debArch = arch === "x64" ? "amd64" : "arm64";
    const app = `Marula Installer_${installerVersion}_${debArch}`;
    const data = join(root, "installers", "deb", app, "data");
    write(join(data, "usr", "bin", "marula-installer"), "#!/bin/sh\necho \"marula-installer fixture\"\n");
    chmodSync(join(data, "usr", "bin", "marula-installer"), 0o755);
    write(
      join(data, "usr", "lib", "Marula Installer", "gstreamer-1.0", "libgsttauriasset.so"),
      "fixture plugin\n",
    );
    write(
      join(data, "usr", "share", "applications", "Marula Installer.desktop"),
      "[Desktop Entry]\nName=Marula Installer\nExec=marula-installer\nType=Application\n",
    );
    write(join(data, "usr", "share", "icons", "hicolor", "1024x1024", "apps", "marula-installer.png"), "fixture icon\n");
    write(join(root, "installers", "deb", app, "control", "control"), `Package: marula-installer\nVersion: ${installerVersion}\nArchitecture: ${debArch}\n`);
  } else if (os === "macos") {
    const appdir = join(root, "installers", "macos", "Marula Installer.app");
    write(
      join(appdir, "Contents", "Info.plist"),
      '<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>org.marula.installer</string></dict></plist>\n',
    );
    const installer = join(appdir, "Contents", "MacOS", "marula-installer");
    write(installer, "#!/bin/sh\necho \"marula-installer fixture\"\n");
    chmodSync(installer, 0o755);
  } else {
    write(join(root, "installers", "portable", "marula-installer.exe"), "fixture installer app\n");
    write(join(root, "installers", "nsis", `Marula Installer_${installerVersion}_x64-setup.exe`), "fixture nsis setup\n");
  }
  return root;
}

function commandHomebrew(args) {
  const input = homebrewInputs(args);
  const out = resolve(requireFlag(args, "out"));
  const files = renderHomebrew(input);
  for (const [rel, content] of Object.entries(files)) write(join(out, rel), content);
  console.log(`homebrew: wrote ${Object.keys(files).join(", ")} to ${out}`);
}

function commandCask(args) {
  const out = resolve(requireFlag(args, "out"));
  write(join(out, "Casks/marula.rb"), renderCask(caskInputs(args)));
  console.log(`cask: wrote Casks/marula.rb to ${out}`);
}

function commandWinget(args) {
  const input = wingetInputs(args);
  const out = resolve(requireFlag(args, "out"));
  const files = renderWinget(input);
  for (const [rel, content] of Object.entries(files)) write(join(out, rel), content);
  console.log(`winget: wrote ${Object.keys(files).length} manifest files to ${out}`);
}

function commandFixture(args) {
  const root = writeFixture(args);
  console.log(root);
}

function assert(condition, message) {
  if (!condition) throw new Error(`self-test: ${message}`);
}

function expectFail(fn, fragment, message) {
  try {
    fn();
  } catch (error) {
    assert(error.message.includes(fragment), `${message}: unexpected error ${error.message}`);
    return;
  }
  throw new Error(`self-test: ${message} (expected a refusal)`);
}

function selfTest() {
  const dir = mkdtempSync(join(tmpdir(), "marula-packages-test-"));
  try {
    const releaseDir = join(dir, "release");
    mkdirSync(releaseDir, { recursive: true });
    const hashes = {};
    for (const [os, arch] of [
      ["macos", "arm64"],
      ["linux", "x64"],
      ["linux", "arm64"],
    ]) {
      const file = join(releaseDir, coreAsset("0.9.0", os, arch));
      writeFileSync(file, `fixture ${os} ${arch}\n`);
      hashes[`${os}-${arch}`] = sha256File(file);
    }
    const desktopZip = join(dir, "Marula-macos-arm64.zip");
    writeFileSync(desktopZip, "desktop fixture\n");
    const homebrew = homebrewInputs({
      version: "0.9.0",
      "release-dir": releaseDir,
      "desktop-version": "0.9.0",
      "desktop-zip": desktopZip,
    });
    const formula = renderFormula(homebrew);
    assert(formula.includes(`sha256 "${hashes["macos-arm64"]}"`), "macOS sha256 missing from formula");
    assert(formula.includes(`sha256 "${hashes["linux-x64"]}"`), "Linux x64 sha256 missing from formula");
    assert(formula.includes(`sha256 "${hashes["linux-arm64"]}"`), "Linux arm64 sha256 missing from formula");
    assert(formula.includes("https://github.com/MarulaHQ/marula-core/releases/download/v0.9.0/marula-0.9.0-linux-x64.tar.gz"), "Linux x64 URL missing");
    assert(formula.includes("does not re-verify the release's SSH signature"), "formula must state signature scope");
    assert(formula.includes("does not deploy a stack"), "formula must say install does not deploy");
    assert(
      formula.includes("export MARULA_COMPOSE_FILE=\"${MARULA_COMPOSE_FILE:-#{opt_pkgshare}/deploy/docker-compose.yml}\""),
      "macOS installer launcher must bind the packaged compose file",
    );
    assert(
      formula.includes('exec "#{opt_prefix}/Marula Installer.app/Contents/MacOS/marula-installer" "$@"'),
      "macOS installer launcher must exec the bundled app binary",
    );
    const cask = renderCask(homebrew.cask);
    assert(cask.includes(`version "0.9.0"`), "cask version missing");
    assert(cask.includes(sha256File(desktopZip)), "cask sha256 missing");
    assert(cask.includes("desktop-v#{version}/Marula-macos-arm64.zip"), "cask URL missing");
    assert(cask.indexOf('cask "marula"') >= 0, "cask token missing");
    const caskOnly = caskInputs({ "desktop-version": "0.9.1", "desktop-zip": desktopZip });
    assert(renderCask(caskOnly).includes('version "0.9.1"'), "cask-only input did not render its version");

    const installer = join(dir, "marula-0.9.0-windows-x64-setup.exe");
    writeFileSync(installer, "installer fixture\n");
    const desktopMsi = join(dir, "Marula_0.9.0_x64_en-US.msi");
    writeFileSync(desktopMsi, "desktop msi fixture\n");
    const winget = wingetInputs({
      version: "0.9.0",
      installer,
      "desktop-version": "0.9.0",
      "desktop-artifact": desktopMsi,
    });
    const manifests = renderWinget(winget);
    const coreInstaller = manifests["manifests/m/MarulaHQ/Marula/0.9.0/MarulaHQ.Marula.installer.yaml"];
    assert(coreInstaller.includes("winget-manifest.installer.1.28.0.schema.json"), "winget installer schema header missing");
    assert(
      manifests["manifests/m/MarulaHQ/Marula/0.9.0/MarulaHQ.Marula.yaml"].includes(
        "winget-manifest.version.1.28.0.schema.json",
      ),
      "winget version schema header missing",
    );
    assert(
      manifests["manifests/m/MarulaHQ/Marula/0.9.0/MarulaHQ.Marula.locale.en-US.yaml"].includes(
        "winget-manifest.defaultLocale.1.28.0.schema.json",
      ),
      "winget locale schema header missing",
    );
    assert(coreInstaller.includes(`InstallerUrl: ${winget.url}`), "winget URL missing");
    assert(coreInstaller.includes(sha256File(installer).toUpperCase()), "winget sha256 missing");
    assert(coreInstaller.includes("Silent: /S"), "winget silent switch missing");
    const desktopInstaller =
      manifests["manifests/m/MarulaHQ/MarulaDesktop/0.9.0/MarulaHQ.MarulaDesktop.installer.yaml"];
    assert(desktopInstaller.includes("InstallerType: wix"), "desktop MSI type missing");
    assert(desktopInstaller.includes("desktop-v0.9.0/Marula_0.9.0_x64_en-US.msi"), "desktop URL missing");
    const desktopOnly = renderWinget(
      wingetInputs({
        "desktop-only": true,
        "desktop-version": "0.9.0",
        "desktop-artifact": desktopMsi,
      }),
    );
    assert(
      Object.keys(desktopOnly).every((path) => path.includes("/MarulaDesktop/")),
      "desktop-only winget render must not write the CLI manifest",
    );

    expectFail(
      () => homebrewInputs({ version: "v0.9.0", "release-dir": releaseDir }),
      "without a leading v",
      "v-prefixed version must be refused",
    );
    expectFail(
      () => homebrewInputs({ version: "0.9.0", "release-dir": join(dir, "missing") }),
      "macOS arm64 archive is missing",
      "missing archive must be refused",
    );
    expectFail(
      () =>
        wingetInputs({
          version: "0.9.0",
          installer,
          "desktop-version": "0.9.0",
          "desktop-artifact": desktopMsi,
          "desktop-type": "portable",
        }),
      "nullsoft or msi",
      "unknown desktop installer type must be refused",
    );
    expectFail(
      () => wingetInputs({ version: "0.9.0", installer, url: "http://example.com/a.exe" }),
      "https",
      "plain HTTP URL must be refused",
    );
    expectFail(
      () =>
        caskInputs({
          "desktop-version": "0.9.0",
          "desktop-zip": desktopZip,
          "desktop-sha256": "not-a-digest",
        }),
      "64-character hex digest",
      "bad cask digest must be refused",
    );
    expectFail(
      () =>
        wingetInputs({
          "desktop-only": true,
          "desktop-version": "0.9.0",
          "desktop-artifact": desktopMsi,
          "desktop-url": "http://example.com/Marula.msi",
        }),
      "https",
      "non-local HTTP desktop URL must be refused",
    );
    for (const bad of ["0.9.0-rc.1", "0.9.0+build.7", "0.9.0garbage"]) {
      expectFail(
        () => requireVersion(bad),
        "plain X.Y.Z",
        `a release version with suffix ${bad} must be refused`,
      );
    }

    const fixtureRoot = writeFixture({
      version: "0.9.0",
      os: "linux",
      arch: "x64",
      out: join(dir, "fixture"),
    });
    assert(existsSync(join(fixtureRoot, "marula")), "linux fixture binary missing");
    assert(existsSync(join(fixtureRoot, "installers", "deb")), "linux fixture installer missing");
    const winFixture = writeFixture({
      version: "0.9.0",
      os: "windows",
      arch: "x64",
      out: join(dir, "fixture-win"),
    });
    assert(existsSync(join(winFixture, "marula.exe")), "windows fixture binary missing");
    assert(
      existsSync(join(winFixture, "installers", "portable", "marula-installer.exe")),
      "windows fixture installer app missing",
    );
    console.log("self-test: ok");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const USAGE = `Usage
  node scripts/release/packages.mjs homebrew --version X.Y.Z --release-dir DIR --out DIR \\
       [--tap marulahq/tap] [--desktop-version X.Y.Z --desktop-zip FILE]
  node scripts/release/packages.mjs cask --desktop-version X.Y.Z --desktop-zip FILE --out DIR
  node scripts/release/packages.mjs winget --version X.Y.Z --installer FILE --out DIR \\
       [--url URL] [--desktop-version X.Y.Z --desktop-artifact FILE --desktop-type nullsoft|msi]
  node scripts/release/packages.mjs fixture --version X.Y.Z --os linux|macos|windows --arch x64|arm64 --out DIR
  node scripts/release/packages.mjs --self-test`;

function main() {
  const argv = process.argv.slice(2);
  if (argv.includes("--self-test")) {
    selfTest();
    return;
  }
  const [command, ...rest] = argv;
  if (command === "homebrew") {
    commandHomebrew(
      parseArgs(rest, {
        version: "value",
        "release-dir": "value",
        "release-url": "value",
        out: "value",
        tap: "value",
        "desktop-version": "value",
        "desktop-zip": "value",
        "desktop-sha256": "value",
        "desktop-url": "value",
      }),
    );
  } else if (command === "cask") {
    commandCask(
      parseArgs(rest, {
        "desktop-version": "value",
        "desktop-zip": "value",
        "desktop-sha256": "value",
        "desktop-url": "value",
        out: "value",
      }),
    );
  } else if (command === "winget") {
    commandWinget(
      parseArgs(rest, {
        version: "value",
        installer: "value",
        out: "value",
        url: "value",
        sha256: "value",
        "desktop-version": "value",
        "desktop-artifact": "value",
        "desktop-sha256": "value",
        "desktop-url": "value",
        "desktop-type": "value",
        "desktop-only": "boolean",
      }),
    );
  } else if (command === "fixture") {
    commandFixture(
      parseArgs(rest, {
        version: "value",
        os: "value",
        arch: "value",
        out: "value",
        "installer-version": "value",
        "desktop-version": "value",
      }),
    );
  } else {
    console.error(USAGE);
    process.exit(command === "-h" || command === "--help" ? 0 : 1);
  }
}

if (import.meta.filename === process.argv[1]) {
  try {
    main();
  } catch (error) {
    console.error(`packages: ${error.message}`);
    process.exit(1);
  }
}
