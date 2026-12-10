// quarantine.ts — the runtime half of the quarantine registry.
//
// `e2e/quarantine.json` records a test the team knows is red, with the person
// or group who owns it, a reason and an expiry date. This module turns a live
// entry into a VISIBLE skip: the report carries a `quarantine` annotation, the
// CI log carries a line naming the owner and the date, and the skip reason
// Playwright records names both too. An expired entry, a tag with no entry, or
// a tag that fires from a file other than the one registered is a FAILURE, not
// a skip — a quarantine that nobody has to revisit is just a deleted test.
//
// The pure rules (validation, expiry, matching) live in
// suite-registry-core.cjs so `node e2e/check-e2e-registry.mjs` can prove them
// without a browser or a stack.
//
// The rule is enforced by an AUTO FIXTURE, not a beforeEach hook. A hook
// registered from a shared module attaches to whichever spec file happened to
// load that module first, so it can be absent for the next file in the same
// worker — the canary caught exactly that on its first CI run and only skipped
// on retry. A fixture belongs to the test type, so it runs for every test that
// uses the shared `test`, in any file and in any order.
//
// The shared fixture in `e2e/helpers/harness.ts` carries `quarantineFixtures`.
// A spec that imports `@playwright/test` directly imports `quarantineTest`
// from this module instead. The checker fails a spec that does neither, so no
// test can bypass a live entry.
import { readFileSync } from "node:fs";
import * as path from "node:path";
import { test as base, type Fixtures, type TestInfo } from "@playwright/test";
import {
  describeQuarantine,
  findQuarantineEntries,
  isExpired,
  today,
  unknownQuarantineTags,
  validateQuarantine,
  type QuarantineEntry,
} from "./suite-registry-core.cjs";

const DEFAULT_REGISTRY = path.join(__dirname, "..", "quarantine.json");

/** `E2E_QUARANTINE_FILE` is how a gate proves the mechanism on a fixture
 *  without committing a bogus entry to the real registry. An absolute path is
 *  used as given; a relative one resolves against the repo root, so the
 *  variable means the same thing from `pnpm`, a spec and a shell. */
function registryFile(): string {
  const override = process.env.E2E_QUARANTINE_FILE;
  if (!override) return DEFAULT_REGISTRY;
  return path.isAbsolute(override) ? override : path.resolve(__dirname, "..", "..", override);
}

let cachedEntries: QuarantineEntry[] | undefined;

function registry(): QuarantineEntry[] {
  if (cachedEntries) return cachedEntries;
  const file = registryFile();
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(file, "utf8"));
  } catch (error) {
    throw new Error(`[quarantine] cannot read ${file}: ${(error as Error).message}`);
  }
  const verdict = validateQuarantine(parsed, file);
  if (!verdict.ok) {
    throw new Error(`[quarantine] invalid registry:\n  ${verdict.problems.join("\n  ")}`);
  }
  cachedEntries = verdict.entries;
  return cachedEntries;
}

function specMatches(testInfo: TestInfo, entry: QuarantineEntry): boolean {
  return testInfo.file.replace(/\\/g, "/").endsWith(`/${entry.spec}`);
}

/**
 * Run the registry check for one test. Throws on a registry problem or an
 * expired entry, and skips when the entry is live. Called by the auto fixture
 * below, so every test that uses this test type is covered.
 */
export function quarantineGate(testInfo: TestInfo): void {
  const entries = registry();
  const unknown = unknownQuarantineTags(entries, testInfo.tags);
  if (unknown.length > 0) {
    throw new Error(
      `[quarantine] ${unknown.join(", ")} has no entry in ${registryFile()}. ` +
        `Add { id, spec, owner, reason, expires } or remove the tag.`,
    );
  }
  const matching = findQuarantineEntries(entries, testInfo.tags);
  if (matching.length === 0) return;

  const day = today();
  // Every tag on the test is validated, not only the one that would skip it:
  // a second tag pointing at another spec must still fail rather than hide
  // behind a valid first entry.
  for (const entry of matching) {
    if (!specMatches(testInfo, entry)) {
      throw new Error(
        `[quarantine] "${entry.id}" is registered for ${entry.spec} but ran from ` +
          `${testInfo.file}. Move the tag or correct the entry's spec.`,
      );
    }
    if (isExpired(entry, day)) {
      throw new Error(
        `[quarantine] EXPIRED "${entry.id}" on ${entry.expires} ` +
          `(${describeQuarantine(entry)}). The test runs again: fix it, or renew ` +
          `the entry with a fresh reason.`,
      );
    }
  }

  const entry: QuarantineEntry = matching[0];
  const description = describeQuarantine(entry);

  testInfo.annotations.push({ type: "quarantine", description });
  // The list reporter and a CI log carry this line; the annotation carries
  // the same text into the JSON report.
  console.log(`[quarantine] skip "${testInfo.title}" — ${description}`);
  base.skip(true, `quarantined: owner=${entry.owner} expires=${entry.expires}`);
}

/** The fixture the shared test and `quarantineTest` both register. */
export const quarantineFixtures: Fixtures<{ quarantine: void }> = {
  quarantine: [
    async ({}, use, testInfo) => {
      quarantineGate(testInfo);
      await use();
    },
    { auto: true, scope: "test" },
  ],
};

/** For specs that import `@playwright/test` directly: same test type plus the
 *  quarantine auto fixture. */
export const quarantineTest = base.extend<{ quarantine: void }>(quarantineFixtures);
