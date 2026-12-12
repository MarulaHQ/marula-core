#!/usr/bin/env node
// Measurement gate for performance pull requests.
//
// Purpose: a `perf` pull request has to say what it changed, in numbers, with
// the command that produced them. The release-note check already makes an
// author declare a version bump; this makes a performance claim declare its
// before and after, at the moment the author still remembers the run.
//
// Non-purpose: it does not judge whether a delta is plausible. A regex that
// guesses at arithmetic will be wrong more often than a reviewer, and the
// nightly already owns the long-run trend. This checks presence and shape.
//
// Usage
//   node scripts/check-measurement.mjs                 # the pull_request event
//   node scripts/check-measurement.mjs --body-file b.md --labels perf,docs
//   node scripts/check-measurement.mjs --self-test
//
// Exit codes: 0 pass or not a perf PR, 1 a perf PR with no usable row,
// 2 the event payload is missing or unreadable.
import { readFileSync, existsSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const PERF_LABEL = "perf";
export const SECTION = "## Measurement";

/** A cell that carries no number: empty, an angle-bracket placeholder, a
 *  TODO marker, or a dash standing in for "unknown". */
const PLACEHOLDER = /^(?:<.*>|tbd|todo|n\/a|-{1,3}|—|_+)?$/i;

/** A before or after value must contain at least one digit. Units are fine
 *  ("412 KB"), and the check never tries to interpret the number. */
const HAS_DIGIT = /\d/;

/** The text between the `## Measurement` heading and the next `##` heading,
 *  or null when the heading is absent. */
export function sectionBody(body) {
  const lines = (body ?? "").split("\n");
  const start = lines.findIndex((line) => line.trim().toLowerCase() === SECTION.toLowerCase());
  if (start === -1) return null;
  const rest = lines.slice(start + 1);
  const end = rest.findIndex((line) => /^[ \t]{0,3}##[ \t]/.test(line));
  return (end === -1 ? rest : rest.slice(0, end)).join("\n");
}

/** Rows that carry a real before, after and command. A row is one table line
 *  with at least five cells: metric, before, after, change and command.
 *  Header and separator rows are skipped. */
export function measurementRows(body) {
  const section = sectionBody(body);
  if (section === null) return [];
  const rows = [];
  for (const line of section.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed.startsWith("|")) continue;
    const cells = trimmed
      .replace(/^\|/, "")
      .replace(/\|$/, "")
      .split("|")
      .map((cell) => cell.trim());
    if (cells.length < 5) continue;
    if (cells.every((cell) => /^:?-{2,}:?$/.test(cell) || cell === "")) continue;
    if (/^metric$/i.test(cells[0])) continue;
    const before = cells[1] ?? "";
    const after = cells[2] ?? "";
    const command = cells.slice(4).join(" | ").trim();
    if (!HAS_DIGIT.test(before) || !HAS_DIGIT.test(after)) continue;
    if (PLACEHOLDER.test(command)) continue;
    rows.push({
      metric: cells[0],
      before,
      after,
      change: cells[3] ?? "",
      command,
    });
  }
  return rows;
}

export function hasFixture(body) {
  return /^[ \t]*Fixture:[ \t]*\S/im.test(body ?? "");
}

export function hasHost(body) {
  return /^[ \t]*Host:[ \t]*\S/im.test(body ?? "");
}

/** The verdict for one pull request. `skip` is the common case: only a
 *  labelled PR pays for this. */
export function evaluate({ body, labels }) {
  const labelled = (labels ?? []).includes(PERF_LABEL);
  if (!labelled) {
    return { status: "skip", reason: `no ${PERF_LABEL} label` };
  }
  const rows = measurementRows(body);
  if (rows.length === 0) {
    return {
      status: "fail",
      reason:
        `a ${PERF_LABEL} pull request needs a ${SECTION} section with at least ` +
        "one row that has a numeric before, a numeric after and a command",
    };
  }
  const warnings = [];
  if (!hasFixture(body)) warnings.push("no Fixture: line naming what was measured");
  if (!hasHost(body)) warnings.push("no Host: line naming the machine and build");
  return { status: "pass", rows, warnings };
}

function selfTest() {
  const assert = (condition, message) => {
    if (!condition) {
      console.error(`self-test failed: ${message}`);
      process.exit(1);
    }
  };

  const good = [
    "## What this changes",
    "",
    "## Measurement",
    "",
    "Fixture: perf-harness seed --tickets 50000 --clients 1000 --users 25",
    "Host: Apple M3, release build, 5 warmups and 40 runs",
    "",
    "| Metric | Before | After | Change | Command |",
    "|---|---|---|---|---|",
    "| bytes, ticket list | 412 KB | 61 KB | -85% | curl -w '%{size_download}' |",
    "",
    "<details><summary>Raw</summary>",
    "",
    "</details>",
    "",
    "## Checklist",
  ].join("\n");

  const placeholderOnly = [
    "## Measurement",
    "",
    "| Metric | Before | After | Change | Command |",
    "|---|---|---|---|---|",
    "| bytes | <before> | <after> | | |",
  ].join("\n");

  const missing = "## What this changes\n\nNo numbers here.\n";

  assert(evaluate({ body: missing, labels: [] }).status === "skip", "an unlabelled PR is skipped");
  assert(evaluate({ body: missing, labels: [PERF_LABEL] }).status === "fail", "a labelled PR with no section fails");
  assert(
    evaluate({ body: placeholderOnly, labels: [PERF_LABEL] }).status === "fail",
    "a placeholder-only table fails",
  );

  const pass = evaluate({ body: good, labels: [PERF_LABEL] });
  assert(pass.status === "pass", "a real row passes");
  assert(pass.rows.length === 1, "the row is found");
  assert(pass.rows[0].before === "412 KB" && pass.rows[0].after === "61 KB", "the cells are read");
  assert(pass.warnings.length === 0, "fixture and host are present");

  const noFixture = evaluate({
    body: "## Measurement\n\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| x | 1 | 2 | | curl |\n",
    labels: [PERF_LABEL],
  });
  assert(noFixture.status === "pass", "a row without a fixture still passes");
  assert(noFixture.warnings.length === 2, "but both warnings are reported");

  // The section must not swallow the rest of the body: a row in another
  // section is not a measurement.
  const elsewhere = evaluate({
    body: "## Other\n\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| x | 1 | 2 | | curl |\n\n## Measurement\n\n",
    labels: [PERF_LABEL],
  });
  assert(elsewhere.status === "fail", "a table outside the section does not count");

  const pending = evaluate({
    body: "## Measurement\n\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| latency | pending | pending | | curl |\n",
    labels: [PERF_LABEL],
  });
  assert(pending.status === "fail", "words in both cells do not pass");

  const noCommand = evaluate({
    body: "## Measurement\n\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| latency | 10 ms | 8 ms | -20% | |\n",
    labels: [PERF_LABEL],
  });
  assert(noCommand.status === "fail", "a row with no command fails");

  const noChange = evaluate({
    body: "## Measurement\n\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| latency | 10 ms | 8 ms | | curl |\n",
    labels: [PERF_LABEL],
  });
  assert(noChange.status === "pass", "the change column stays optional content");

  const emptyMarkers = evaluate({
    body: "## Measurement\n\nFixture:\nHost:\n\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| x | 1 | 2 | | curl |\n",
    labels: [PERF_LABEL],
  });
  assert(emptyMarkers.status === "pass", "an empty marker still passes the row");
  assert(emptyMarkers.warnings.length === 2, "but an empty marker is not a fixture");

  const indentedHeading = evaluate({
    body: "## Measurement\n\n ## Other\n| Metric | Before | After | Change | Command |\n|---|---|---|---|---|\n| x | 1 | 2 | | curl |\n",
    labels: [PERF_LABEL],
  });
  assert(indentedHeading.status === "fail", "an indented heading ends the section");

  assert(sectionBody(good) !== null, "the section is located");
  assert(measurementRows(good).length === 1, "one row parses");
  assert(hasFixture(good) && hasHost(good), "fixture and host parse");

  console.log(
    "measurement: self-test passed (skip, missing, placeholder, row, warnings, section boundary)",
  );
}

function readEvent() {
  const eventPath = process.env.GITHUB_EVENT_PATH;
  if (!eventPath || !existsSync(eventPath)) {
    console.error("measurement: GITHUB_EVENT_PATH is not set; run with --self-test or --body-file");
    process.exit(2);
  }
  let event;
  try {
    event = JSON.parse(readFileSync(eventPath, "utf8"));
  } catch (error) {
    console.error(`measurement: cannot read the event payload (${error.message})`);
    process.exit(2);
  }
  const pull = event.pull_request ?? {};
  return {
    body: pull.body ?? "",
    labels: (pull.labels ?? []).map((label) => label.name),
  };
}

const invokedDirectly =
  process.argv[1] !== undefined &&
  resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (invokedDirectly) {
  const args = process.argv.slice(2);
  if (args.includes("--self-test")) {
    selfTest();
  } else {
    let input;
    const bodyIndex = args.indexOf("--body-file");
    if (bodyIndex !== -1) {
      const path = args[bodyIndex + 1];
      if (path === undefined) {
        console.error("measurement: --body-file needs a path");
        process.exit(2);
      }
      const labelIndex = args.indexOf("--labels");
      const labels =
        labelIndex === -1
          ? []
          : (args[labelIndex + 1] ?? "")
              .split(",")
              .map((label) => label.trim())
              .filter(Boolean);
      input = { body: readFileSync(path, "utf8"), labels };
    } else {
      input = readEvent();
    }

    const verdict = evaluate(input);
    if (verdict.status === "fail") {
      console.error(`measurement: ${verdict.reason}`);
      process.exit(1);
    }
    for (const warning of verdict.warnings ?? []) {
      console.warn(`measurement: warning: ${warning}`);
    }
    if (verdict.status === "skip") {
      console.log(`measurement: ${verdict.reason}; nothing to check`);
    } else {
      console.log(`measurement: ${verdict.rows.length} measured row(s) reported`);
    }
  }
}
