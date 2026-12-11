# QA charters

The scripts measure mechanics: overflow, clipping, tap size, console errors,
5xx responses, axe criticals, role access, affordance parity. They cannot
judge whether the page showed the right thing to the right person, or whether a
clipped label was deliberate.

A charter is a short session for one of those calls. Every charter names the
surfaces, the steps, and what to write down, so two people running it produce
comparable notes.

## The studio

One command produces the review pack:

```
scripts/e2e-stack.sh up
pnpm e2e:build-web
node e2e/qa-studio/build.mjs
```

It runs the account matrix and the breadth sweep, takes screenshots for the
selected matrix, and writes `pack.html`, `pack.json` and `walk.md` into the
lane's evidence directory. Open `pack.html`; it needs no server. The pack reads
the collectors' records, so the findings are the ones the suite already judged.
Nothing in the pack is committed.

The capture default is the critical static surfaces, `owner` and `technician`
plus the portal seat, at 1440 and 390, light and dark. `--surfaces all`,
`--roles owner,admin,dispatcher,technician,portal` and `--widths` widen it.
Only seeded demo accounts can be captured; the account matrix still reports
findings for the four presets it mints.

## Charters

| Charter | Judgment |
|---|---|
| [`charters/01-role-content.md`](charters/01-role-content.md) | Does each role see the right amount of data, not merely a rendered page? |
| [`charters/02-phone-primary-action.md`](charters/02-phone-primary-action.md) | Is the one action a technician does here still reachable at 390px? |
| [`charters/03-dark-hierarchy.md`](charters/03-dark-hierarchy.md) | Does dark mode keep the reading order, not just the tokens? |
| [`charters/04-finding-or-deliberate.md`](charters/04-finding-or-deliberate.md) | Is a reported finding a defect or a deliberate layout? |
| [`charters/05-content-extremes.md`](charters/05-content-extremes.md) | Do long values and empty lists still hold the layout? |
| [`charters/06-refusal-copy.md`](charters/06-refusal-copy.md) | Does a refusal name the limit and the next step? |

## The walk

[`agent-walk.md`](agent-walk.md) is the procedure for reading a pack and
writing a verdict. The studio generates `walk.md` beside the pack: it lists the
charters and the cells with the most findings, so the walk starts from the
worst evidence instead of the first screenshot.

A verdict is evidence for a review, not a merge gate. File an issue only after
reproducing the surface; the pack says what was seen, not why it happened.
