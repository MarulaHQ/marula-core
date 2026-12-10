# QA studio

One page for a fast manual review: the same surface across roles, widths and
themes, with the collectors' findings beside the capture.

The collectors already judge a run. This directory does not add a check. It
runs them, takes the screenshots they do not take, and joins both into one
static page.

## Produce a pack

A seeded stack and a built web bundle are the prerequisites. Boot them once:

```
scripts/e2e-stack.sh up
pnpm e2e:build-web
```

Then this is the one studio command, and it produces the whole pack:

```
node e2e/qa-studio/build.mjs
```

`build.mjs` runs the account matrix, then the breadth sweep, with
`E2E_EVIDENCE_DIR` pointed at the pack directory. It then runs the capture pass
and writes:

```
<evidence>/
  pack.html                 the page to open
  pack.json                 the same model, for a script
  walk.md                   warnings, charters, the worst cells, the verdict format
  collect.json              what ran and what it exited
  captures.json             the screenshot manifest
  captures/<surface>/<role>-<theme>-<width>.png
  quality/                  the collector records, unchanged
```

`<evidence>` defaults to the lane's evidence directory
(`E2E_EVIDENCE_DIR`, else `design/qa-<branch>`). Pack output inside the
repository is refused anywhere except `design/` and `.kilo/`: a pack is
evidence and is never committed.

The command does not start the stack. It does start the web bundle when none is
answering: it runs the standalone build `pnpm e2e:build-web` produces, waits for
it, and stops it when the pack is written. If that build is missing, it prints
the commands it needs and exits. It does not replace `pnpm e2e`.

## What it reads, and what it never re-measures

| Input | Written by | Used for |
|---|---|---|
| `quality/<surface>-<theme>.json` | `pnpm e2e:quality` (breadth sweep) | the layout and runtime findings per viewport, plus the accessibility results |
| `quality/roles-<actor>.json` | `pnpm e2e:roles` (account matrix) | route, denial, data-leak and rail findings, per role |
| `quality/affordance-parity.json` | `pnpm e2e:roles` (affordance probe) | control-versus-permission leaks |
| `captures.json` | `capture.mjs` (this directory) | the screenshot for a cell |

A finding keeps the check, severity, selector, message and detail the collector
wrote, plus whether `e2e/quality/baseline.json` already carries it (owner and
expiry). Nothing about a page is measured twice.

The capture pass logs in as the seeded demo accounts the collectors use, pins
the refresh token so a hard-load matrix does not arm the auth gate, seeds the
theme and suppresses first-visit tours. It writes a screenshot whatever the
page did; a capture that landed on the login page is flagged in the pack instead
of being presented as the surface.

## The matrix

Defaults:

| Axis | Default | Widen with |
|---|---|---|
| Surfaces | the critical static surfaces (23) | `--surfaces all`, or ids/paths |
| Roles | `owner`, `technician`, and the portal seat | `--roles owner,admin,dispatcher,technician,portal` |
| Widths | `1440x900`, `390x844` | `--widths 1440x900,1280x800,1024x768,768x1024,640x420,390x844` |
| Themes | `light`, `dark` | `--themes light,dark` |

Only seeded demo accounts can be captured. The account matrix mints the other
four presets with a per-run email, so their findings appear in the pack without
a screenshot beside them. Dynamic routes need a record id the pack cannot
invent; they appear with findings and a stated skip unless `--resolved` supplies
a concrete path per surface id.

## The page

- Filters narrow the gallery by surface, role, width, theme and severity, with
  a free-text search over paths, selectors and messages.
- Choosing a surface opens the compare grid: roles down, widths across, light
  and dark side by side, each thumbnail a link to the cell.
- Every finding shows the surface and selector, and the amount the collector
  measured, links back to its cell, and links to the capture when one exists.
- A cell with no capture says so, and repeats the capture failure when there was
  one.
- The JSON is inlined and the images are relative, so `open pack.html` works
  with no server and no install. The compare grid is the only part that needs
  JavaScript; the gallery and the findings are plain HTML.

## Other modes

```
node e2e/qa-studio/build.mjs --dry-run                       # paths and the command plan
node e2e/qa-studio/build.mjs --skip-capture                  # findings only
node e2e/qa-studio/build.mjs --skip-collect --skip-capture   # re-render an existing run
node e2e/qa-studio/build.mjs --fixture <dir>                 # pack a fixture evidence dir
node e2e/qa-studio/capture.mjs --dry-run                     # the capture matrix only
```

A collector that exits non-zero does not stop the build: the sweep fails on a
new finding, and that finding is what the pack exists to show. The Collection
panel records the exit.

## Charters and the walk

The scripts cannot judge whether a page showed the right content to the right
role. Those calls live in [`docs/qa/charters/`](../../docs/qa/charters/), and
[`docs/qa/agent-walk.md`](../../docs/qa/agent-walk.md) is the procedure for
reading a pack and writing `verdict.md` beside it.

## Tests

The builder is testable with no stack, no browser and no capture:

```
node --test e2e/qa-studio/test/build.test.mjs
```

`fixtures/evidence/` is JSON only. The test copies it to a temp directory,
creates the capture files the manifest names, and asserts the generated HTML
carries the filters, the findings with their measured amounts, the cell anchors
and the relative image links. It also runs the CLI against that fixture and
proves the repository-location refusal.
