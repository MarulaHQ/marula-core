// The pack summary the QA studio workflow writes to the job page.
//
// The workflow passes `<pack dir>/pack.json`. A build that never wrote a pack
// still runs this step (`if: always()`), so a missing file is a sentence, not a
// crash: the build step's log is where the reason lives.
//
// Local use is the same: `node e2e/qa-studio/summary.mjs <dir>/pack.json`.

import { appendFileSync, readFileSync } from "node:fs";

const file = process.argv[2];
if (!file) {
  console.error("qa-studio summary: pass the path to pack.json");
  process.exit(2);
}

let summary = "";
try {
  const pack = JSON.parse(readFileSync(file, "utf8"));
  const stats = pack.stats ?? {};
  summary = [
    "## QA studio pack",
    "",
    `- captures: ${stats.captured ?? 0} across ${stats.cells ?? 0} cells (${stats.missingCaptures ?? 0} without one)`,
    `- findings: ${stats.findings ?? 0} (${stats.errors ?? 0} errors, ${stats.newErrors ?? 0} new; ${stats.warnings ?? 0} warnings)`,
    `- surfaces: ${stats.surfaces ?? 0}`,
    "",
    "Download the `qa-studio` artifact and open `pack.html`. It needs no server.",
  ].join("\n");
} catch (error) {
  summary = `## QA studio pack\n\nNo pack was written (${error instanceof Error ? error.message : String(error)}). Read the build step's log.`;
}

if (process.env.GITHUB_STEP_SUMMARY) {
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${summary}\n`);
} else {
  console.log(summary);
}
