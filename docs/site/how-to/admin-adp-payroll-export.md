---
description: "Export approved time to ADP Workforce Now as a Paydata Import CSV: set the company code, map File # and earning codes, then download the file."
---

# Export approved time to ADP Workforce Now

> **Audience:** admin — creating the ADP connection and editing mappings require `payroll:manage`. `payroll:read` opens the preview and run history.

Marula exports **approved time**. It does not run ADP payroll, calculate pay, rates, taxes or deductions, make direct deposits, or file payroll returns. The ADP adapter produces a paydata CSV that you import into ADP Workforce Now. Workforce Now calculates pay, taxes and deductions from the hours and the pay rates it already holds.

## The ADP surface this adapter uses

The adapter targets **ADP Workforce Now Paydata Import** batch files: a header-based CSV with the documented paydata fields `Co Code`, `Batch ID`, `File #`, `Pay#`, `Regular Hours`, `O/T Hours`, `Hours 3 Code`, `Hours 3 Amount`, `Hours 4 Code`, `Hours 4 Amount`. You download the file from the export run and import it through Workforce Now's Import Paydata flow (or your account's documented paydata file process).

The adapter ships inside Marula Core as the bundled `adp-payroll` WebAssembly plugin, built with the plugin SDK (`packages/plugin-kit`, `crates/plugin-host`) under the `payroll.providers` capability. Its source under `plugins/wasm/adp-payroll` is a worked example of a file-artifact payroll plugin: the manifest declares the settings fields, identifier and pay-code rules and provider metadata, and the guest generates the CSV. Creating the first ADP connection provisions the bundled install, enables it, grants `payroll.providers`, admits the pinned module bytes and records the plugin lifecycle in the audit trail. No marketplace install is needed and no ADP credential is stored.

The ADP Payroll Data Input API is documented, but it requires OAuth client credentials plus mutual TLS certificates and has no documented idempotency key; a duplicate batch ID can create a second batch. Marula does not use that API. A live API handoff would need a separate, sandbox-verified design for idempotency and reconciliation. Only the paydata file surface (`file_artifact`) is implemented here.

## Field mapping

Each exported row is one ADP File # with its earning codes. Columns are fixed in this order:

| ADP CSV column | Marula source |
|---|---|
| `Co Code` | Connection setting `company_code`: 3 ASCII letters or digits, normalized uppercase |
| `Batch ID` | Connection setting `batch_id`: 1–6 ASCII letters or digits. When left blank, the period end date as `YYMMDD` (for example `260307`) |
| `File #` | Worker mapping `provider_worker_id` (labelled **ADP File #**): 1–32 ASCII letters, digits, `-` or `_`. Leading zeros are kept exactly, for example `000104` |
| `Pay#` | Connection setting `pay_number`: 1–2 digits; defaults to `1` |
| `Regular Hours` | Sum of approved minutes whose Marula pay code is mapped to `R` |
| `O/T Hours` | Sum of approved minutes whose Marula pay code is mapped to `O` |
| `Hours 3 Code` | First other earning code for this worker in sorted order |
| `Hours 3 Amount` | Decimal hours for the `Hours 3 Code` earning code |
| `Hours 4 Code` | Second other earning code for this worker in sorted order |
| `Hours 4 Amount` | Decimal hours for the `Hours 4 Code` earning code |

`Temp Rate` is omitted because Marula exports hours and does not calculate pay rates. The file carries no dollar earnings, taxes, deductions or net pay.

### Deterministic file rules

- Encoding is UTF-8 without a BOM, line endings are LF, and cells are quoted per RFC 4180 by Marula's shared CSV writer. The header is followed by data rows and a trailing newline.
- Approved entries are grouped by ADP File # and earning code (codes are normalized uppercase), and their whole minutes are summed. Minutes convert to decimal hours with integer arithmetic rounded half-up to 0.01 hour: `hundredths = (minutes * 100 + 30) / 60`, formatted with two decimals. For example 450 minutes is `7.50`, 20 minutes is `0.33`, and 1 minute is `0.02`.
- A code with zero total minutes is omitted. Unused cells are **blank**, never `0`.
- `R` fills `Regular Hours` and `O` fills `O/T Hours`. Every other code fills the `Hours 3`/`Hours 4` pair in ASCII sort order. The first row for a worker carries the regular and overtime hours plus the first two other codes. When a worker has more than two other codes, additional rows repeat the same File # and carry the remaining codes two per row; regular and overtime cells stay blank on those additional rows. No hours are dropped.
- Rows are sorted by ADP File # byte order, then by row order for that worker.
- Filename is `PR{company_code}EPI.csv` (for example `PRAB1EPI.csv`). Content type is `text/csv; charset=utf-8`. The run records the SHA-256 of the exact bytes.
- A file above 5,000 data rows or 1,000,000 bytes is refused with a validation error instead of being truncated.

### Sample bytes

```csv
Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3 Amount,Hours 4 Code,Hours 4 Amount
AB1,260307,000104,1,7.50,0.50,SHIFT,1.50,TRAINING,0.33
AB1,260307,000104,1,,,TRAVEL,0.75,,
AB1,260307,A-77,1,8.00,0.25,INCENT,0.02,PTO,0.13
```

The golden fixture lives at `plugins/wasm/adp-payroll/tests/golden/adp-paydata.csv`. Its SHA-256 is `325dac08e901f861faea325ce4043a6fdcfffe07a4a42d5a586c069d3d29c0f7`. The same approved dataset and mappings always produce the same bytes and the same run `content_hash`.

Period boundaries, timezone and DST follow the payroll foundation: local inclusive dates in the selected IANA timezone, converted to half-open UTC instants. Only approved entries are included; entries in any other approval state are excluded and counted in the preview.

## Set up the ADP connection

1. Open **Settings → Payroll**.
2. Under **Add a connection**, choose **ADP Workforce Now (Paydata file)**. The panel shows the provider description and setup guidance.
3. Give the connection a label.
4. Enter the **Company code**: 3 ASCII letters or digits, for example `AB1`. Marula stores it uppercase. This is the Workforce Now `Co Code`.
5. Optionally enter a **Batch ID** of 1–6 ASCII letters or digits. Leave it blank to use the period end date as `YYMMDD`.
6. Optionally enter a **Pay number** of 1–2 digits. Leave it blank for `1`.
7. Leave credential fields empty. ADP is file-only and refuses stored credentials.
8. Press **Create connection**.
9. Press **Test connection**. The test runs the bundled plugin in the plugin host and validates the settings locally. It does not contact ADP and reports that ADP accepts the file only when an admin imports it in Workforce Now.

Unknown setting keys, commas, control characters, overlong values and malformed values are refused when you save.

## Map workers and pay codes

Select the ADP connection under **Mappings**.

- **Workers:** enter the worker's **ADP File #** — also called the ADP payroll file number or associate file number in Workforce Now. Use 1–32 ASCII letters, digits, `-` or `_`. Keep leading zeros: `000104` is a valid value and is written to the file as `000104`. Whitespace, commas, control characters and formula introducers are refused. Two workers mapped to the same ADP File # hold the run with an itemised refusal naming both workers until one mapping is corrected.
- **Pay codes:** map each Marula work type, time category and standard key (`unclassified`, `non_billable`, `leave`) to an ADP earning or hours code. ADP companies configure their own code list, so Marula does not offer a fixed list. Use 1–20 ASCII letters, digits, `_` or `-`. Codes are normalized uppercase when the file is generated. Map `R` for regular hours and `O` for overtime; any other code fills an `Hours 3`/`Hours 4` slot. Structural column names such as `Co Code` or `Regular Hours`, whitespace, commas, control characters and formula introducers are refused.

No default is substituted. Unmapped workers or pay codes hold the run with an itemised refusal naming the people, entries and minutes. If the mapping issue list is long, Marula lists the first 100 issues and adds a summary line with the remaining count so nothing is silently dropped. Mapping changes never rewrite earlier runs.

If a worker has more than two other earning codes, the file repeats that worker's File # row to carry the extra codes. Confirm that your ADP account's import specification accepts repeated File # rows before relying on more than two non-regular, non-overtime codes for a worker. If it does not, map fewer other codes for that worker or enter the remaining hours in Workforce Now; the adapter never drops hours.

## Preview, generate and download

1. Under **Export wizard**, choose the ADP connection and the pay period dates. Set an IANA timezone when the workspace default is not the right one.
2. Press **Preview period**. Check the included approved entries, excluded status counts, totals by worker and totals by pay code.
3. Press **Generate export run**. A clean configuration produces a **Ready** run with the recorded SHA-256 and downloadable `PR{company_code}EPI.csv` artifact. Missing or invalid mappings hold the run and list what to fix.
4. Press **Download** on the ready run. The download is authenticated with `payroll:manage`, audited as `payroll.export_downloaded`, and carries the same bytes and `x-content-sha256` header every time.

ADP is file-only, so **Submit to provider** is refused for an ADP run. The run carries no ADP acceptance reference or status. Confirmation is your Workforce Now import result.

## Import in Workforce Now

1. In Workforce Now, open **Process → Payroll → Pay Data → Import From File**, or your account's **Import Paydata** page. Exact menu labels depend on your Workforce Now configuration and permissions.
2. Choose the paydata batch import and select the downloaded `PR{company_code}EPI.csv` file.
3. Confirm the company code, batch ID and pay number match the ADP batch you intend to load, and that each earning code in the file exists and is enabled for your company.
4. Run the import and review Workforce Now's validation and error report before accepting or saving the batch.
5. Compare Workforce Now's loaded hours per associate and earning code with Marula's preview totals and the downloaded CSV rows. Marula exports approved time only and excludes entries in other approval states.
6. Finish payroll, taxes, deductions, direct deposits and filings in Workforce Now. Those remain ADP actions outside Marula.

## Troubleshooting

- **`Completed with Errors` in Workforce Now:** open the import error report and check the rows it names. Common causes are an earning code that is not configured for the company, a File # that does not match an associate file number, a batch ID already used, a column layout mismatch for the company, or repeated File # rows rejected by the account's import specification.
- **Unused or unexpected columns:** paydata import templates vary by company setup. The adapter always emits the 10 columns in the order shown above and omits `Temp Rate`. If your account's specification requires different columns or a `Temp Rate` column, confirm the layout with your ADP contact or account setup and stop the import until it matches. Do not hand-edit the generated header to guess.
- **Filename:** the adapter always names the file `PR{company_code}EPI.csv`. Some accounts or documented paydata file processes expect a particular filename pattern or extension. Confirm the convention for your account before uploading; if your process expects a different name, follow your account's documented convention and keep the recorded SHA-256 as the original artifact hash.
- **Leading zeros missing:** check the worker's **ADP File #** mapping in Marula first. The generated file preserves leading zeros. If you open and re-save the CSV in a spreadsheet, cells such as `000104` can lose their zeros; upload the downloaded file directly or open it as text.
- **Hours look wrong or blank:** blank cells mean zero exported minutes for that code, not an instruction to clear existing hours unless your ADP process says so. Check the Marula preview totals, the mapping for the affected pay code, and whether existing hours in the Workforce Now batch need to be cleared before import.
- **Duplicate batch:** ADP can create a second batch if you import the same batch ID again. Check whether the batch already exists in Workforce Now before importing, and follow your account's procedure for replacing or voiding a batch.

## Re-export and corrections

Re-exporting the same period after time changes creates a new versioned run with a new artifact and hash. The earlier run keeps its dataset, mapping snapshot and hash, and the new run shows added, removed and changed entries plus the minutes delta.

Re-exporting does not change anything in ADP. To correct a payroll you already imported, follow your ADP account's correction, void or replacement process in Workforce Now, and use a new batch ID when your process expects a separate batch. Re-importing the same batch ID can create a duplicate batch in ADP.

## Account-specific layout caveat

ADP company setups vary in enabled earning codes, code and File # field widths, Pay# values, optional columns, line endings, filename conventions and import path. The adapter emits one documented header-based paydata layout and does not claim that every ADP company accepts it unchanged. Confirm the header, column order, field widths, earning codes, line endings and filename against your company's Workforce Now paydata import specification before the first production import.

## Maintainer test-company verification

A maintainer with access to an ADP test company can verify the layout without live employee data:

1. Use an ADP test company or sandbox payroll, never a production company with live employees.
2. Confirm the company's Workforce Now Import Paydata field layout against the 10-column header above, including whether `Temp Rate` is required and whether repeated `File #` rows are accepted.
3. Configure a test connection with the test company code, a test batch ID and a pay number. Map two test associates to ADP File # values, including a leading-zero value such as `000104`, and map at least `R`, `O` and one other earning code that the test company allows.
4. Export a short period with approved entries for those associates. Confirm the downloaded file rows match the preview totals and that the leading zero is present in the file text.
5. Import the file in the test company through **Process → Payroll → Pay Data → Import From File** and confirm it completes without `Completed with Errors`. Compare loaded hours in Workforce Now with the exported totals to 0.01 hour.
6. Record the test company name, date, layout findings and any account-specific column or filename requirement. Do not store ADP credentials or live employee data in Marula or in the verification record.

## Live verification status

Live ADP Workforce Now import verification has **not** been performed. Marula generates the CSV locally, stores no ADP credential and makes no network call to ADP. Treat the layout as the documented Workforce Now paydata format until a maintainer records the test-company verification above for the account that will use it.

## Related

- [Payroll export reference](../reference/payroll-exports.md) — dataset rules, statuses, provider contract and security posture.
- [How to export approved time to payroll](admin-payroll-exports.md) — the shared connection, mapping, preview and run workflow for every provider.
- [Export approved time to Gusto](admin-gusto-payroll-export.md) — the bundled Gusto Smart Import CSV provider.
- [Write a payroll provider plugin](write-a-payroll-plugin.md) — manifest declaration, settings fields, file generation and tests.
