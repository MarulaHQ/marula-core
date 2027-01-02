---
description: "See the signature status of your own quote in the client portal and download the signed copy once every signer has finished."
---

# How to see the signature status of your quote

> **Audience:** both — the provider sends signing emails to the signers you nominated, and the client reads the status and signed copy in the portal.

A quote connected to a signature request shows its signing progress on the portal quote page. The card only shows your own client's quote and never exposes provider ids, envelope ids or internal notes.

## What the portal shows

Open **Quotes** in the portal, then open the quote. The **Signing** card explains the current state:

- **Preparing to send** — the service desk has snapshotted the quote and has not handed it to the provider yet.
- **Out for signature** — the provider emailed the signing link. Check the signer's inbox for that email.
- **Viewed** — the signing document has been opened and the provider is waiting for every signer.
- **Signed** — every signer finished. The card shows the signing date.
- **Declined**, **Cancelled** or **Expired** — the request stopped; your service desk follows up with a new request if needed.

## Download the signed copy

When every signer has finished and the signed copy has been stored, the card offers **Download signed copy**. The file streams through your authenticated portal session. If the copy is still being fetched or was held for review, the card says it is being prepared and no download button appears yet.

## Good to know

- Signing the document does not accept or decline the quote for you. Use the quote's own accept or decline action when you are ready.
- Signer emails come from the e-signature provider, not from Marula. Ask your service desk to resend if the email did not arrive.
- The portal never shows credentials, webhook URLs, provider internals or another client's records.

## Related

- [Approve or decline a quote](client-quote-approval.md) — the quote decision itself.
- [E-signature reference](../reference/esignature.md) — the client-facing summary fields and permissions.
- [Set up e-signature with Dropbox Sign](admin-esignature.md) — what your service desk configures behind the scenes.
