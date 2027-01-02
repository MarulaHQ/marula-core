---
description: "E-signature reference: request lifecycle, webhook contract, signed copies, export policy and permissions, with error codes and API endpoints."
---

# E-signature reference

> **Boundary:** Marula snapshots a PDF, asks an e-signature provider plugin to send it and records provider status. The provider captures signatures, sends signer mail and owns the legal envelope. Marula never renders a signature pad and never changes a quote or contract status from a provider callback.

This page defines the lifecycle, webhook contract, storage and security posture behind **Settings → E-signature** and the record status panel. For the task walkthroughs see [Set up e-signature with Dropbox Sign](../how-to/admin-esignature.md), [Send a document for signature](../how-to/staff-send-for-signature.md) and [See the signature status of your quote](../how-to/client-portal-e-signature.md).

## Request lifecycle

Statuses are monotonic. A provider callback or manual sync may advance a request. An older or duplicate event never regresses it, and a conflicting terminal status is recorded on the timeline as a conflict instead of overwriting history.

| Status | Meaning |
|---|---|
| `created` | The immutable snapshot and recipients exist. The send job has not reached the provider. |
| `sent` | The provider accepted the envelope and sent its signer email. |
| `viewed` | At least one signer opened the document. |
| `signed` | Every signer completed. The signed copy, and a certificate when the provider supplies one, are fetched and stored after this point. |
| `declined` | A signer declined. |
| `voided` | Staff or the provider cancelled the envelope. Dropbox Sign accepts cancellation into its queue, and Marula records the request voided at that point. A later provider callback either confirms it or records a conflicting outcome for reconciliation. |
| `expired` | The provider expired the envelope. |
| `error` | A confirmed configuration or provider failure for this request. |
| `submission_uncertain` | A timeout or ambiguous network failure left the provider's answer unknown. Never retried automatically. |

Per-recipient statuses advance `pending → sent → viewed → signed`, with `declined` terminal for that recipient.

### Send job behaviour

Creating a request enqueues one `esign.send` job (or leaves the request `created` when `send_now` is false). The worker claims the request with a conditional update and commits before calling the provider, so no row lock is held across the network. The provider idempotency key is derived from the request id.

- A confirmed success moves the request to `sent`. The request snapshots the connection `config_version` at creation. Uncertain recovery only resubmits when the connection still has that same version, so changed test mode or credentials cannot reuse a provider idempotency key against a different account.
- A confirmed timeout or network failure (the provider definitely did not accept the create) releases the claim and retries the create with the same idempotency key.
- An ambiguous timeout, dropped response or network failure moves it to `submission_uncertain` and never retries the create automatically. An explicit staff **Sync status** re-submits the same stored idempotency key so the provider returns an already-accepted envelope instead of creating a second one; it never creates a duplicate within the provider's idempotency window (24 hours for Dropbox Sign, counted from the original send attempt). Past that window, or if the connection configuration changed since the send attempt, Sync refuses and asks staff to check the provider first. Only confirmed pre-send failures (`rate_limited`, `timeout_confirmed`, `network_confirmed`) return to the queue for an automatic retry with the same key. Each send attempt carries a claim id, so a stale worker attempt cannot clear a newer claim or overwrite its result. If the provider keeps replaying a cached ambiguous error and no callback arrives, the request stays `submission_uncertain` until staff check the provider account.
- A worker claim that expires without a recorded provider result becomes `submission_uncertain` instead of being reclaimed for an automatic second create; the scheduled sweep also expires stale claims.
- A non-ambiguous retryable failure (for example a provider rate limit) releases the claim and the queue retries with the same key.
- A definitive refusal moves the request to `error` with a typed code and detail.

A scheduled worker sweep reconciles unsettled requests (`sent`, `viewed`, stale `submission_uncertain`) and signed requests whose signed copy is still missing, by polling provider status and retrying the file download, and deletes expired temporary PDF uploads. Each poll stamps a reconciliation timestamp so batches cycle fairly across every unsettled request. Staff can request a sync for one request, retry a `created` request whose send job never completed, resolve a `submission_uncertain` request with no envelope id by re-submitting its stored idempotency key within the provider's idempotency window, or retry a signed request whose copy (or supported certificate) is still being prepared.

## Webhook contract

The public endpoint is `POST /api/v1/webhooks/esign/{token}`. The unversioned `/api/webhooks/esign/{token}` alias is mounted for compatibility and is not part of the documented contract.

- **Token lookup.** The token is 64 hexadecimal characters. Marula stores only its SHA-256 hash and selects one connection through a narrow `SECURITY DEFINER` function that returns only what verification needs. An unknown token is `404`.
- **Limits.** Bodies above 200 KiB are rejected. More than 120 deliveries per minute for one connection return `429` before signature work runs.
- **Verification.** The provider plugin verifies the signature with `hmac_verify` against the connection's sealed event hash key in constant time. The secret never leaves the parent process and the plugin sees only a boolean. An invalid signature is `401`.
- **Replay fence.** An event id is claimed once per connection (`esign_webhook_events`). A repeated delivery is recorded as a duplicate and changes nothing.
- **Dropbox Sign delivery.** Callbacks arrive as `multipart/form-data`; the `json` field is extracted before verification. The `event_hash` is checked in constant time against the stored primary API key using `event_time + event_type`, `event` and `signature_request` are read as sibling fields at the payload root, and successful deliveries are acknowledged with `Hello API Event Received`.
- **Signed copy readiness.** Dropbox Sign can report completion before the final PDF is ready (`409`). That is treated as a retryable wait; a later webhook, staff sync or reconciliation sweep retries the missing signed PDF and any supported certificate independently, keeping any file already stored. Dropbox Sign supplies a signed PDF only; a provider declares a separate certificate capability when it offers one.
- **Application.** The plugin returns zero or more events. An unknown event type is accepted with no events. Each known event is matched to a request by provider envelope id. An unmatched envelope is recorded as `unmatched`. Status application is monotonic, and conflicting terminal states are recorded as `conflict`.
- **No side effects on commercial records.** A callback never changes a quote or contract status and never touches the ticket `sign_offs` witness feature.

Webhook responses are `200` for accepted, duplicate, stale, ignored or conflict-recorded deliveries. `400` means a malformed body, `401` a failed signature, `404` an unknown token, `422` a body over the cap and `429` the rate limit.

## Snapshot and signed-copy storage

- Only PDFs are admitted in v1, at most 16 MiB. The source is either an admitted document attachment or a temporary upload that passed the scan gate. Temporary uploads expire after one day and a cleanup sweep deletes expired rows.
- Creating a request copies the PDF into the request's immutable snapshot (`snapshot_sha256`, `snapshot_size_bytes`) and registers the file in the object inventory under the shared content-addressed attachment key space. Editing or deleting the source never changes the snapshot.
- After `signed`, Marula downloads the signed PDF and, when the provider declares certificate support, the audit certificate through invocation output slots, runs them through the scan gate, stores them under the same content-addressed key space and links them to the request. A scan hold leaves the `signed` status intact, records a timeline event and hides the download until resolved.
- Downloads are authenticated streams with no presigned links. Staff downloads require `esign:read` plus the permissions for the source document (`documents:view`), related quote/contract (`commercial:view`) and, when the request names a client, `clients:view`; each download writes an audit row and an `esign.signed_copy_downloaded` event.
- Request history survives deletion of the source document, attachment, quote or contract: those references are set null, not cascaded. A connection with request history cannot be deleted. Disable it instead. Tenant erasure cascades the request tables and object inventory reclaims unreferenced bytes.

## Permissions

| Permission | What it allows |
|---|---|
| `esign:read` | Read connections (presence only), providers, requests, recipients, timeline and files. Download stored files (with the related record permissions). |
| `esign:manage` | Create or update a connection, test it, and enable or disable it. Delete a connection with no history. Rotate webhook tokens. Upload temporary PDFs. Create a request. Void, resend or sync an existing request. Change the export policy. |

The Owner and Admin presets carry both keys. Neither key is an API-key scope, so an API key cannot reach the surface. A service account needs an explicit grant and acts as a machine actor. The `esign.providers` plugin capability resolves to `esign:manage`.

## Export policy

`esign.export_signed_copies` is an org setting, off by default. When enabled by a caller with `esign:manage` (audited), a new org export bundle includes `esign_requests`: request metadata (ids, provider key, status, subject, source kind, related record ids, `signed_at`) and file metadata (`kind`, `filename`, `content_type`, `size_bytes`, `sha256`, `created_at`). It never includes credentials, webhook tokens, recipient emails or PDF bytes. With the setting off the section is omitted from the JSON bundle.

## Provider errors

The provider bridge maps failures onto a stable vocabulary:

| Code | Retryable | Meaning |
|---|---|---|
| `configuration_error` | No | Unusable connection configuration or unavailable plugin. |
| `auth_failed` | No | Provider rejected the credential. |
| `document_rejected` | No | Provider refused the PDF. |
| `recipient_rejected` | No | Provider refused a recipient. |
| `rate_limited` | Yes outside create | Provider rate limit. A send job retries with the same key once the provider confirms it did not create the envelope. |
| `provider_unavailable` | Yes outside create; ambiguous for create | Provider temporarily unavailable. A create response with this code may still have created the envelope, so it is treated like an ambiguous timeout: never retried automatically, and staff use **Sync status** to resolve it. The bundled Dropbox Sign plugin maps a create HTTP 5xx to `timeout_ambiguous` directly. |
| `timeout` / `network_error` (ambiguous) | Never automatically | Outcome unknown. The request moves to `submission_uncertain`; staff use **Sync status** to resolve it with the same idempotency key. |
| `timeout_confirmed` / `network_confirmed` | Retries with the same idempotency key | The provider definitely did not accept the create; the claim is released for the next queue attempt. |
| `timeout_ambiguous` on create | Never automatically | The provider may have accepted the envelope (for example a dropped response after upload). The request moves to `submission_uncertain`; staff use **Sync status**, not a queue retry. |
| `invalid_response` | No | Provider reply was malformed or missing required fields. |
| `webhook_signature_invalid` | — | Webhook signature did not verify (`401`). |
| `webhook_malformed` | — | Webhook body could not be parsed (`400`). |
| `secrets_unreadable` | No | Stored credentials cannot be opened. Re-enter them. |
| `unsupported_operation` | No | Provider does not support the requested operation. |

## API endpoints

All staff routes require a bearer session. The webhook route is public by token. The OpenAPI document carries the full request and response schemas.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/v1/esign/providers` | Provider catalogue from enabled plugin declarations and the bundled Dropbox Sign descriptor. |
| `GET`, `POST` | `/api/v1/esign/connections` | List connections (presence-only credentials) or create one. |
| `PATCH`, `DELETE` | `/api/v1/esign/connections/{id}` | Update settings/credentials (bumps config version) or delete a connection with no history. |
| `POST` | `/api/v1/esign/connections/{id}/test` | Test the stored credentials and stamp the tested config version. |
| `POST` | `/api/v1/esign/connections/{id}/enable`, `/disable` | Enable sending (requires a passing test for the current version) or disable it. |
| `POST` | `/api/v1/esign/connections/{id}/rotate-webhook-token` | Issue a new webhook token. The token is returned once. |
| `GET`, `PUT` | `/api/v1/esign/export-settings` | Read or change the signed-copy export policy. |
| `POST` | `/api/v1/esign/uploads` | Upload and scan a temporary PDF (`x-filename`, `application/pdf` octet stream). |
| `GET`, `POST` | `/api/v1/esign/requests` | List requests by document/quote/contract/client or create one idempotently. |
| `GET` | `/api/v1/esign/requests/{id}` | Request detail with recipients, files and timeline. |
| `POST` | `/api/v1/esign/requests/{id}/void`, `/resend`, `/sync` | Void, resend or sync one request. Sync polls status, requeues a `created` request, resolves a `submission_uncertain` request without an envelope id using its stored idempotency key within the provider's idempotency window, and retries missing signed-copy files. |
| `GET` | `/api/v1/esign/requests/{id}/files/{kind}` | Authenticated stream of `snapshot`, `signed_pdf` or `certificate`. |
| `POST` | `/api/v1/webhooks/esign/{token}` | Public provider webhook. |
| `GET` | `/api/v1/portal/quotes/{id}/esign/signed-copy` | Portal authenticated stream of the signed PDF for the caller's own quote. |

## Plugin surface

The provider surface is `esign_provider`, derived from a manifest's `surface_profile.esign_providers` under the `esign.providers` capability. Declared secret fields name an egress profile and an optional injection style (`raw`, `bearer`, `basic`) for headers. A field without an injection is verify-only and is usable only by `hmac_verify`. A provider declaration may set `supports_certificate` when it offers a separate audit certificate download; the bundled Dropbox Sign plugin does not and returns the signed PDF only. The bundled Dropbox Sign plugin declares `api_key` (Basic auth) and `webhook_secret` (verify-only, the account's primary API key used for `event_hash`). It targets Dropbox Sign's `/v3` API base, sends `files[0]` as the multipart document field, and sends the request's idempotency key in the `Idempotency-Key` header. The guest receives no credentials and no PDF bytes: the snapshot travels through an invocation-bound input slot, and downloads write into minted output slots. Plugin host entries and limits are documented in [plugin-host-functions.md](../../reference/plugin-host-functions.md).

## Related

- [Set up e-signature with Dropbox Sign](../how-to/admin-esignature.md)
- [Send a document for signature](../how-to/staff-send-for-signature.md)
- [See the signature status of your quote](../how-to/client-portal-e-signature.md)
- [Plugin capability catalogue](../../reference/plugin-capabilities.md)
- [Data lifecycle](../../reference/data-lifecycle.md)
