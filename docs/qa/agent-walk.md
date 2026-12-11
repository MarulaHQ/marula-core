# Agent walk — read the pack, write a verdict

A person or an agent with screenshot review can run this after
`node e2e/qa-studio/build.mjs`. The walk is short on purpose: the pack already
holds the measurements, and the walk records the judgments those measurements
cannot make.

## Before you start

- The pack is `pack.html` in the evidence directory, with `pack.json` and a
  generated `walk.md` beside it.
- Read `walk.md` first. It lists the warnings, the charters, and the cells with
  the most findings.
- If the pack was built with `--skip-capture`, most cells have no image. Say
  that in the verdict instead of judging from a placeholder.

## The walk

1. Open `pack.html`. Read the warning block and the summary line before any
   screenshot: a missing capture, an unreadable record or a failed cell changes
   what the rest of the pack can prove.
2. Read the Collection panel. A collector exit of 1 is expected when the sweep
   found something new; the pack shows that finding. A collector that never
   started is different, and the warning says so.
3. Pick the charters that match the change under review. Run them in the
   gallery, using the filters and the compare grid. Work worst first.
4. For each finding you judge, read the selector and the measured amount, then
   the capture for the same cell. If the element is not in the capture, record
   it as a hole.
5. Record one line per cell you opened. Keep the cell id; it is the link back to
   the image and the finding.
6. Write `verdict.md` in the pack directory. Do not commit it: the directory is
   git-ignored evidence.

## Verdict format

```markdown
# QA verdict — <surface or change>

Verdict: pass | pass with notes | fail

## Charters

- 02-phone-primary-action: cells cell-today-owner-light-390x844,
  cell-today-owner-light-1440x900. The timer button is reachable at 390 and the
  touch-target warning is a 20px icon inside a 44px button, so not a defect.
  Decision: pass.
- 06-refusal-copy: cell-stock-technician-light-1440x900. The refusal names the
  commercial module but not who grants it. Decision: note.

## Holes

- cell-billing-technician-light-1440x900: no capture, the finding cannot be
  judged from the pack.

## Follow-ups

- `/stock` for technician: the refusal copy should name an owner or admin. The
  measured finding is role-missing-denial, not a layout one.
```

Keep it under a page. The verdict is evidence for a review, not a merge gate,
and it does not replace the gate run.

## Guardrails

- Do not claim a cell you did not open, and do not read a finding as fixed
  because its capture looks fine at another width.
- Do not file an issue from the pack alone. Reproduce the surface on a stack
  first; the pack records what was measured, not why it happens.
- If you review images with a model, send at most 30 captures in one request and
  prefer batches of 8. Larger batches are rejected by the provider and the
  review stops mid-verdict.
