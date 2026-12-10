# Visual regression baselines

Sixteen states, each captured in light and dark, compared pixel for pixel
against committed PNGs. A failed comparison means the product renders
differently from the committed image, and the HTML report shows the expected,
actual and diff images side by side.

The suite lives apart from the flow suite on purpose. It has its own Playwright
config (`e2e/visual/playwright.config.ts`), its own output directory
(`e2e/test-results/visual`), and no retries, so a pixel diff is never mistaken
for a flake.

## Commands

```bash
pnpm e2e:visual:self-test   # no stack: proves the comparator (see below)
pnpm e2e:visual             # compare all 16 states x 2 themes
pnpm e2e:visual:update      # rewrite THIS platform's baselines
```

`e2e:visual` and `e2e:visual:update` need a seeded stack and a built web bundle:

```bash
./scripts/e2e-stack.sh up
pnpm e2e:build-web
pnpm e2e:visual
```

The config reads `e2e/.e2e-stack.env`, so the ports and API URL come from the
boot. Do not set them by hand.

## Platforms

Playwright writes a snapshot into a directory named for the platform. This
suite keeps that split in the path:

```
e2e/visual/__screenshots__/linux/light/shell-wide.png
e2e/visual/__screenshots__/linux/dark/shell-wide.png
e2e/visual/__screenshots__/darwin/light/shell-wide.png
```

A macOS run reads and writes only `darwin/`. It cannot rewrite the `linux/`
set. **Linux is the CI truth**: the `visual` job in
`.github/workflows/e2e.yml` runs on `ubuntu-24.04`, and that is the set a pull
request must keep green.

Producing the linux set without a linux machine: dispatch the E2E workflow with
the `visual_update` input. The job captures with `--update-snapshots` and
uploads `e2e/visual/__screenshots__/linux` as an artifact. Download it and
commit the files. Review the images before you do — an update is a product
decision, not a build step.

## Pixel budget

The global budget is `maxDiffPixels: 0` with `threshold: 0`. Any pixel outside
the exact colour match fails. A one-pixel shift of the shell moves thousands of
pixels. A one-pixel shift of a single glyph moves enough to fail.

A state may override the budget only by naming the reason in
`lib/states.ts` (`tolerance.reason`). No state does today. If anti-aliasing
requires a tolerance on one machine, fix the source of the variance first
(a missing font wait, a caret, a transition) and add the tolerance with the
measurement that justified it. Never raise the global budget.

## The comparator self-test

`pnpm e2e:visual:self-test` runs with no stack, no web server and no API. It
renders two committed pages: `self-test/fixture.html` and a clone that differs
by one pixel (`self-test/fixture-shifted.html`). The first must match its
committed baseline. The second must fail against that same baseline, and the
failure message must be the comparator's own pixel verdict. A comparator that
stopped comparing pixels fails the second test, which is the point: this lane
can be verified before a demo stack exists.

The fixture is solid fills and one 1px border, with no text, no gradients, no
radii and no shadows, so Chromium rasterizes it identically on macOS and Linux
and a single committed baseline serves both. The real state baselines are
platform-split. This one exception is deliberate and documented in
`self-test.config.ts`.

Write the fixture baseline with:

```bash
pnpm e2e:visual:self-test --update-snapshots
```

The shifted case skips itself during an update, so the clone can never become
the baseline.

## The sixteen states

Widths are CSS pixels. Every state is captured in both themes.

| id | Route | Viewport | What the state proves |
| --- | --- | --- | --- |
| `shell-wide` | `/clients` | 1440x900 | Shell at desktop width. Collapsed rail is 64px. |
| `shell-compact` | `/clients` | 700x900 | Compact rail state below 768px. Rail shrinks to 48px, tiles to 40px. |
| `shell-phone` | `/clients` | 390x844 | The same compact rail survives 390px. |
| `board-index-wide` | `/boards` | 1440x900 | Board index table with the seeded demo boards. |
| `board-index-narrow` | `/boards` | 700x900 | The same table at 700px, still a table with its columns. |
| `board-kanban-wide` | `/boards/{board}` | 1440x900 | Kanban columns and cards for the seeded service-desk board. |
| `workspace-wide` | `/tickets/{id}` | 1440x900 | Workbench v2: context panel persistent at 1440. |
| `workspace-compact` | `/tickets/{id}` | 700x900 | Workbench v2: context panel not persistent. The compact header offers it. |
| `workspace-classic-wide` | `/tickets/classic/{id}` | 1440x900 | Classic workspace: pane row above its collapse threshold. |
| `workspace-classic-stacked` | `/tickets/classic/{id}` | 820x900 | Panes stack from the measured box while the viewport is above the 767px breakpoint. |
| `settings-wide` | `/settings/general` | 1440x900 | Settings shell and General section at desktop width. |
| `settings-narrow` | `/settings/general` | 700x900 | The same form at 700px. |
| `table-below-768` | `/settings/ai` | 700x900 | Grant matrix keeps four columns, scrolls sideways, scroll container is a tab stop. |
| `dialog-cheatsheet` | `/tickets` | 1440x900 | Shortcut cheat-sheet dialog opened by the real `?` chord. |
| `money-wide` | `/billing` | 1440x900 | Money cluster: unbilled candidates and the invoice ledger. |
| `money-narrow` | `/billing` | 700x900 | The ledgers at 700px keep their amount columns. |

A state that reads a seeded row declares `requires`. The driver selects a
seeded row and creates one only when the collection is empty: a ticket for the
workspace states and the kanban, an invoice for the money states. The invoice
run is the one API that creates invoices, and it is unreachable on a seeded
stack because the ledger already has rows; running it there would bill every
unbilled contract and change the money baseline.

### Decisions checked as states, not widths

`workspace-classic-stacked` runs at 820px, above the `767px` CSS breakpoint.
The classic workspace collapses its panes from the box it measures
(`PanelLayout`, `collapseBelowPx: 768`), so a viewport-width rule cannot produce
this state. The assertion reads `data-collapsed="true"` from that box, and the
baseline records what the stacked panes look like.

`table-below-768` is the table decision in `docs/theme.md`: every column stays,
the surface scrolls sideways, and the scroll container is its own tab stop. The
test asserts all three: four column headers, `tabindex="0"` on the named
region, and a table inside it, instead of trusting the width to imply them.

## What makes the capture deterministic

- The viewport is set on the browser context, so media queries are evaluated at
  first layout.
- Playwright disables animations and hides the caret. The context asks for
  reduced motion as well.
- `document.fonts.ready` is awaited, then two animation frames and a 150ms
  quiet window after the state's readiness selector appears.
- The clock is pinned for the duration of each test, so a label cannot tick
  between capture and comparison.
- The rail is seeded collapsed and the user's saved surface preferences are
  reset through the API before navigation, so one state cannot inherit
  another's view, filters or columns.
- Tours are suppressed inside each browser context from the client-local
  completed list (`e2e/helpers/tours.ts`). The shared demo owner's
  `tours.disabled` setting is not written, so a capture leaves the account as
  it found it.
- One worker, no retries.

### Removed before capture

Volatile text is limited to what is seeded relative to the stack's boot time. The seed
writes dates as offsets from the moment `seed-demo` ran
(`crates/core-db/src/demo.rs`), so absolute dates change every day and
"9m ago" changes with the gap between boot and the test.

- `data-visual-hide="time"` — hidden with `visibility: hidden`: every `<time>`
  element and every leaf whose whole text is a date or a clock time in any shape
  the kit draws ("3d ago", "Thursday, December 8", "18 Oct 2026, 14:33",
  "09:00"). The box and its intrinsic width stay, so grid placement and column
  widths do not move, and no glyph pixel reaches the comparison. This does not
  remove text-width variance by itself; it is safe here because each time
  element sits in a fixed grid track or at the end of a row, where its own
  width moves nothing else.
- `data-visual-hide="volatile"` — removed with `display: none`: SLA and
  countdown labels, whose value the server recomputes from the clock on every
  request. Here the width rule does matter ("2h 05m left" and "1h 58m left" are
  different widths, and the pill sits beside a status badge), so the element is
  taken out of layout rather than made invisible. An element inside a button,
  link or menu item is never marked: a control's label is content even when it
  reads like a countdown.

Everything else is compared: names, statuses, amounts, column widths, rail
width, pane direction.

## Adding a state

1. Add an entry to `VISUAL_STATES` in `e2e/visual/lib/states.ts` with a
   readiness selector that only exists once real content has rendered.
2. Add an `assert` when the state exists to prove a layout decision. The
   assertion message should name the decision.
3. Add the row to the table above.
4. Capture on linux through the workflow, and on macOS locally.
5. Review the PNGs and commit both platform sets.

Keep the list between 10 and 25 states. Past that, split the suite by surface
area rather than letting one run grow without a bound.

## When a comparison fails

Open `e2e/test-results/visual-report/index.html`. It shows the expected image,
the actual image and a diff image. The diff marks changed pixels in red.

- A real product change: run `pnpm e2e:visual:update`, review the changed PNGs
  like code, and commit them with the change that caused them.
- A nondeterministic render: the diff will show a time label, a countdown, a
  caret or a region that had not loaded. Fix the wait or mask. Do not update
  the baseline to absorb it.

## CI

The `visual` job in `.github/workflows/e2e.yml` runs on the daily schedule, on
a manual dispatch, and on a pull request labelled `run-e2e-visual`. It runs the
comparator self-test first, then boots its own stack, builds the web bundle,
and compares. Failure artifacts include the three screenshot variants and the
HTML report. `visual_update` on a dispatch captures the linux set instead and
uploads it.
