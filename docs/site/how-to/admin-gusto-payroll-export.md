---
description: "Export approved time to Gusto as a Smart Import hours CSV: connect the provider, map workers and pay codes, then import the file in Gusto."
---

# Export approved time to Gusto

> **Audience:** admin — creating the Gusto connection and editing mappings require `payroll:manage`. `payroll:read` opens the preview and run history.

Marula exports **approved time**. It does not run Gusto payroll, calculate withholding or taxes, make direct deposits, or file payroll returns. The Gusto adapter produces a file you import into Gusto Payroll. Gusto calculates pay, taxes and deductions from the hours and from the pay rates it already holds.

## The Gusto surface this adapter uses

The adapter targets **Gusto Smart Import**, Gusto's documented payroll-hours CSV upload on **Pay → Run payroll → Import payroll data**. Smart Import matches uploaded columns and team members, shows a review screen, and imports hours into the selected regular, off-cycle or bonus payroll.

It does not use the Gusto Time Tracking API. That API accepts shift-level timesheets with OAuth scopes and company/job UUIDs, while Marula exports approved period totals. One surface is implemented completely: the Smart Import payroll-hours CSV (`file_artifact`).

The adapter ships inside Marula Core as the first-party `gusto-payroll` plugin, using the plugin SDK (`packages/plugin-kit`, `crates/plugin-host`) and the `payroll.providers` capability. Creating the Gusto connection provisions the bundled plugin install, enables it, grants `payroll.providers`, admits the pinned module bytes to the workspace artifact store and records the plugin lifecycle in the audit trail. No marketplace install is needed. No Gusto credential is stored: every file is generated locally and uploaded by an admin in Gusto.

## Field mapping

Each exported row is one mapped worker with at least one positive approved-minute total in the period. Columns are fixed in this order:

| Gusto CSV column | Marula source |
|---|---|
| `Last Name` | Last whitespace-separated token of the worker display name (or the optional provider display name on the worker mapping); blank when the name is a single token such as `Cher` |
| `First Name` | Remaining display-name text before the last token; for a single-token display name such as `Cher`, the whole name goes here with `Last Name` blank |
| `Gusto Employee ID` | Worker mapping `provider_worker_id`: 1–32 ASCII letters or digits (the Gusto worker code, for example `5G9934`, or a numeric employee ID), saved as validated on the **Mappings** screen |
| `Regular Hours` | Minutes whose Marula pay code is mapped to Gusto pay type `regular` |
| `Overtime Hours` | Minutes mapped to `overtime` |
| `Double Overtime Hours` | Minutes mapped to `double_overtime` |
| `Vacation Hours` | Minutes mapped to `vacation` |
| `Sick Hours` | Minutes mapped to `sick` |
| `Holiday Hours` | Minutes mapped to `holiday` |

Pay types come from the plugin declaration. The mapping screen offers those labels and saves the code (`regular`, `overtime`, and so on). An unknown code is refused when saved and again when the plugin validates the connection's mappings.

### Deterministic file rules

- Encoding UTF-8 without a BOM, LF line endings, and RFC 4180 quoting for cells containing commas, quotes or line breaks.
- Header row followed by one row per worker, sorted by `Gusto Employee ID` byte order then Marula user id.
- Each cell is the sum of approved minutes for that worker and pay type, converted from whole minutes to decimal hours with integer arithmetic: `hundredths = (minutes * 100 + 30) / 60` (rounded half-up to 0.01 hour), then trailing zeros trimmed. For example 450 minutes is `7.5` and 1 minute is `0.02`.
- A pay type with zero minutes is a **blank cell**, never `0`. Gusto documents that zeros override existing hours on the payroll while blank values leave them unchanged.
- Trailing newline after the last row. No generation timestamp, no payroll rates, no taxes, no deductions and no dollar earnings.
- Filename: `gusto-payroll-<period_from>-to-<period_to>.csv`.

Period boundaries, timezone and DST follow the payroll foundation: local inclusive dates in the selected IANA timezone, converted to half-open UTC instants. Spring-forward gaps, fall-back ambiguity and midnight gaps resolve through the foundation's period rules. Only approved entries are included. Entries in any other approval status are excluded and counted in the preview.

### Sample bytes

```csv
Last Name,First Name,Gusto Employee ID,Regular Hours,Overtime Hours,Double Overtime Hours,Vacation Hours,Sick Hours,Holiday Hours
O'Connor,Sam,100200300,5,,,,,
Lopez,Maria,7757869431,0.5,6.5,,,,
```

The golden fixture lives at `plugins/wasm/gusto-payroll/tests/golden/gusto-smart-import.csv`. Its SHA-256 is `27eb621d7b6ba3419abb8476a44a09ae4b3fe32ff0ba2ad8d3724f746b811b22`. The same approved dataset and mappings always produce the same bytes and the same run `content_hash`.

## Set up the Gusto connection

1. Open **Settings → Payroll**.
2. Under **Add a connection**, choose **Gusto**. The panel shows the bundled provider description and setup guidance.
3. Give the connection a label and press **Create connection**. Leave the credential fields empty because Gusto Smart Import is file-only and refuses stored credentials.
4. Press **Test connection**. The connection test runs the bundled plugin in the plugin host and records the result without contacting Gusto or the network.

## Map workers and pay codes

Select the Gusto connection under **Mappings**. The health line and guidance show the mapping version, unmapped workers, unmapped pay codes and the Gusto-specific hints.

- **Workers:** enter the worker's **Gusto employee ID** or worker code shown in Gusto's employee record or on Gusto's downloaded CSV template (letters and digits, for example `5G9934`; numeric employee IDs also work). Spaces and other punctuation are refused on save, and an empty id is refused. Names in the file come from the worker display name and Gusto matches rows by the employee ID. Each Gusto employee ID may be assigned to only one worker; two workers with the same ID hold the run with an itemised refusal naming both workers until one mapping is corrected.
- **Pay codes:** map every offered Marula work type, time category and standard key (`unclassified`, `non_billable`, `leave`) to a Gusto hours column: Regular hours, Overtime hours, Double overtime hours, Vacation hours, Sick hours or Holiday hours. Unknown values are refused on save.

No default is substituted. Unmapped workers or pay codes hold the run with an itemised refusal naming the people, entries and minutes. Mapping changes never rewrite earlier runs.

## Preview, generate and download

1. Under **Export wizard**, choose the Gusto connection and the pay period dates. Set an IANA timezone when the workspace default is not the right one.
2. Press **Preview period**. Check the included approved entries, excluded status counts, totals by worker and totals by pay code.
3. Press **Generate export run**. A clean mapping produces a **Ready** run with the recorded SHA-256 and downloadable artifact. Incomplete mappings hold the run and list what to fix.
4. Press **Download** on the ready run. The download is authenticated with `payroll:manage`, audited as `payroll.export_downloaded`, and carries the same bytes and `x-content-sha256` header every time.

Re-exporting the same period creates a new versioned run. An identical create request with the same idempotency key replays the existing run. Gusto is file-only, so **Submit to provider** is refused for a Gusto run.

## Import and verify in Gusto

1. In Gusto, open **Pay → Run payroll** and choose the payroll for the period. The payroll must cover the same dates and timezone as the Marula export.
2. Choose **Import payroll data**, then upload the downloaded CSV.
3. Match columns and team members on Gusto's review screen. Gusto matches employees by Gusto Employee ID. Confirm the matched list before continuing.
4. Compare Gusto's preview hours per employee and pay type with Marula's preview totals and the downloaded CSV rows. Remember Marula exports only approved time and excludes entries in other approval states.
5. Click **Import** and review the payroll before finishing it. Finishing payroll, submitting it, taxes, deductions, direct deposits and payroll filings remain Gusto actions outside Marula.

### Gusto limitations to check before importing

- **Multiple work locations:** Gusto Smart Import cannot import hours for an employee with more than one work location in the pay period. Mark that employee unmatched in Gusto and enter their hours per location manually. Other employees still import.
- **Workweeks column:** Gusto's optional `workweeks` column splits hours into weekly ranges for Regular Rate of Pay calculations. Marula exports period totals per employee and pay type and does not emit `workweeks`. If your Gusto payroll requires weekly allocation for overtime, split those entries in Gusto or use a shorter export period.
- **Dollar earnings:** bonuses, commissions, tips, reimbursements and deductions are not in this file. Marula exports approved hours only, so enter dollar amounts in Gusto.
- **Overwrites:** in Gusto, zeros override existing hours and blanks have no effect. Re-importing replaces only populated values, so a blank cell for a pay type that an earlier import populated leaves those hours in place. Clear obsolete hours in Gusto and verify the final totals before submitting payroll.

## Live verification status

Live Gusto import verification has **not** been performed. Marula generates the CSV locally and stores no Gusto credential; no Gusto account or network call is used. Before relying on the adapter for a payroll, verify a two-employee test payroll in Gusto and compare the imported hours and pay-type columns with Marula's preview totals and the downloaded CSV rows.

## Related

- [Payroll export reference](../reference/payroll-exports.md) — dataset rules, statuses, provider contract and security posture.
- [How to export approved time to payroll](admin-payroll-exports.md) — the shared connection, mapping, preview and run workflow for every provider.
