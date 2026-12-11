# Charter 2 — the primary action survives the phone width

Session: 15 minutes, one role, one stack.

Surfaces: `/today`, `/tickets`, `/stock`, `/approvals`.

1. Filter Surface to one of the four, then compare `1440x900` and `390x844`
   for `owner` in the compare grid.
2. Name the one action a technician does on this surface: start the timer,
   create a ticket, receive stock, approve time.
3. On the 390 capture, answer three questions. Is the action visible without
   opening a menu? Is any control smaller than 24px? Is any label clipped
   without an ellipsis?

The sweep's `touch-target-small`, `element-past-viewport` and `clipped-text`
findings are clues, not the verdict: a 20px icon inside a 44px button is fine,
and a clipped label can be deliberate. Judge the capture.

Write down: surface, the action, the width, reachable yes or no, and the cell id
you looked at.
