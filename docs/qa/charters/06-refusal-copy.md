# Charter 6 — a refusal tells the person what to do next

Session: 15 minutes, one seeded stack.

Surfaces: the routes the account matrix marks denied for a role. Start with
`/stock`, `/purchasing` and `/settings/export` as `technician`.

1. Filter Role to `technician`, then open each refusal cell.
2. Read the copy as the technician would. Does it name the limit (this role
   cannot read stock), and does it name who or what can grant access?
3. Compare the same route as `owner`. The owner should see the tool, not a
   refusal. If the owner also sees a refusal, note it: the check may be reading
   a feature flag rather than a permission.

Write down: route, role, what the copy says in one line, and whether the next
step is clear. A refusal that only says "not available" is a finding for this
charter even when the matrix called the access correct.
