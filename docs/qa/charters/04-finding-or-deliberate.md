# Charter 4 — a finding is a defect or a deliberate layout

Session: 20 minutes, no stack needed beyond the pack.

1. In `pack.html`, filter Severity to Errors and sort by eye: take a finding
   marked `new` (not in `e2e/quality/baseline.json`).
2. Read the finding's selector and measured amount. Open the capture for its
   cell and find that element.
3. Decide one of three outcomes.
   - **Defect**: the measured amount describes something a person would hit.
   - **Deliberate**: the element is off-screen, clipped or small on purpose.
     Name the mechanism that should record it: a baseline entry with an owner
     and expiry, or `data-quality-ignore` on the component with the reason.
   - **Cannot judge**: the capture does not show the element. Say so; a finding
     without a capture is a hole, not a pass.

Write down: finding id, decision, one sentence of reason, and the next action.
Do not change code during the session. The output is a decision a later change
can act on.
