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
// Install it once per spec module (the harness does; specs importing
// `@playwright/test` directly call it themselves). The checker fails when a
// spec does neither, so no test can accidentally bypass a live entry.
import { readFileSync } from "node:fs";
import * as path from "node:path";
import type { TestInfo, TestType } from "@playwright/test";
import {
  describeQuarantine,
  findQuarantineEntry,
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
 * Register the quarantine hook. Safe to call once per spec module; the harness
 * calls it for every spec that imports the shared `test`.
 */
export function installQuarantine<TArgs extends object, TWorkerArgs extends object>(
  test: TestType<TArgs, TWorkerArgs>,
): void {
  test.beforeEach(({}, testInfo) => {
    const entries = registry();
    const unknown = unknownQuarantineTags(entries, testInfo.tags);
    if (unknown.length > 0) {
      throw new Error(
        `[quarantine] ${unknown.join(", ")} has no entry in ${registryFile()}. ` +
          `Add { id, spec, owner, reason, expires } or remove the tag.`,
      );
    }
    const entry = findQuarantineEntry(entries, testInfo.tags);
    if (!entry) return;

    const day = today();
    const description = describeQuarantine(entry);
    if (!specMatches(testInfo, entry)) {
      throw new Error(
        `[quarantine] "${entry.id}" is registered for ${entry.spec} but ran from ` +
          `${testInfo.file}. Move the tag or correct the entry's spec.`,
      );
    }
    if (isExpired(entry, day)) {
      throw new Error(
        `[quarantine] EXPIRED "${entry.id}" on ${entry.expires} (${description}). ` +
          `The test runs again: fix it, or renew the entry with a fresh reason.`,
      );
    }

    testInfo.annotations.push({ type: "quarantine", description });
    // The list reporter and a CI log carry this line; the annotation carries
    // the same text into the JSON report.
    console.log(`[quarantine] skip "${testInfo.title}" — ${description}`);
    test.skip(true, `quarantined: owner=${entry.owner} expires=${entry.expires}`);
  });
}
