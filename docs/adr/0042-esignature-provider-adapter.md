# ADR 0042 — E-signature provider adapter on the plugin surface

**Status:** Accepted · 2027-01-02
**Scope:** `core-esign` seam, the `esign_providers` plugin surface and
`esign.providers` capability, the additive ABI v1 host entries behind it, the
bundled Dropbox Sign plugin, and the staff and portal screens, export policy and webhook.

## Context

Quotes, contracts and client records need a signature workflow, but Marula is
not an e-signature vendor. The legal envelope belongs to a provider that sends
signer mail, captures the signature and keeps its own audit trail. The work
here is to let a provider plugin attach to Core without giving the plugin
document bytes or credentials, and without letting a callback silently change
commercial state.

Two existing seams guided the shape. Payroll established the bundled-provider
pattern: a first-party WASM plugin installed through the real catalog, digest
pin and grant lifecycle, with a Rust seam crate and a surface declaration.
Credentialed egress established the parent-side credential boundary: the guest
names a profile, the parent injects the secret and the guest never holds it.

## Decision

- **One seam crate.** `core-esign` holds the provider trait, typed errors,
  recipient/envelope models and the monotonic state machine. It has no database,
  network or plugin-host dependency. `EsignProvider` mirrors `PayrollProvider`
  and `PaymentProvider`: test connection, create envelope, void, resend, fetch
  status, download signed copy, and verify a webhook before parsing it.
- **One new plugin surface.** The `esign.providers` capability resolves to the
  new `esign:manage` permission, and a manifest's `surface_profile.esign_providers`
  derives `esign_provider` surface entries. The vocabulary is mirrored in Rust
  validation and `plugin-kit/bin/build.mjs`. `esign:read` gates staff reads. Neither key is an API-key scope, and a
  service account reaches the surface only with an explicit grant. Owner and Admin presets are backfilled.
- **Additive ABI v1 host entries.** Three host entries ship: `hmac_verify`
  (constant-time webhook signature check against a verify-only sealed secret),
  `http_upload` (stream an invocation-bound input slot as multipart form data)
  and `http_download` (stream a response body into a minted output slot and
  return metadata only). Refusals 26 `plugin_slot_unavailable` and 27
  `plugin_slot_too_large` are appended. Slots are bound per invocation and
  capped at 16 MiB. Uploads and downloads share a bounded transport window.
  Existing plugins and manifests are unaffected.
- **Credentials never reach the guest.** A connection stores one sealed JSON
  map AAD-bound to `esign_connection:{org}:{connection}:{provider}`. The parent
  opens it, re-seals each declared field for one invocation, and injects the
  declared header (`raw`, `bearer` or `basic`) on the parent transport. A
  verify-only field can only be used by `hmac_verify`. Unreadable or re-keyed
  credentials fail closed and the connection view reports presence, never
  values.
- **One connection per provider per organization.** `esign_provider_connections`
  pins each row to the plugin surface entry key that created it. A plugin that
  later reuses the key cannot serve an existing connection. Configuration
  changes bump `config_version`. A send requires a passing test for that exact
  version. Deleting a connection with request history is refused.
- **Snapshots are immutable.** Creating a request copies the admitted PDF
  from a document attachment or a scanned temporary upload and records its
  sha256 and size. The stored snapshot is a content-addressed object owned by
  the request, so editing or deleting the source never changes what was sent.
  Only PDFs are admitted in v1, through the existing scan gate.
- **Sends are queued and idempotent.** Creation enqueues one `esign.send` job.
  The worker claims the request with a conditional update, commits before any
  provider call, and applies the result in a short second transaction. An
  ambiguous timeout or network failure moves the request to
  `submission_uncertain` and is never retried automatically. A non-ambiguous
  retryable failure releases the claim. The provider idempotency key is derived
  from the request id.
- **Callbacks are evidence, not authority.** The public webhook is
  `/api/v1/webhooks/esign/{token}` (plus the unversioned alias), keyed by a
  high-entropy token whose SHA-256 hash selects one connection through a narrow
  `SECURITY DEFINER` lookup. Body size (200 KiB), per-connection rate limit,
  constant-time signature verification, an event-id replay fence and monotonic
  status application all run before anything is recorded. Conflicting
  terminal states are recorded for reconciliation and never overwrite history.
  A callback never changes a quote or contract status, and the ticket
  `sign_offs` witness feature is untouched.
- **Signed copies are stored and streamed.** After `signed`, the parent
  downloads the signed PDF and optional certificate through output slots, runs
  both through the scan gate, stores them immutably under the shared
  content-addressed key space and links them to the request. Download is an
  authenticated stream with permission, client scope and audit — no presigned
  links. Portal quote detail carries an additive summary for the caller's own
  client and a dedicated signed-copy route. No provider ids or internal notes
  reach the portal.
- **Export is opt-in and metadata-only.** `esign.export_signed_copies` is off
  by default. When on, an org export bundle includes request metadata and file
  sha256 references only. Never credentials, tokens, recipient emails or PDF
  bytes. Changing the policy requires `esign:manage` and is audited.
- **Dropbox Sign is the first bundled plugin.** It declares `esign.providers`,
  injects the API key as Basic auth, verifies the event hash key with
  `hmac_verify`, and streams the snapshot and signed copy through slots. It is
  provisioned on first connection with the same digest pin and reserved slug
  guard as the bundled payroll plugin.

## Consequences

- A second provider (for example DocuSign) can implement the same surface and
  seam without Core changes beyond its bridge descriptor.
- The plugin host's invocation context, slot exchange and credential
  presentation are shared, bounded and tested. Adding another e-signature
  provider does not widen the guest's authority.
- No provider email is sent by Marula in v1. The provider owns signer
  communication. Marula stores the snapshot, the status record and the signed
  copy.
- Commercial documents require explicit staff or portal action after
  signatures finish. An e-signature callback is never the actor that accepts a
  quote or activates a contract.
- Request history and stored copies follow tenant erasure and object
  inventory refcounting like every other org-owned object.
