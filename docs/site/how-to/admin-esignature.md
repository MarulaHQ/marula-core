---
description: "Set up Dropbox Sign: add and test the connection, install the webhook URL, grant the e-signature permissions and choose the signed-copy export policy."
---

# How to set up e-signature with Dropbox Sign

> **Audience:** admin — e-signature connections, webhooks and export policy need the `esign` permissions.

Marula sends a PDF snapshot through a connected provider plugin. Dropbox Sign is the bundled provider: it sends the signing email, captures signatures and owns the legal envelope. Marula keeps the snapshot it sent, records the provider's status and stores the completed signed copy. The provider never changes a quote or contract status by itself.

## Prerequisites

- **E-signature manage** (`esign:manage`) to add or change connections, test them, enable sending and change the export policy. **E-signature read** (`esign:read`) opens the page and request history. The Owner and Admin presets carry both keys. Grant them to a custom role under **Settings → Team** for anyone else.
- A Dropbox Sign account with its primary API key. In Dropbox Sign open **Settings → API** and copy the primary API key. Dropbox Sign signs every webhook `event_hash` with that primary API key; there is no separate event-hash credential to look for. The API-call credential can be the primary key or another active key on the same account.
- The bundled **Dropbox Sign** plugin enabled in **Settings → Plugins**. If no provider appears on the e-signature page, enable that plugin first.

## 1. Add the connection

1. Open **Settings → E-signature**.
2. Pick **Dropbox Sign** and give the connection a short label.
3. Paste an active API key into **API key** and the account's primary API key into **Primary API key (event hash key)**. When you rotate keys, update both fields in the same edit.
4. Turn **Test mode** on while you verify the setup so no live envelopes are created; turn it off when you are ready for live sends.
5. Press **Save connection**.

There is one connection per provider per workspace. Credentials are write-only: they are sealed at rest, bound to this organization and connection, and the page only ever shows which fields are stored, never the value. A connection whose stored credentials cannot be opened under the active key is marked unreadable and refuses to send. Replace the credentials in the connection's **Edit settings** form.

## 2. Test, then enable

Press **Test connection**. A passing test reads the Dropbox Sign account and moves the connection to **Connected**. Sending stays off until a test passes for the current configuration. Changing the label, base URL, settings or credentials bumps the configuration version and marks **Test required** again. Test again before enabling.

Press **Enable sending** once the connection is connected and has no pending retest. Disable it at any time to stop new sends. Existing envelopes continue with the provider.

## 3. Install the webhook URL

1. Press **Create webhook URL** (or **Rotate webhook URL**).
2. Copy the URL shown once. The database stores only the token's SHA-256 hash, so the full URL cannot be shown again.
3. Paste it into Dropbox Sign's callback settings as the callback URL.

Rotating issues a new URL and invalidates the previous one immediately. Incoming callbacks are size-capped at 200 KiB, rate-limited per connection, verified in constant time against the stored primary API key, and deduplicated by provider event id. Dropbox Sign sends callbacks as `multipart/form-data`; the `json` field is extracted before signature and payload verification, and Marula answers with Dropbox Sign's `Hello API Event Received` acknowledgement. A conflicting terminal status is recorded on the request timeline for reconciliation instead of overwriting history.

## 4. Check the permissions

**Settings → Team** lists `esign:read` and `esign:manage` as grants for custom roles. Neither is an API-key scope, so an API key cannot reach the e-signature surface. A service account needs an explicit org grant and its actions are audited as a machine actor.

## 5. Choose the export policy

Under **Signed copies in org exports**, the switch is off by default. When on, a new org export bundle includes signature-request metadata and sha256 file references for the snapshot, signed PDF and any certificate the provider supplies. It never includes credentials, webhook tokens, recipient emails or PDF bytes. Every change needs `esign:manage` and is written to the audit trail.

## Related

- [Send a document for signature](staff-send-for-signature.md) — the staff workflow, request statuses and downloads.
- [E-signature reference](../reference/esignature.md) — lifecycle, webhook contract and security posture, with error codes and the API endpoints.
- [Understand role permissions](admin-roles-and-permissions.md) — how to grant the e-signature permissions to a custom role.
