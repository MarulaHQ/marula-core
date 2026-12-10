// flake-budget.ts — one retry-budget verdict across every shard.
//
// `e2e/helpers/budget.ts` sets FLAKE_BUDGET as a whole-run number. Each matrix
// job runs `flake-gate.ts` on its own report, which is a fast local signal but
// not the budget: four shards that each retry three tests would pass four local
// gates with twelve retries. This script reads the per-shard flow reports the
// e2e job uploads and applies the budget once.
//
// Run after the e2e matrix:
//   node e2e/flake-budget.ts e2e/test-results/shards
import fs from "node:fs";
import * as path from "node:path";
import { FLAKE_BUDGET, MAX_RETRIES } from "./helpers/budget.ts";

interface ReportCase {
  title: string;
  results?: { status: string }[];
  tests?: { results?: { status: string }[] }[];
}

interface ReportSuite {
  title?: string;
  specs?: ReportCase[];
  suites?: ReportSuite[];
}

interface ReportSpec {
  ok?: boolean;
  stats?: { expected?: number; unexpected?: number; flaky?: number; skipped?: number };
  suites: ReportSuite[];
}

/** Walk the nested suite tree, carrying the project title for readable output. */
function* walkSpecs(suites: ReportSuite[], project = ""): Generator<ReportCase & { project: string }> {
  for (const suite of suites) {
    const current = suite.title || project;
    for (const spec of suite.specs ?? []) yield { ...spec, project: current };
    yield* walkSpecs(suite.suites ?? [], current);
  }
}

function main(): number {
  const dir = process.argv[2];
  const expected = Number(process.argv[3] ?? 0);
  if (!dir) {
    console.error("[flake-budget] usage: node e2e/flake-budget.ts <report-dir> [expected-shards]");
    return 1;
  }
  const files = fs.existsSync(dir)
    ? fs.readdirSync(dir).filter((name) => name.endsWith(".json")).sort()
    : [];
  if (files.length === 0) {
    console.error(`[flake-budget] no flow reports in ${dir} — the matrix produced none`);
    return 1;
  }
  // One shard that dies before writing a report must not turn into a PASS on
  // the survivors. The plan job tells this job how many shards it launched.
  if (expected > 0 && files.length !== expected) {
    console.error(
      `[flake-budget] expected ${expected} shard report(s), found ${files.length} — ` +
        `a shard did not produce a report, so the budget covers an incomplete run`,
    );
    return 1;
  }

  let tests = 0;
  let results = 0;
  let unexpected = 0;
  let skipped = 0;
  let flakyTotal = 0;
  let worstRetry = 0;
  const flaky: string[] = [];

  for (const file of files) {
    let report: ReportSpec;
    try {
      report = JSON.parse(fs.readFileSync(path.join(dir, file), "utf8")) as ReportSpec;
    } catch (error) {
      console.error(`[flake-budget] ${file}: ${(error as Error).message}`);
      return 1;
    }
    const specs = [...walkSpecs(report.suites ?? [])];
    // `tests` is a declaration count (one per spec). The execution counters
    // below come from Playwright's result stats, so they share one unit: a
    // declaration skipped in two projects is two results.
    tests += specs.length;
    const reportExpected = report.stats?.expected ?? 0;
    const reportUnexpected = report.stats?.unexpected ?? 0;
    const reportSkipped = report.stats?.skipped ?? 0;
    unexpected += reportUnexpected;
    skipped += reportSkipped;
    results += reportExpected + reportUnexpected + reportSkipped + (report.stats?.flaky ?? 0);
    // Playwright counts a test that needed a retry as flaky even when the
    // retry ends skipped, which is the budget's intent: it needed a retry.
    // Fall back to the local count only when a report has no stats block.
    let reportFlaky = 0;
    for (const spec of specs) {
      const runs = (spec.tests ?? [{ results: spec.results }]).map((test) => ({
        status: test.results?.at(-1)?.status ?? "unknown",
        attempts: test.results?.length ?? 0,
      }));
      for (const run of runs) {
        if (run.status === "passed" && run.attempts > 1) {
          reportFlaky += 1;
          flaky.push(`${file} — ${spec.project} — ${spec.title}`);
          worstRetry = Math.max(worstRetry, run.attempts - 1);
        }
      }
    }
    flakyTotal += report.stats?.flaky ?? reportFlaky;
  }

  console.log(
    `[flake-budget] ${files.length} reports, ${tests} specs, ${results} results, ` +
      `${flakyTotal} flaky (budget ${FLAKE_BUDGET}), max retries used ${worstRetry}/${MAX_RETRIES}, ` +
      `${unexpected} failures`,
  );
  for (const line of flaky) console.log(`  flaky: ${line}`);

  if (unexpected > 0) {
    console.error(`[flake-budget] FAIL — ${unexpected} failures across the matrix`);
    return 1;
  }
  if (tests === 0) {
    console.error("[flake-budget] FAIL — reports parsed but contain no tests");
    return 1;
  }
  if (results - skipped <= 0) {
    console.error("[flake-budget] FAIL — no test ran to an outcome across the matrix");
    return 1;
  }
  if (flakyTotal > FLAKE_BUDGET) {
    console.error(`[flake-budget] FAIL — ${flakyTotal} retried tests exceed the budget of ${FLAKE_BUDGET}`);
    return 1;
  }
  console.log("[flake-budget] PASS");
  return 0;
}

process.exitCode = main();
