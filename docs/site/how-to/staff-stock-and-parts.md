---
description: "Stock lives at Stock (/stock). The board reads the same on-hand rows the low-stock alerts use, so the numbers you see here are the numbers automations act on."
---

# How to run stock and use parts

> **Audience:** both — technicians receive and consume parts at the job.
> Admins own the item list and the reorder thresholds.

Stock lives at **Stock** (`/stock`). The board reads the same on-hand rows
the low-stock alerts use, so the numbers you see here are the numbers
automations act on. The configuration-item ledger at `/inventory` is a
different surface: it tracks identity and merge state, not quantities.

## Prerequisites

- A signed-in session with commercial view permission. Cost fields need
  `financial:read`. Without it, the cost columns render as `—` and every
  other column still works.
- At least one location. Stock must land somewhere before it can be
  received.

## 1. Create the items you track

Open **Stock → New item**. Name is the only required field. Two tracking
kinds exist:

- **Consumable** — counted in bulk (a box of RJ45 ends, a spool of cable).
- **Serialized** — one row per physical unit, so every movement names the
  unit it moved.

Set the unit (each, box, or meter) once and keep it consistent. Quantities
are stored in thousandths of that unit, and every ledger row reports the
same unit. A catalog link is optional and only supplies pricing context.

Each item can also carry an optional per-unit weight. The organisation weight
unit is set at **Settings → General → Weight unit** and accepts grams (`g`),
kilograms (`kg`) or pounds (`lb`); it defaults to grams. Enter and read weights
in that unit. Marula stores the exact weight in nanograms, so switching the
unit changes the display and never changes a recorded weight. The stock board
and the item page show weight in the organisation unit. Editing another item
field leaves the stored weight alone; clear the weight field to remove it.

Tick **This is a tool** for anything checked out to a person rather than
consumed. Tool items are serialized by definition, and they appear on
**Stock → Tools**.

## 2. Receive stock

Press **Receive stock** on the board (or **Receive** on a row). Pick the
item, the destination location, the quantity, and optionally the unit
cost. The receipt posts one append-only ledger row immediately, and the
level at that location grows in the same commit.

For a serialized item, type one serial number per line. Each line becomes
its own ledger row and its own unit — three lines receive three units.

When the cost currency differs from the org base currency, the receipt
locks the exchange rate onto the ledger row (ADR 0002). Later screens
convert for display. The locked rate never changes.

## 3. Parts and shipping on a ticket

Open a ticket and press **Parts & shipping** in the header action row. The
panel completes the physical side of the job without a trip to `/stock`:

- **Use** consumes parts on site. Search the item by name, SKU, or part
  number, or scan its label. Then pick the source location and the
  quantity. The dialog shows what is on hand at that location before you
  submit, and it refuses a quantity larger than the shelf holds. It charges
  the part to the ticket by default. Clear **Charge this part to the ticket**
  to record the use as not billable.
- **Ship out** sends goods to the ticket's client. Carrier and tracking
  reference are optional. The receipt that follows carries a **Print
  label** button for the shipped item, or for its serial unit.
- **Receive** returns unused or replaced parts to stock. The movement is
  anchored to the ticket, so a return shows on the ticket's timeline.

One submit writes the ledger row, anchors the movement to the ticket, and
the movement appears on the activity timeline under the **Parts** filter
chip. A billable **Use** also adds the part to the ticket's costs in the same
commit (below). **Ship out** and **Receive** move stock without posting a
cost.

### What a use costs the job

Receive an item with a unit cost before recording a billable use: an item
whose receipts carry no cost refuses the billable use with a conflict and
moves nothing. `billable: false` is the API option for moving stock without a
charge.

A billable **Use** against a ticket writes one cost line in the same
transaction as the ledger row, priced from the item's last unit cost, and it
reaches the invoice run like any other parts cost. The dialog charges the part
by default. Clear **Charge this part to the ticket** to record the use as not
billable. A not billable use moves the shelf and writes no line, so the job's
costs stay where they were. API clients can send `billable: false` for the same
result.

Any recorded consumption can be reversed once. The action appears on the
stock item ledger, the stock board's last-movement notice, the ticket parts
timeline and the project money tab. It asks for a reason, which is stored on
the reversal movement and in the audit trail. The reversal puts the quantity
back on the shelf and adds a negative line, so the job's or project's cost
total returns to where it was. A zero-rated use restores the shelf and writes
no cost line. A serialized unit is reversible only while it is still out on
that consumption; if it has since been received or moved, the action is
unavailable and the API rejects the reversal. A use that is already invoiced
cannot be reversed. The row says so and points to a credit note as the
correction. A use already corrected by a physical credit, including before
invoicing, is not reversible either; its credit is the correction.

## 4. Dispatch stock to a ticket or a project from the stockroom

Open **Stock**. Scan a part or unit into the scan bar and the movement
dialog opens with that item staged. You can also press **Dispatch to
ticket** in the header, or **Use** on a row.

Pick the ticket from the picker, choose the source location, and record.
The ledger row carries the ticket anchor, and that ticket's timeline gains
the entry. The ticket itself never opens.

To charge the use directly to a project instead, leave the ticket picker
empty and choose the project under **Charge to project**. The dialog sends
one parent id, never both: choosing a project clears the ticket, and
choosing a ticket clears the project. The project list is the same list
your role can see on the projects screen. The ledger row carries the
project anchor, and the item's ledger shows a project link beside it.

A billable direct project use is priced the same way as a ticket use: the
item must have a stocked cost, and the cost line is written on the project,
not on a ticket. It appears in the project's material costs and counts
toward the project's spend alongside purchase bills. It invoices only under
the project's linked contract. A project with no linked contract keeps the
cost in the rollup, and the candidate list still shows the row with its
project link; billing refuses it until a contract is linked. Clear
**Charge this part to the project** to make the draw zero-rated, or use
`billable: false` in the API. A direct draw reverses once from the project
money tab or through the stock reversal API. A zero-rated direct draw writes
no cost line, so it does not appear in the project money tab and reverses from
the stock item ledger or the API. An already invoiced draw is corrected with a
credit note.

When a credit note corrects a stock use, mark the line as physical and name
what happened to the unit. Back to sale stock restocks it at the location you
pick. Back to the rental pool commissions it out of sale stock; answer whether
the unit stores data and supply a wipe reference when it does. Pool,
refurbishment and used for parts need a serialized unit; choosing any of them
for consumable stock is refused. Refurbishment and used for parts record the
hold or parts state without adding sale stock. To e-waste opens a custody
intake with its own line. Mark whether the unit contains data; selecting the
destruction requirement makes the line stay pending until that work is
completed, and without it disposal is not blocked. A service credit carries no
disposition and moves no stock. Each stock use can be corrected once:
replaying the request changes nothing, and a second physical credit for the
same use is refused. A unit restocked to sale stock can be used again and
corrected against its new charge.

## 5. Move, adjust, or return stock

Every other physical action runs through the same movement dialog:

- **Transfer** shrinks one location and grows another. A serialized
  transfer moves one unit and picks that unit explicitly.
- **Adjust** records a signed correction (`−2` after a stocktake found
  two missing). Adjustments are refused for serialized items — move the
  unit instead, so its history stays physical.
- **Ship out** sends stock to a client or a job site, with an optional
  carrier and tracking number. The tracking number is what the receiving
  side of a purchase order can be deeplinked to.
- **Receive** brings stock back in: a client return, a restock after a
  job, or a delivery that arrived outside a purchase order. Add the ticket
  when the return belongs to a job, so the ticket timeline carries it.

## 6. Set low-stock thresholds

Open an item and find its **Quantities** table. Press **Thresholds** on a
location row and set the minimum and reorder point. The row's low tag, the
banner on the stock board, and the `stock.level_low` automation trigger all
read those numbers. Clearing a field removes the threshold.

Low stock notifies the people who work from the location. When a movement
is tied to a ticket, the alert carries the ticket so ticket-scoped
automation rules can fire.

## 7. Manage locations

**Stock → Locations** holds every place stock sits, from a warehouse down
to a van shelf. Van and truck locations can be assigned to a person. A
location can nest inside another (a shelf inside a warehouse), so roll-ups
stay readable. Archiving a location hides it from
pick lists while its ledger history remains.

## 8. Client e-waste weights

**Stock → E-waste** records client consignments and their dispositions in the
organisation weight unit. Every intake line and disposition holds an exact
nanogram value, and an intake closes only when the full recorded weight has a
disposition. Weight fields and balance totals follow the same unit setting as
stock and purchasing.
