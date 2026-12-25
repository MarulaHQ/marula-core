---
description: "Purchasing lives at Purchasing (/purchasing). A purchase order is the paper trail from \"we need this\" to \"it is on the shelf and the bill is posted\"…"
---

# How to buy: vendors, purchase orders, receiving, bills

> **Audience:** both — office staff raise and receive orders; admins own
> vendor records and portal links.

Purchasing lives at **Purchasing** (`/purchasing`). A purchase order is the
paper trail from "we need this" to "it is on the shelf and the bill is
posted": vendor, lines, a receipt into stock, and the bill that lands the
cost in the project rollup.

## Prerequisites

- Vendors exist (**Purchasing → Vendors**), because every order names one.
- At least one stock location, because receiving must post the goods
  somewhere.

## 1. Set up vendors

Press **New vendor** on the Vendors page. Beyond the contact block, two
fields matter to the order flow:

- **Default currency** — new orders to this vendor start in it.
- **Portal links** — the vendor's order portal and any tracking pages. The
  links feed the one-click buttons on an order, so the jump to the vendor's
  site is one press and not a search.

Add contacts as a list: name, role, email, phone, and one primary contact.
Saving replaces the list in one write, so edit freely.

## 2. Raise a purchase order

On **Purchasing**, press **New order**. Pick the vendor, confirm the
currency, and add lines. A line carries a description, a quantity at milli
precision, and a unit cost in minor units. Link a line to a stock item when
the goods will be received into stock — that link is what lets the receipt
post ledger movements instead of a loose cost record.

Order weights follow the organisation weight unit from **Settings → General →
Weight unit**. Choose **Order weight unit** on the order to override it for
that order alone. The order page can change or clear the override only while the order is still
a draft; it locks once the order leaves draft.
Each line can carry an optional per-unit weight, entered in the effective
order unit and shown beside every weight field. The weight is stored exactly
in nanograms, so a value entered in pounds and a value entered in kilograms
compare equal when they describe the same mass.

Link a project when the spend belongs to one. You can send the order once
the lines are right: **Send order** moves it from draft to ordered, and the
lines become read-only from then on.

## 3. Receive against the order

Open the order and press **Receive goods**. The dialog asks which stock location received the goods, and how much of
each line arrived. Partial
receipts are normal: enter what actually showed up, and the line records
`partial` until the rest arrives.

For a serialized stock line, type one serial per unit. Each serial becomes
its own ledger row and its own tracked unit, so the order and the shelf
agree unit for unit.

Add the carrier and tracking number while the box is still open. The
tracking number is the value the deeplink panel uses, and it is what the
client-side "where is my order" question resolves to later.

If more arrived than was ordered, the receipt is refused with the line
named. Tick **Allow over-receipt** to acknowledge the overage explicitly;
the line records `over` instead of silently inflating the order.

The dialog also takes scans. Scan a unit's label and its line stages one
unit, or scan a bin code and the put-away location follows. The receipt
waits for you to confirm, so a scan never posts on its own.

A recorded receipt keeps a short strip on the order. Every received stock
line gets a **Dispatch** button. That opens the movement dialog with the
item staged and the ticket picker ready, so goods that arrived for a
specific job reach that ticket in the same sitting.

Each receipt line snapshots the line's weight, or its stock item's weight when
the line carries none, and the order's effective weight unit at receipt time.
The receipt history shows that snapshot in the unit it was received with.
Later edits to the stock item or order unit do not rewrite what the receipt
weighed.

## 4. Close or cancel an order

- **Close** an order once its receipts are done. Closing with quantity
  still outstanding records a short close, so the gap is a fact on the
  order rather than a missing receipt.
- **Cancel** works while nothing has arrived. After goods arrive, cancel is
  refused — return or adjust the stock instead, so the ledger keeps the
  truth.

## 5. Bills and project costs

The order's **Bill** card records the vendor's invoice: amount, number,
currency. Amounts default to the received total. **Post** the bill to lock
the exchange-rate snapshot (ADR 0002) and make it count.

Posted bills roll up to the project the order is linked to. Open the
project and the cost strip shows purchase bills together with ticket and
direct stock material costs against budget, with each posted bill listed
and linked back to its order.

## 6. Record a landed cost layer

A received order can carry freight, duty, brokerage, insurance and handling as
cost layers. On a receipt choose **Add a cost layer**, enter the document, and
pick the split method:

- **Value** splits the charge by each line's extended amount.
- **Quantity** splits by milli-units. Every line must share one stock unit
  (`each`, `box` or `meter`), snapshotted at receipt time. A mixed or missing
  unit disables the method and says why.
- **Weight** splits by each line's receipt-time weight in exact nanograms. A
  line with no weight disables the method and names the line and its receipt
  snapshot unit.

The dialog labels each method with its basis and shows the unit used for a
weight split. A recorded layer is never edited. Reverse it through
`POST /api/acquisition-costs/{id}/reverse` and record a correcting layer
instead.
