---
description: "Send a PDF snapshot for signature from a document, quote, contract or client record, then read status and timeline, download files and follow retry rules."
---

# How to send a document for signature

> **Audience:** staff — sending and managing signature requests needs `esign:manage`. Reading request status needs `esign:read`.

A signature request sends an immutable PDF snapshot through the workspace's e-signature connection. Dropbox Sign sends the signing email to the signers. Marula tracks the provider's status and stores the completed signed copy when every signer finishes.

## Prerequisites

- An enabled, tested e-signature connection in **Settings → E-signature**. If the send dialog says the connection is disabled or needs a test, ask an admin to finish setup.
- The **esign:manage** permission for sending, voiding, resending and syncing. **esign:read** is enough to view requests and download stored copies.
- A PDF to send: either a PDF attachment on a document, or a PDF uploaded in the send dialog. PDFs are capped at 16 MiB and pass the workspace scan gate before they can be sent.

## 1. Start the send

Open the record you are sending from (a document, quote, contract or client) and find the **Signatures** panel. Press **Send for signature**.

- On a document with PDF attachments, pick one of them or upload a PDF instead.
- On a quote, contract or client, upload a PDF. Marula still links the request to that record so the status and timeline appear here and, for a quote, on the client portal.

The upload is scanned immediately. A rejected scan shows the scanner's reason and the request cannot be sent until a clean PDF is chosen.

## 2. Fill in the request

- **Subject:** 1 to 200 characters. The provider uses it as the envelope title.
- **Message:** optional, at most 2,000 characters.
- **Recipients:** up to 10 people. Signers receive the signing link in order. Copy (CC) recipients get a copy when the envelope completes. Each recipient needs a name (up to 200 characters) and a unique email address (up to 254 characters). At least one signer is required.

Press **Snapshot and send**. Marula copies the PDF into the request's immutable snapshot and queues the send. Later edits or deletion of the source document or attachment never change what the signer received.

Each dialog open carries one idempotency key. If the send attempt fails and you retry, Marula reuses the key so a request that actually committed returns the existing request instead of creating a second envelope.

## 3. Read the status and timeline

The **Signatures** panel lists requests for the record. Select one to see its recipients, files and timeline.

| Status | What it means | What to do |
|---|---|---|
| **Not sent yet** | The snapshot exists and the send job has not reached the provider. | **Retry send** requeues it. |
| **Sent for signature** | The provider accepted the envelope and emailed the signers. | **Sync status** polls the provider. **Resend** asks it to send the email again. |
| **Viewed** | A signer opened the document. | Wait, or sync for a fresh status. |
| **Signed** | Every signer finished. | Download the signed PDF (and any certificate the provider supplies) when they appear. **Sync status** retries a copy that is still being prepared. |
| **Declined** | A signer declined. | Nothing is retried automatically. Send a new request if signatures are still required. |
| **Voided** | Staff or the provider cancelled the envelope. | Send a new request if the document still needs signatures. |
| **Expired** | The provider expired the envelope. | Send a new request. |
| **Could not send** | The provider definitively refused the send, and the detail names why. | Fix the connection, recipient or document, then send a new request. |
| **Send outcome unknown** | A timeout or network failure left the provider's answer unknown. | **Sync status** resolves the request by repeating the send with the same provider `Idempotency-Key` header, the same stored PDF snapshot and the same recipients, subject and message, within Dropbox Sign's 24-hour idempotency window. An envelope Dropbox Sign already accepted is attached instead of creating a second one. The window is counted from the original send attempt, and the connection configuration (including test mode and credentials) must not have changed since that attempt; otherwise Sync refuses and asks you to check the provider first. Marula never retries creating the envelope automatically. If Dropbox Sign keeps replaying the cached error and no callback arrives, the request stays in this state until you check the Dropbox Sign account. |

**Void** takes an optional reason (up to 500 characters). A signed, declined or expired request cannot be voided, and a request whose send is still in progress refuses voiding until that attempt finishes. Dropbox Sign queues a cancellation request, and Marula records the request voided when the provider accepts it. A later callback that reports a conflicting outcome is recorded for reconciliation instead of overwriting it. Syncing or voiding while someone else changes the request answers with a conflict. Reload and try again.

## 4. Download files

The **Files** list shows the snapshot, the signed PDF and any certificate the provider supplies. Downloads are authenticated streams with no presigned link, and each download is audited. A signed copy is stored only after `signed`. While it is being fetched or if the scan gate held it, the panel says so and the timeline records the scanner result. The legal signed status stays intact.

## Boundaries

- A signature callback never changes a quote or contract status. Accept, decline or convert the record as a separate staff or portal action.
- Marula does not render a signature pad and does not send signer email. Dropbox Sign does.
- The ticket **sign-offs** witness feature is separate and is not changed by an e-signature request.

## Related

- [E-signature reference](../reference/esignature.md) — statuses, webhook contract and security posture, with error codes and the API endpoints.
- [Set up e-signature with Dropbox Sign](admin-esignature.md) — admin setup for the connection and webhook, plus export policy.
- [Approve or decline a quote](client-quote-approval.md) — what the client sees on a portal quote.
