---
description: "Configure tax profiles, registrations, tax codes, versioned releases, exemption certificates and preview calculations."
---

# How to configure tax profiles, codes and releases

> **Audience:** admin — tax settings use the `tax:read` and `tax:manage`
> permissions. Read-only roles see masked tax IDs.

Open **Settings → Tax** and choose a section.

## 1. Organisation legal profile

Fill the legal name and address fields. Set the country and tax contact email, then save the profile.
The country is a two-letter ISO code.

## 2. Registrations and nexus

Add each tax registration with its kind (VAT, GST, sales tax, OSS, IOSS or
other), country, registration number and effective dates. Add nexus records
separately: physical, economic threshold or voluntary. The engine matches
only active records at the document's tax point date.

## 3. Tax codes and mapping

Tax codes are org-owned vocabulary: a stable code, label, category (goods,
services, digital, SaaS or other), default treatment and default pricing
behaviour (exclusive or inclusive). Copy a starter code or create your own.
Retire a code instead of deleting it. Retired codes refuse new document use.
Mappings connect a code to a provider or accounting connector code.

## 4. Releases, rates and rules

A release is a versioned container of rules and rate components. Copy a
starter release to create an editable draft, or create an empty draft. Edit
rules and rates in the draft, then publish it. Publishing hashes and locks the
release: published rows cannot be edited or deleted. To correct a rate, create
a new release or add a new effective-dated row before publishing.

Activate one published release as the org's selected release. Retiring a
release requires selecting another published release first.

Starter rates and rules are operator-verifiable data with source notes, not
tax advice. Verify effective dates and rates against the relevant authority
before relying on them.

## 5. Client and vendor profiles, exemption certificates

Open a client or vendor profile by id to record its legal name, address,
country, tax ID type and value and, for clients, a default sale tax code. Save
the profile: the tax ID is normalized and validated offline by format and
checksum. Read-only callers see a masked value.

Record exemption certificates with a jurisdiction, an exemption type and a certificate number.
Verify a recorded certificate or void it with a reason. A certificate applies
only when it is verified, covers the tax point date and matches the
jurisdiction. Upload the evidence attachment. It passes the same malware scan
gate as other uploads.

## 6. Preview a calculation

Use **Preview calculation** with a client, currency, tax point, tax code and
amount. The result shows totals and any `needs_review` missing fact. A
calculation never changes a document. Document tax snapshots arrive with the
document integration.
