// The QA studio — one command, one page.
//
// `node e2e/qa-studio/build.mjs` runs the existing collectors, takes the
// screenshots the collectors do not take, and writes `pack.html` beside them.
// The pack is evidence: it is written under a git-ignored evidence directory,
// its JSON is inlined, its images are relative, and it is never committed.
//
// The phases are independent, so a lane can re-render an existing run without
// re-measuring:
//   node e2e/qa-studio/build.mjs --skip-collect --skip-capture   # pack only
//   node e2e/qa-studio/build.mjs --dry-run                       # plan only
//   node e2e/qa-studio/build.mjs --fixture <dir>                 # pack a fixture
//
// A collector that exits non-zero is expected when it finds something new: the
// sweep fails on an unbaselined finding, and that finding is what the pack is
// for. The build records the exit and keeps going. Only a setup error (no web
// bundle answering) stops it.

import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import * as path from "node:path";
import evidenceCore from "../helpers/evidence-core.cjs";
import { buildModel, readEvidence, stackUrls, writePack } from "./lib.mjs";

const REPO = path.resolve(import.meta.dirname, "..", "..");
const COLLECTORS = [
  ["pnpm", ["run", "e2e:roles"]],
  ["pnpm", ["run", "e2e:quality"]],
];

function printHelp() {
  console.log(`QA studio — build the pack

  node e2e/qa-studio/build.mjs [options]

  --out <dir>        where the pack goes (default: the lane evidence dir)
  --skip-collect     do not run the account matrix and the breadth sweep
  --skip-capture     do not take screenshots
  --fixture <dir>    build from an existing evidence directory; implies both skips
  --dry-run          print the plan and the cell count, change nothing
  --roles <ids>      capture roles (default owner,technician,portal)
  --widths <wxh>     capture widths (default 1440x900,390x844)
  --themes <names>   capture themes (default light,dark)
  --surfaces <spec>  capture surfaces: critical, all, or ids/paths (default critical)
  --resolved <file>  JSON map of dynamic surface id -> concrete path
  --limit <n>        stop the capture pass after n cells
  --viewport-only    capture the viewport instead of the full page

The pack defaults to the lane evidence directory inside \`design/\`, a
git-ignored tree. A path inside the repository that is not under design/ or
.kilo/ is refused: a pack is evidence, and evidence is never committed.

If no web bundle answers, the command starts the standalone build that
\`pnpm e2e:build-web\` produces and stops it when the pack is written. The
stack itself is not started: boot it with scripts/e2e-stack.sh first.`);
}

function parseArgs(argv) {
  const options = {
    out: "",
    skipCollect: false,
    skipCapture: false,
    fixture: "",
    dryRun: false,
    capture: { roles: "", widths: "", themes: "", surfaces: "", resolved: "", limit: "", viewportOnly: false },
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const value = argv[i + 1];
      if (value === undefined) throw new Error(`qa-studio: ${arg} needs a value`);
      i += 1;
      return value;
    };
    switch (arg) {
      case "--out":
        options.out = next();
        break;
      case "--skip-collect":
        options.skipCollect = true;
        break;
      case "--skip-capture":
        options.skipCapture = true;
        break;
      case "--fixture":
        options.fixture = next();
        options.skipCollect = true;
        options.skipCapture = true;
        break;
      case "--dry-run":
        options.dryRun = true;
        break;
      case "--roles":
        options.capture.roles = next();
        break;
      case "--widths":
        options.capture.widths = next();
        break;
      case "--themes":
        options.capture.themes = next();
        break;
      case "--surfaces":
        options.capture.surfaces = next();
        break;
      case "--resolved":
        options.capture.resolved = next();
        break;
      case "--limit":
        options.capture.limit = next();
        break;
      case "--viewport-only":
        options.capture.viewportOnly = true;
        break;
      case "--help":
      case "-h":
        printHelp();
        process.exit(0);
        break;
      default:
        throw new Error(`qa-studio: unknown argument ${arg}`);
    }
  }
  return options;
}

function git(args) {
  try {
    return execFileSync("git", ["-C", REPO, ...args], { encoding: "utf8" }).trim();
  } catch {
    return "";
  }
}

/** The lane evidence directory: E2E_EVIDENCE_DIR, else design/qa-<branch>. */
function defaultOut() {
  const urls = stackUrls(REPO);
  return evidenceCore.resolveEvidenceDir(
    {
      override: process.env.E2E_EVIDENCE_DIR,
      branch: git(["rev-parse", "--abbrev-ref", "HEAD"]),
      sha: git(["rev-parse", "--short", "HEAD"]),
      runId: urls.runId,
    },
    REPO,
  );
}

/**
 * A pack is evidence, so it must land where nothing can commit it: the
 * git-ignored design/ tree (or .kilo/), or outside the repository entirely
 * (a CI runner's temp dir). Anywhere else is refused rather than trusted to
 * a later `git add -A`.
 */
function assertEvidenceLocation(out) {
  const root = path.resolve(REPO);
  const inside = out === root || out.startsWith(root + path.sep);
  if (!inside) return;
  const allowed = [path.join(root, "design"), path.join(root, ".kilo")];
  if (allowed.some((dir) => out === dir || out.startsWith(dir + path.sep))) return;
  throw new Error(
    `qa-studio: refusing to write a pack inside the repository outside design/ or .kilo/: ${out}\n` +
      `           a pack is evidence and is never committed; use --out under design/ or outside the repo`,
  );
}

async function answers(url) {
  try {
    await fetch(url, { redirect: "manual", signal: AbortSignal.timeout(5000) });
    return true;
  } catch {
    return false;
  }
}

/**
 * Start the standalone bundle the suite serves, the same entry Playwright's
 * webServer config runs. It is only started when nothing answers, so a lane
 * with its own server already running keeps using it, and this process owns the
 * bundle it started either way (which is what lets the collectors adopt it).
 */
function startWebBundle(urls) {
  let target;
  try {
    target = new URL(urls.webUrl);
  } catch {
    return null;
  }
  const cwd = path.join(REPO, "apps/web");
  const entry = path.join(cwd, ".next/standalone/apps/web/server.js");
  if (!existsSync(entry)) return null;
  const child = spawn(process.execPath, [entry], {
    cwd,
    env: {
      ...process.env,
      HOSTNAME: target.hostname === "localhost" ? "127.0.0.1" : target.hostname,
      PORT: target.port || "3000",
      NEXT_PUBLIC_API_URL: urls.apiUrl,
    },
    stdio: ["ignore", "inherit", "inherit"],
  });
  return child;
}

async function waitForWeb(url, child, timeoutMs = 90_000) {
  const started = Date.now();
  while (Date.now() - started < timeoutMs) {
    if (child?.exitCode !== null && child?.exitCode !== undefined) return false;
    if (await answers(url)) return true;
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
  return false;
}

function run(command, args, env) {
  return new Promise((resolve) => {
    const started = Date.now();
    const child = spawn(command, args, { cwd: REPO, env, stdio: "inherit" });
    child.on("error", (error) => {
      resolve({ command: [command, ...args].join(" "), status: null, signal: null, durationMs: Date.now() - started, error: error.message });
    });
    child.on("close", (status, signal) => {
      resolve({ command: [command, ...args].join(" "), status, signal, durationMs: Date.now() - started });
    });
  });
}

function captureArgs(out, capture) {
  const args = [path.join(REPO, "e2e/qa-studio/capture.mjs"), "--out", out];
  if (capture.roles) args.push("--roles", capture.roles);
  if (capture.widths) args.push("--widths", capture.widths);
  if (capture.themes) args.push("--themes", capture.themes);
  if (capture.surfaces) args.push("--surfaces", capture.surfaces);
  if (capture.resolved) args.push("--resolved", capture.resolved);
  if (capture.limit) args.push("--limit", capture.limit);
  if (capture.viewportOnly) args.push("--viewport-only");
  return args;
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const urls = stackUrls(REPO);
  const out = options.fixture
    ? path.resolve(REPO, options.fixture)
    : options.out
      ? path.resolve(REPO, options.out)
      : defaultOut();
  assertEvidenceLocation(out);

  const plan = {
    out,
    pack: path.join(out, "pack.html"),
    collectors: options.skipCollect ? [] : COLLECTORS.map(([command, args]) => [command, ...args].join(" ")),
    capture: options.skipCapture ? null : ["node", ...captureArgs(out, options.capture)].join(" "),
  };

  if (options.dryRun) {
    console.log("[qa-studio] plan");
    console.log(`  pack       ${plan.pack}`);
    console.log(`  evidence   ${path.join(out, "quality")}`);
    console.log(`  collect    ${plan.collectors.length ? plan.collectors.join("\n             ") : "skipped"}`);
    console.log(`  capture    ${plan.capture ?? "skipped"}`);
    console.log(`  web        ${urls.webUrl}`);
    console.log(`  api        ${urls.apiUrl}`);
    return;
  }

  const needsWeb = !options.skipCollect || !options.skipCapture;
  let webChild = null;
  if (needsWeb) {
    if (await answers(urls.webUrl)) {
      console.log(`[qa-studio] using the web bundle already answering at ${urls.webUrl}`);
    } else {
      console.log(`[qa-studio] ${urls.webUrl} does not answer; starting the standalone bundle`);
      webChild = startWebBundle(urls);
      const up = webChild !== null && (await waitForWeb(urls.webUrl, webChild));
      if (!up) {
        webChild?.kill("SIGTERM");
        console.error(
          `[qa-studio] could not start the web bundle at ${urls.webUrl}.\n` +
            `  Build it first, or start your own server:\n` +
            `    scripts/e2e-stack.sh up\n` +
            `    pnpm e2e:build-web\n` +
            `    node e2e/qa-studio/build.mjs\n` +
            `  To review evidence that already exists:\n` +
            `    node e2e/qa-studio/build.mjs --skip-collect --skip-capture`,
        );
        process.exit(1);
      }
    }
  }

  try {
    mkdirSync(out, { recursive: true });
    const collect = {
      generated: new Date().toISOString(),
      out,
      env: { webUrl: urls.webUrl, apiUrl: urls.apiUrl },
      commands: [],
    };

    if (!options.skipCollect) {
      // The collectors write through e2e/helpers/evidence.ts, so
      // E2E_EVIDENCE_DIR points them at this pack. The two flags below make
      // them adopt the bundle this process probed or started:
      //   E2E_ALLOW_REUSE=1  the config's documented opt-in for a harness that
      //                      owns the server it measures against;
      //   CI=""              the config only reuses `!CI && ALLOW_REUSE`, and
      //                      this review run is not the CI gate. The cost is
      //                      zero retries, which a review wants anyway: a
      //                      retried cell hides the flake the pack should show.
      const env = { ...process.env, E2E_EVIDENCE_DIR: out, E2E_ALLOW_REUSE: "1", CI: "" };
      for (const [command, args] of COLLECTORS) {
        console.log(`[qa-studio] collect: ${command} ${args.join(" ")}`);
        const result = await run(command, args, env);
        collect.commands.push(result);
        if (result.error) throw new Error(`qa-studio: could not run ${result.command}: ${result.error}`);
        if (result.status !== 0) {
          console.log(
            `[qa-studio] ${result.command} exited ${result.status ?? result.signal}. Its findings are still evidence; the pack includes them.`,
          );
        }
      }
    }

    writeFileSync(path.join(out, "collect.json"), `${JSON.stringify(collect, null, 2)}\n`);

    if (!options.skipCapture) {
      // Stop here when the collectors could not produce records at all: a
      // screenshot pass with no findings to join would look like a clean run.
      if (!existsSync(path.join(out, "quality"))) {
        throw new Error(
          `qa-studio: no collector records under ${path.join(out, "quality")}.\n` +
            `           Run with the collectors, or pass --skip-capture to review findings that already exist.`,
        );
      }
      console.log(`[qa-studio] capture: ${plan.capture}`);
      const result = await run(process.execPath, captureArgs(out, options.capture), { ...process.env });
      collect.commands.push(result);
      writeFileSync(path.join(out, "collect.json"), `${JSON.stringify(collect, null, 2)}\n`);
      if (result.error) throw new Error(`qa-studio: could not run the capture pass: ${result.error}`);
      if (result.status !== 0) {
        console.log("[qa-studio] the capture pass exited non-zero; the pack reports the cells it could not take.");
      }
    }

    const evidence = readEvidence({ repo: REPO, out });
    const model = buildModel(evidence, { repo: REPO, out });
    writePack(model, { repo: REPO });

    const { stats } = model;
    console.log("[qa-studio] pack ready");
    console.log(`  ${model.runLabel}/pack.html`);
    console.log(
      `  ${stats.captured} captures across ${stats.cells} cells; ${stats.missingCaptures} cells without one`,
    );
    console.log(
      `  ${stats.findings} findings: ${stats.errors} errors (${stats.newErrors} new against the baseline), ${stats.warnings} warnings`,
    );
    if (model.warnings.length > 0) {
      console.log(`  ${model.warnings.length} warning(s); the page lists them first`);
      for (const warning of model.warnings.slice(0, 5)) console.log(`    - ${warning}`);
    }
    const newErrors = model.findings.filter((finding) => finding.severity === "error" && !finding.known);
    if (newErrors.length > 0) {
      console.log("  new errors:");
      for (const finding of newErrors.slice(0, 8)) {
        console.log(`    - ${finding.surface} ${finding.role} ${finding.theme} ${finding.width} ${finding.check} ${finding.selector}: ${finding.message}`);
      }
      if (newErrors.length > 8) console.log(`    ... and ${newErrors.length - 8} more in the pack`);
    }
    if (stats.cells === 0) {
      // A page with nothing on it is not a clean run, it is a missing one.
      // The pack is still written so the warning block explains the hole.
      console.error("[qa-studio] the pack is empty: no collector record and no capture was found");
      process.exitCode = 1;
    }
  } finally {
    // Only the bundle this process started is stopped here. A server the lane
    // was already running belongs to the lane.
    webChild?.kill("SIGTERM");
  }
}

main().catch((error) => {
  console.error(`[qa-studio] ${error instanceof Error ? error.message : String(error)}`);
  process.exit(1);
});
