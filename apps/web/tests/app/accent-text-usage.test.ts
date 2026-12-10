/**
 * Accent-token guard (issue 299). `--m-accent` is a FILL — the gold tint behind
 * an active chip, selected row, or pressed filter. It is 1.1:1 as text on the
 * light canvas and near-invisible in dark. Text that wants the gold voice uses
 * `--m-accent-text` (deep amber light / gold dark, both AA).
 *
 * The reported bug was one `color: "var(--m-accent)"` link in the workbench.
 * The same misuse existed across the app, so this scans the source for the
 * text-side forms and fails on the fill token. Fills (`background`, `border`,
 * `boxShadow`, `accentColor`) are untouched and still use `--m-accent`.
 */
import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// Resolve from this file, not the working directory: a root-level Vitest
// invocation and `pnpm --filter @marula-core/web test` must scan the same tree.
const HERE = dirname(fileURLToPath(import.meta.url));
const WEB = resolve(HERE, "../..");
const REPO = resolve(WEB, "../..");
const ROOTS = [join(WEB, "app"), join(WEB, "components"), join(REPO, "packages/ui/src")]

/** Text-side uses of the fill token. Each pattern names why it is text. */
const BANNED: { reason: string; re: RegExp }[] = [
  { reason: "style object color", re: /color:\s*"var\(--m-accent\)"/ },
  {
    reason: "conditional color",
    // Stop at a comma so a colour followed by `background: var(--m-accent)`
    // is not mistaken for a text colour.
    re: /color:\s*[^\n;,{}]*\?[^\n;,{}]*"var\(--m-accent\)"/,
  },
  { reason: "stylesheet color", re: /(^|[^-\w])color:\s*var\(--m-accent\);/ },
  { reason: "tailwind text utility", re: /\btext-\[var\(--m-accent\)\]/ },
  { reason: "underline colour", re: /text-decoration-color:\s*var\(--m-accent\);/ },
];

function sourceFiles(dir: string): string[] {
  const out: string[] = [];
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) {
      out.push(...sourceFiles(path));
    } else if (/\.(tsx?|css)$/.test(name)) {
      out.push(path);
    }
  }
  return out;
}

describe("accent text uses --m-accent-text, never the fill token", () => {
  it("finds no fill-token text colours", () => {
    const violations: string[] = [];
    for (const root of ROOTS) {
      for (const file of sourceFiles(root)) {
        const text = readFileSync(file, "utf8");
        text.split("\n").forEach((line, index) => {
          for (const { reason, re } of BANNED) {
            if (re.test(line)) {
              violations.push(`${relative(REPO, file)}:${index + 1} — ${reason}`);
            }
          }
        });
      }
    }
    expect(violations).toEqual([]);
  });
});
