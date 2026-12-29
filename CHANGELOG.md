# Changelog

All notable changes to Marula are recorded here, most recent first.
Each bullet says what changed for the person using the product, not how the
work was organized. This file follows the
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format, and versions
follow [semantic versioning](https://semver.org/spec/v2.0.0.html). It is the
single source for the changelog on [getmarula.com/changelog](https://getmarula.com/changelog):
the website builds its page and feed from this file, so the two never drift.

Every change lands as a reviewed pull request. Contributions follow
[CONTRIBUTING.md](CONTRIBUTING.md).

## [Unreleased]

## [0.9.0] - 2026-12-29

This release finishes the installer and update lifecycle, extends verified transport TLS across Marula's internal services with certificate renewal and rotation, and completes the inventory work for unit-aware weights, project stock draws, reversible stock uses and physical credit-note dispositions. It also makes ticket and workspace loading lighter and stops worker retry storms from exhausting Postgres.

**Before upgrading:** the weight migration rewrites the landed-cost allocation table under an exclusive lock, so schedule a maintenance window on a large ledger. The previous weight columns stay for one release generation so a rollback still reads the database. Bills posted before the upgrade have no recorded receipt coverage snapshot and cover no receipt lines, so their existing project recharges remain in spend. Bills recorded after the upgrade snapshot the receipt lines present when the amount is set.

### Added

- **Installer review.** Configure and Repair in the installer show the engine's own diff and plan before writing: changed values carry their effect class, Repair shows the doctor first and names drifted files with a restore action, and secrets are never shown.
- **Lifecycle commands.** `status`, `update`, `repair`, `reconfigure` and `uninstall` share one human and JSON output grammar, accept `--quiet`, `--verbose` and `--no-color`, preview updates with `--dry-run` or `--plan`, suggest the closest known setting name when one is mistyped, and document their exit codes and examples in `--help`.
- **Signed local updates.** Update can review and apply a signed local release from an unpacked directory, showing the plan, doctor result and rollback outcome. `marula update --allow-unfit` reports a host below its shape's floors as waived for the update plan and post-apply doctor check. Every other check still gates the result.
- **Removing an install or the installer.** Remove shows the engine's itemized ledger, asks for typed confirmation on Delete everything, and ends with a copyable receipt of what was removed and kept. Removing the installer app or release bundle leaves a Marula instance, its volumes and a running stack alone: `scripts/uninstall-installer.sh` prints a plan, removes only paths that carry Marula's identifier, and hands an instance purge to `marula uninstall --purge`.
- **SMTP relay TLS.** Outbound mail can go through SMTP relays with STARTTLS or implicit TLS. The client verifies the server certificate and hostname against your configured trust bundle and refuses plaintext when the selected mode requires TLS.
- **Certificate visibility.** `marula tls status` reports internal CA and leaf expiry, CA verification and SAN drift, and the doctor and update plan warn before a leaf expires or drifts. `marula tls renew` renews due or drifted leaves without replacing the root, from the installer's daily timer or cron entry. `marula update` reissues due or drifted leaves through the same rotation and does not commit a due CA rollover.
- **Certificate rotation and recovery.** `marula tls rotate --apply` stages a complete leaf generation, reloads or restarts each supported running service (PostgreSQL, PgBouncer and Valkey, skipping pending services such as Garage), verifies the served certificate fingerprint, and attempts rollback when a service rejects the new leaf, reporting rollback failures. `--dry-run` names every action first. `marula tls ca rotate --stage` and `--commit` roll over the internal root with a dual-trust window, and `marula tls backup` and `restore` save and reinstate the CA pair through an encrypted passphrase-protected file.
- **Certificate health in Settings.** Admins see CA and leaf expiry, fingerprints, verification, SAN drift, rollover and apply state from a redacted host-written snapshot, with a dismissible admin notice that never hides a failure and audited requests that return the host command for each lifecycle action. A scoped service-account API lets a management plane read the same status and request those host operations, refusing actions when an external issuer owns key custody.
- **Fleet and Helm TLS.** Fleet deployments can start from a reference certificate configuration with an offline root, a per-cluster online intermediate, short-lived leaves, a staged dual-trust rollover, and an encrypted issuer restore drill. The Helm chart can serve its in-chart Postgres and Valkey over verified TLS from a Kubernetes Secret, with a revision value that rolls the workloads when certificate material renews.
- **Certificate observability.** Transport TLS certificates report expiry, validity and verification health as metrics, every internal link can be checked with a verified handshake probe, and certificate issuance, rotation and apply operations leave an append-only audit trail with a revocation and replacement runbook.
- **Project stock draws.** A part drawn from stock can be charged directly to a project without a ticket. The draw appears on the project's money tab and counts toward project spend, it invoices only through the project's linked contract, and each draw reverses once.
- **Unit-aware weights.** Stock items, purchase orders, receipts and e-waste records accept weights in grams, kilograms or pounds. The organisation unit is set in Settings → General, an order can override it, and every weight is stored exactly so switching the unit never changes a recorded value. Weight-based landed-cost layers split on exact nanograms, so a charge lands the same in any display unit. Each allocation records the unit of its basis, and a reversal copies the original basis instead of recomputing it.
- **Reversing stock uses.** Recorded stock uses can be reversed from the stock ledger, stock board, ticket parts timeline and project money tab, with a recorded reason. An invoiced use points to a credit note instead.
- **Physical credit notes.** When a credit-note line carries a physical disposition, the endpoint now acts on the returned unit or lot: it restocks sale stock at a chosen location, commissions the rental pool, holds for refurbishment, records a parts use or opens an e-waste intake. Each stock use can be credited once. A unit returned to sale stock can be consumed again and corrected against its new charge. The compatibility credit-note endpoint keeps recording financial lines only.
- **Ticket summary projection.** The ticket list accepts `fields=summary` for lean rows with embedded client and assignee names, and the web ledger uses it, loading faster and omitting the message body and custom-field values unless `include=fields` asks for them.
- **Faster workspace loads.** The workspace shell loads in one snapshot that reports an ETag, so a later refresh in the same session can revalidate with a 304 instead of downloading the shell state again. Ticket lists read all visible SLA countdowns in one batched request, and the client directory in the workspace snapshot is paginated and bounded while custom fields stay with the page read.

### Changed

- **Compressed API responses.** API responses are compressed when the client asks for it, so lists, reports and search load faster on a slow link. Downloads that are already compressed, and event streams that a compressor would delay, are left as they are. A request that refuses every content encoding the API can produce now gets a `406 Not Acceptable` before the action runs.
- **Lighter lists and dashboards.** The ticket list reports 1,000+ instead of counting every matching ticket when a queue is larger than 1,000, so large lists load faster. Dashboards load their widgets in one request instead of one per card, and directory lists such as clients, users, boards, tags and stock items are reused when you move between pages instead of fetched again.
- **Database and worker efficiency.** Single-node installs keep a bounded prepared-statement cache by default, while pooled deployments keep it off. A read-only reporting replica can now take report load off the primary. The worker job queue wakes on a database notification instead of polling every 500 ms, with a five-second backstop when the listener is unavailable.
- **Edge connections.** The edge proxies API traffic to core-api over HTTP/2 so several dashboard tabs share upstream connections, and SSE streams stay incremental.

### Deprecated

- **Ticket-list default row.** The full default row is deprecated and will change to the summary projection no earlier than version 2.0.

### Fixed

- **Ticket ledger and navigation.** The ticket ledger's views ask the server for their rows: "My queue" shows your tickets rather than your tickets among the first page of everyone's, and Unassigned and Archived are their own lists. Navigation links now fall back to a full page load when the client-side route change does not complete, so a proxy redirect no longer leaves the app stuck on the same section. Timestamps that cannot be parsed no longer show a zone suffix beside the empty reading.
- **Worker and Postgres stability.** Starting the worker on a Helm install no longer drives Postgres out of memory: the worker now reaches core-api when only the main API URL is configured, paces a failed embedding re-index pass instead of retrying in a tight loop, backs off when Valkey rejects writes, and the chart keeps Valkey's streams and consumer groups on a persistent volume across pod replacements. Restoring Postgres now reconciles the retained Valkey event stream from a signed recovery point instead of discarding unfinished pre-backup deliveries, and a worker that cannot create its event consumer groups refuses to start rather than skipping events. Upgrade and rollback cutovers can run the worker with `WORKER_ROLES=drain` to keep the relay and consumers draining while background producers are paused, and the Postgres chart and Compose service allow time for crash recovery after an external kill (such as an out-of-memory kill with exit 137) before probes act while keeping the termination reason visible.
- **Install and update retries.** An install or update retries once when the registry fails to serve an image, and a failed pull names the image it could not fetch instead of the last few Compose lines.
- **Mobile sign-out.** Signing out on mobile now clears cached device data on the latest storage library.

### Security

- **Transport TLS for internal links.** The links between core-api, the worker, the local model runtime and the OTLP collector use TLS 1.3 with post-quantum key exchange against the internal CA on new and upgraded installs. The OTLP exporter verifies the collector certificate with a dedicated HTTPS client that adds the internal CA to the public roots, and the application refuses a plaintext internal URL when transport TLS is required.
- **Valkey and support services.** Valkey serves TLS only when transport TLS is on: plaintext connections are refused, the container health check verifies the server against the internal CA, and the stack refuses a plaintext cache URL at boot when transport TLS is required. Valkey connections use TLS 1.3 with post-quantum key exchange against the internal CA, and the optional GlitchTip service connects to Postgres and Valkey with the internal CA when those transport switches are on.
- **S3 storage.** The S3 API in front of Garage serves TLS 1.3 with post-quantum key exchange against the internal CA on new and upgraded installs, the application refuses a plaintext S3 endpoint when transport TLS is required, and backups verify the internal CA.
- **Key custody.** The TLS copy one-shots mount only a staging directory with the CA certificate and service leaves, so no container that copies leaves can read the CA private key, and service volumes swap certificate and key together as one generation.
- **SMTP transport TLS enforcement.** When transport TLS is required, an SMTP transport with `SMTP_TLS_MODE=none` is refused at service startup for the global transport and at send time for every send, including workspace-selected SMTP. Set `SMTP_TLS_MODE=starttls` or `implicit` and `SMTP_TLS_CA` for a private trust bundle.
- **Encrypted backups.** WAL-G backups and WAL require encryption at rest (libsodium, KMS client-side or S3 SSE). The backup runner and WAL archiver refuse to ship plaintext data.
- **Envelope encryption.** Stored secrets use envelope encryption with a per-object data key, and the at-rest key can be rotated with a previous-key window and `marula data rewrap-secrets` without downtime.
- **Post-quantum signatures.** Release checksums, the update manifest and plugin catalogs can carry a second ML-DSA-65 post-quantum signature, verified by `marula artifact verify`, `marula update` and plugin-host while the existing Ed25519 signature stays accepted.
- **Dependency advisories.** Expo/Metro tooling and the OAuth key-verification stack now resolve to dependency releases that close the open denial-of-service and RSA timing advisories.

## [0.8.0] - 2026-12-14

### Added

- `marula update --set NAME=value` changes one value during an update and keeps every other value the install holds.
- Run Marula from an internal mirror: every third-party image has a MARULA_IMAGE_<SERVICE> override, so the stack can pull through a registry you control without editing the release's compose file.
- New `marula tls` commands generate and rotate the internal certificate authority and per-service certificates for Marula's own services, and probe a live endpoint to confirm it uses post-quantum key exchange.
- A broken install can repair itself: `marula repair --apply` restores missing generated files, starts services that are down and runs the doctor, without changing a value or deleting data. A file you edited is reported, not overwritten, unless you ask for a restore from a backup.
- The installer opens on the running instance, with its version, health and services, an update check, and a guard that refuses to write when the app is older than the install.
- Postgres now serves TLS 1.3 with the hybrid X25519MLKEM768 key exchange on a new install. Existing clients continue to use plaintext.
- An installed Marula can change its values without reinstalling. `marula reconfigure` shows a diff of what changes, what restarts or is removed, and when each value takes effect, backs the environment file up, and refuses the changes that would not work: a value of the wrong kind, an owner password on an existing volume, a secret the file no longer holds, or a file that was edited while you were reading the plan. A start that fails partway is recoverable: the next `--apply` recreates the services it touched from the values on disk before it reports the install verified. A pooled install that rotates a database password reloads PgBouncer with it before the start waits on pooled clients.
- marula status answers what is installed, what is running, and whether it is healthy, with a stable JSON object for scripts.
- You can remove an install with `marula uninstall`. It prints the plan and keeps your data by default. `--purge` takes a database dump and a copy of your settings first unless you pass `--no-backup`, then asks you to type confirmation, and removes only the containers and volumes whose Docker labels prove they belong to that install.
- marula update --check --channel stable reads the signed release channel, so a check needs no hand-copied manifest.
- marula update applies a published release end to end: it reads the release's signed release.json for the new version and image digests, and `--release <unpacked release directory>` points it at the compose files and digests to run. A registry install pulls the new images instead of building them, `--check` quotes the advisories the release fixes, and a signature that does not verify stops before anything is written.
- The signature is read from release.json.sig beside the document when --signature is not passed, so the file the release page carries is the one the check verifies.

### Changed

- A freshly seeded demo workspace no longer opens on empty dispatch or planning tabs, and its travel, scheduling, knowledge, project, run-history and settings surfaces are populated too.
- uninstall --purge takes the install directory's name with --confirm, and a non-interactive run without it refuses instead of waiting.

### Fixed

- Accent-coloured links and icons are readable in both themes again: they use the gold text colour rather than the pale gold fill.
- Every navigation rail item now shares one width and left edge when the rail is expanded, so Today and Settings line up with the grouped destinations.
- The API reference no longer advertises a nullable body for `POST /api/v1/auth/refresh` and `POST /api/v1/auth/logout`. The body is optional: leave it out to use the session cookie. A literal `null` was always rejected, so a generated client that followed the old document no longer sends one.
- Request schemas now state the rules the handlers already enforced: required names and identifiers refuse blank values, closed vocabularies publish their values (webhook transports, dedupe modes, grantable MCP capabilities, plugin source kinds, project pod surfaces), settings fields publish their bounds and length caps, and a quiet-hours window publishes its HH:MM shape.
- Mutating endpoints that carry an idempotency key document the 409 they answer for a reused key or a stale version, and operations whose acceptance rule reads stored state, a provider list or a byte count publish that rule as a documented precondition with its status.
- A request whose value the store refuses answers 422 instead of 500 or a misleading 409, where the database error reaches the API's error mapping: a JSON string with U+0000, a value outside a column's allowed set, and a foreign key naming a missing row. A failure the data layer turns into its own conflict still answers 409.
- POST /api/templates documents the template it returns, not the project blueprint that shared its schema name.
- Recording a part on a ticket no longer dead-ends when the item has no stocked cost: the dialog names the fix and offers to record the use as not billable.
- The API reference now states the preconditions a write operation applies when it reads server state, a second field or fetched bytes, and documents the statuses those refusals answer.
- Creating a roster template now documents the body it accepts, instead of the project-template body it shared a schema name with.
- Endpoints that take a resource id now report `404` when that resource does not exist, and the OpenAPI document lists the status for each one.
- Upgrades keep the shape, image source, restart policy and every value an install already holds, while the new release's digests replace the images. A pooled install keeps its pooler, restarts it after a password change, and `marula doctor` checks the shape the install records.
- An update refuses a database password change the database would not follow, and uses image digests only from the release the signed manifest names.
- Opening Billing as a role without financial visibility now says so, and names who can grant it, instead of asking for a reload that could never work. The New invoice run control appears only for roles that can run it.
- Bookkeepers can now issue invoice runs. The run asks for invoicing control and financial visibility rather than commercial create, so the role that owns the money can produce a batch, and the billing page shows the run control to it.
- Uninstall now stops the PgBouncer pooler and the demo one-shots with the rest of the stack, so a pooled install's volumes can be purged in one run.
- The generated API reference and the SDK type descriptions now describe the accounting ledger, billing preview, marketplace registry staging and purchase-order receipt in product terms.
- A tenant installed from the chart now starts its database, mounts its local object store, and points the console at the tenant's own address instead of localhost.
- The demo reseed accepts the documented force flag and reports the reason when a reseed fails.

### Security

- TLS connections now prefer the hybrid post-quantum group X25519MLKEM768, both on the public edge and on outbound calls to external services.
- Database connections now verify the server against the install's own certificate authority and use TLS 1.3 with the hybrid X25519MLKEM768 key exchange, including the connection through the pooler.
- Postgres and PgBouncer now refuse plaintext connections on installs with transport TLS enabled, and the API and worker refuse to start when a database URL would connect without encryption.

## [0.7.3] - 2026-12-10

### Fixed

- A hosted tenant can size its database, cache and local object store from its class quota; the chart no longer renders a 20Gi database claim and a fixed 10Gi object-store claim into a namespace that does not permit them.

## [0.7.2] - 2026-12-09

### Fixed

- The SDK's generated types now match the API document the package ships, so response shapes and optional fields line up with what the server returns.
- The API reference now lists the 401 every authenticated route can return, the 415 a non-JSON body gets, and the real bounds and allowed values on query parameters, so code generated from the document sees the statuses it will actually receive.
- The limits on passwords and on the name and label fields of the profile, catalog, stock, pipeline, time-category, report and publisher forms this release touched now count characters rather than bytes, so an accented value is not treated as longer than it is. Role names still count bytes and are unchanged here.
- A declined payment now keeps the HTTP status in `error.code` and reports the typed decline under `error.decline_code`, so a client that branches on the status no longer sees "card_declined" where it expected 409.
- The stock, purchasing and sales boards now tell a role without access that it cannot open them, instead of suggesting a reload — and the stock locations page no longer crashes for roles without commercial access.
- The e-waste ledger scrolls sideways on narrow screens so the right-hand columns stay reachable instead of running off the page.
- Counts in page headers that filter nothing no longer appear as buttons: they read as status, so a keyboard user does not stop on a control that does nothing.
- Re-clicking the section you are already on in the navigation rail folds its pages again, the way the disclosure beside it does.
- The calendar's Personal/Team switch now tells assistive technology which mode is selected.
- Runbooks linked from a ticket open in the knowledge base instead of a missing page.
- The API reference now states the input rules the server enforces on write bodies: a required name or reason may not be blank, list fields carry their real bounds, and label, import, FX and connector fields name the values or shapes the server accepts.
- The AI settings tables scroll sideways on a narrow screen instead of spilling past the card edge.
- The quick-log work-type picker loads on the first visit after signing in, instead of showing "couldn't load time categories".

## [0.7.1] - 2026-12-01

### Fixed

- Container images build again: the builder moves to Rust 1.97, which the plugin runtime's wasmtime needs. The 0.7.0 tag was pinned to 1.95, so its Rust images did not build, and the installers and download page were never published with them. This release is that one, built.

## [0.7.0] - 2026-12-01

### Added

- Stock, client devices, rental gear and tools now share one unit identity and one custody class, so a physical unit can move between them without being entered twice.
- Bill a ticket's cost lines and expenses onto one invoice, with every line naming the source it came from, and correct an invoice line with a credit that names the line it corrects and, when goods come back, what happened to them.
- E-waste custody: record the client goods you receive, where they are stored, and how each gram left — recycled, destroyed, resold, returned to the client, or transferred to a partner — with the disposal certificate and the unit's retirement from the client's fleet kept together.
- Record freight, duty, brokerage, insurance and handling as cost layers on a receipt. Each layer splits across the receipt's lines by value, quantity or weight, locks its own exchange rate at the document's date, and either adds to what the receipt is worth or posts to the ticket under its own reporting class. A charge with no ticket to post against stays a classified layer, and the reporting-class rollup is where it is found. A wrong layer is corrected by a reversal, never by an edit.
- Purchase orders can buy for stock, your own fleet, the rental pool or a client, and receiving puts each line where it belongs: stock, an asset, or the client's custody. A purchase made for a client adds a recharge at cost, with a percentage markup, at a fixed charge, or none at all, and drop-shipped goods never touch your own stock count.
- Rent out gear you own and keep track of gear you rent from a supplier. Owned units move into a rental pool and back out again, a lease bills each period through the ordinary invoice run, and a supplier rental records its deposit, its return condition and any damage or loss.
- Hand your accountant one period: every invoice, credit note, landed-cost layer and rental charge, each mapped to an account and carrying a stable reference back to its Marula record. Class accounts work out of the box and can be pointed at your own chart.
- Issue a credit note line by line: name the ticket line, expense, rental charge or contract line each correction covers, and say where returned goods went. When lines are added, they must add up to the note before the credit is issued.
- See how the physical units are held: how many stock serials and device assets sit in each custody class, and the append-only ledger of every move between classes, newest first.
- Receive a client's e-waste and follow it to a way out: the consignment's lines and weights, the balance still held, a disposition per line with its pathway and certificate, and the intake closed when nothing is left.
- After receiving goods, record what arrived with them: freight, duty, brokerage, insurance or handling as a cost layer on the receipt, split by value, quantity or weight, with its own date and rate.
- Return rented gear with a destination: back where it came from, sale stock, the rental pool, refurbishment or e-waste. A lease return can also record a damage charge and its note.
- Record the gear your organisation rents in: the unit, the cycle and its cost, the deposit and the dates. Return it with its condition, a damage charge or a loss, and see the register of what is still out.
- The accountant package now carries vendor bills, a stock valuation at period end and e-waste dispositions, each with a stable reference back to its Marula record. The same period is available as a CSV file for an organisation with no accounting connection. If a reporting class in the period has no account, the package holds and names the classes instead of posting to a guessed account; set one in Class accounts and read it again.
- Consuming a part for a job now puts its cost on the ticket in the same commit as the shelf movement. The line is priced from the item's last unit cost and reaches the invoice run. A consumption can be recorded as not billable instead, which moves the shelf and leaves the job's costs unchanged. A billable consumption can be reversed once, putting the quantity back and taking the charge off the job, until its line is invoiced; after that a credit note is the correction.
- On the phone, a screen that is still loading shows the shape of what is arriving instead of a spinner that collapses the page, and lists settle into place as they appear.

### Fixed

- Deleting a workspace now removes its stock movement history instead of failing.
- The landed-cost step keeps its draft bound to the receipt it belongs to: a new receipt starts clean, a retried charge is never recorded twice, and a backdated document date is no longer replaced with today.
- The vendor-rental, e-waste and custody registers describe what is on screen instead of implying a complete count, and a failed read no longer sits under a "nothing here" message.
- The workflow canvas shows a focus ring on an edge you reach with the keyboard, so you can see which connection has focus before you act on it.
- Menus, confirmation dialogs and the column chooser open on their correct first frame: reduced-motion users see no fade, a reopened confirmation carries no previous error, and the chooser lists the current columns.

### Security

- The accountant package's CSV cells now use the same spreadsheet-formula guard as the report exports, so text that begins with `=`, `+`, `-` or `@`, including behind leading whitespace, stays text instead of being evaluated.

## [0.6.3] - 2026-11-21

### Fixed

- Air-gapped bundles install again: the archive references three images by tag instead of by digest, because a digest does not survive `docker save`/`docker load` on the store most hosts use and the images came back with no name at all.

## [0.6.2] - 2026-11-20

### Added

- Install Marula with one command: a script that checks the release signature and opens the installer.
- Install Marula on Windows from one line in PowerShell: download the right archive, check the release signature, unpack it and open the installer.

### Fixed

- Air-gapped bundles now carry an executable CLI. The release tree reached the air-gapped job through a workflow artifact, which does not carry file modes, so `marula`, `install.sh` and `gen-env.sh` arrived without their executable bit and `install-offline.sh` refused the bundle it was unpacked from.
- An air-gapped install on a host below the chosen shape's floors no longer reports itself broken: the bundle's own `install-offline.sh` now passes the shape and the capacity waiver to the health check it runs at the end, so the check judges the stack that was installed.
- From 0.6.2 onward, a versioned install link installs the release it names instead of the newest one: `https://getmarula.com/install/latest/linux` installs the newest release, `https://getmarula.com/install/v0.6.2/linux` installs 0.6.2, and `--version` still overrides either.
- The installer can read free disk space on Windows, so a plan is no longer refused for a floor it could not measure.

## [0.6.1] - 2026-11-20

### Fixed

- The release's air-gapped bundle builds again, so a machine with no network can install from it.

## [0.6.0] - 2026-11-20

### Added

- The release archive now installs itself. Unpack it, run ./install.sh, and the installer checks the archive against its own checksums before it starts.
- On a server, pass --dir to install into a service directory and read the plan before anything changes, then add --apply.

### Changed

- The split and demo install shapes now dial Postgres directly, and the connection pooler is a profile you turn on when instances multiply rather than a service every install starts.

## [0.5.0] - 2026-11-19

### Added

- A tagged release publishes the four application images to GHCR and records their digests in the manifest, so an install from a release bundle can pin the images that were published instead of refusing for a missing digest.
- Hosted and automated deployments can pull the Marula Core Helm chart from the release registry. Each release also publishes one machine-readable file naming every image it built by digest, so a deployment pins exactly what shipped.

### Fixed

- The image prefix the CLI and the installer suggest is now `ghcr.io/marulahq/marula`; the previous one named a registry namespace that does not exist, so copying it failed on the first pull.

## [0.4.0] - 2026-11-17

### Added

- One AI control with three states. **Off** runs nothing, **shadow** runs the
  models and records what they would have said on the shadow page, and **live**
  lets each surface act on its own mode.
- Tickets, sites and documents can be archived and restored. Archived records
  stay readable, leave the lists, boards and pickers, the search results and the
  portal, and link strips stop pointing at them.
- Quote lines can be marked optional: priced and shown, outside the subtotal
  and the tax, and refused as the only line on a convertible quote.
- The knowledge home has a client scope picker, and search applies that scope
  on the server before the result limit.
- A project pause can carry a reason the client reads, and resuming returns the
  project to the status it held before the pause.

### Changed

- Taxability from a proposed quote change now survives the change instead of
  returning to the catalogue default.
- Money fields on change orders, billing releases and phase burn read as
  hidden rather than zero for people without financial access.
- Template-created projects check the billing contract in the same transaction
  that creates them, so a contract cannot expire between the check and the
  insert.

### Fixed

- The invoice run opens with both ends of its window filled, so Preview and
  issuing invoices work on first open instead of refusing a missing date.

### Security

- A connector's webhook destination is screened before it is stored and again
  before it is sent, so an installed consent can never become a request to the
  host the API runs on.
- The token that carries a sign-in from the password to the second factor rides
  an httpOnly cookie instead of browser storage a script on the page can read.

## [0.3.8] - 2026-11-17

### Added

- Guided tours on each surface, with the spotlight moving by transform only and
  every exit reversing before the page changes.
- AI setup inside the operator's onboarding.

### Security

- A restricted client now also gates tickets, assets and racks, plus credentials and
  knowledge search, and a stock movement asks for the `stock:move` grant instead
  of none. A write that moves money requires financial read access.

## [0.3.7] - 2026-11-16

### Added

- A decision surface says what it decides instead of citing a reference, Today
  names the gap in yesterday's time, and Tickets offers a changed-since-you-looked
  shortcut.
- Last contact with a client is derived from email, portal replies and calls,
  with the trail it came from.

### Changed

- The command palette opens at the pack's width with grouped results.

### Fixed

- The AI shadow page says AI is off instead of showing an empty picker.

## [0.3.6] - 2026-11-15

### Added

- A project plan: phases, tasks and dates, with the schedule engine that places
  the work on working days and calendars.
- Reorder phases and tasks, and move a task into another phase, in one save.
- Describe a quote or a contract change in plain English and get the draft back.

### Changed

- Today leads the rail, sections open in place, and long-tail pages become tabs
  on one screen.

## [0.3.5] - 2026-11-13

### Fixed

- A portal address shared across tenants resolves to the tenant that asked
  instead of to nothing.
- Small controls keep a 32px pointer target at the dense setting, including
  chips and segmented controls.
- A field holding a wrong value draws the same destructive edge on the sign-in
  and portal screens as everywhere else.
- The desktop build starts on macOS 27: dependency artifacts are no longer
  stripped into a form the dynamic loader refuses.

## [0.3.4] - 2026-11-12

### Added

- Install Marula from the download page: the install guide for each platform,
  the pointer that sends a visitor to the right build, and signed installers
  produced when the signing material is present.
- Onboarding by invitation: the invitation email, a guided accept flow, the
  role chosen while accepting, and mail templates an administrator can edit.

### Changed

- The shell navigation bar is back to the composition the design pack draws, so
  the same destinations sit in the same place at every width.

## [0.3.3] - 2026-11-05

### Added

- Describe a report in plain English on the reports page or your dashboard. The
  draft comes back with a sentence saying what it will show and a list of what
  changed against your current draft. Accepting saves it. Editing opens the
  builder. Rejecting discards it.
- Every draft is checked against your own data before it is offered. A chart
  with no rows, a table without headers, a stat without a number, or a window
  wider than its refresh is caught and repaired when the model can repair it.
  A failure that survives is named plainly on the draft.
- Describe a schedule the same way: "every Monday at 09:00" becomes the fields
  the schedule form takes. A phrase the schedule shape cannot carry is refused
  with the part it could not read, instead of being guessed at.
- Dashboard cards take their width and height from the report catalogue, and a
  saved report can be placed on a dashboard with the card it was authored with.
- A saved report shows what it will run with, on the saved row and on the
  dashboard card: its window and refresh interval, beside the size it draws at.
- An MCP client is offered only the tools its own account can call, rather than
  the whole catalogue with a refusal waiting at call time.
- The desktop client ships on Linux and Windows as the connected client,
  beside the macOS app.
- Loading surfaces use the kit's skeleton composer instead of a hand-rolled
  splash.

### Changed

- A report definition stores the card it was authored with, so accepting a
  draft keeps its window, refresh and size, and editing a saved report no
  longer clears them.
- The reports page, the dashboards page and the authoring route share one
  describe-it panel.

### Fixed

- A stat card drawn from real data came back as having no value. The run wrote
  its total under one name and the card looked for another.
- The schedules form could not create a weekly or monthly schedule at all,
  because it had no day field. It also called its time UTC while sending the
  browser's own zone.
- Saving a dashboard arrangement failed, because the settings key the page
  writes was never declared.
- A dashboard card whose saved report was deleted, or moved out of your reach,
  showed a hole. It now states why and offers to remove the card.
- The authoring page showed an AI refusal without the reason for it or the
  remedy.

### Removed

- `timers:read` and `timers:write` can no longer be written onto an API key. A
  timer is the signed-in person's own work, and a key has no person behind it:
  the key authenticated and the endpoint then refused it, so the pair described
  access that could never happen. Keys minted before this keep working and lose
  only that grant. Timers stay available to a signed-in session, where they
  belong.

## [0.3.2] - 2026-11-04

### Added

- An install can accept a signed entitlement file from the provider that sells
  you a hosted plan. Marula verifies the signature, stores the document and
  reports the revision it holds, so the two sides can agree on what was bought.
  Marula does not read the file to decide what a screen may do.
- The Marula Installer, a desktop app that walks five decisions and writes the
  same `marula.env` as the command line. It measures the machine first, shows
  the configuration as it changes, and offers a recommended path of seven
  questions or the full surface for an operator who wants every parameter.
- `marula install --ui` serves that wizard over loopback for a machine where
  the app cannot be installed, and `marula install` prints the same plan as
  text. All three use one capacity check, so the recommendation cannot differ
  between them.
- An install can pull the published container images. The release manifest can
  carry their digests, the pipeline says when it does not, and a job publishes
  them for both architectures.
- A guide to checking a release before installing it: the signed checksum list,
  the archive, the extracted tree, and the image digests.
- A demo tier the installer can stand up. `marula install --profile demo` and a
  card in the wizard run the documented demo overlay (seeded, loopback-only, no
  outbound mail), and `marula demo reset` replaces the demo data between
  showings.

### Changed

- The desktop release channel has a publisher, so an installed shell can be
  offered a new build from the repository instead of a hand-copied download.
- The install guide covers both ways in, the app and the terminal, and points
  at the deployment shapes and the floors each one asks for.

### Fixed

- An install that pulls the published images now pins the migration image too.
  It was left out of the override, so the one-shot that runs the schema
  migration built itself from source on the target — which fails outright on a
  release bundle, where the sources are not shipped.
- The ticket workbench keeps its status and SLA cells readable in a narrow
  window.
- The Today day strip keeps its bound labels inside the card.
- The rail toggle responds to a click again, and the top bar spans the window
  with the rail below it.

## [0.3.1] - 2026-10-27

### Fixed

- The published API document reports the release it was built from. It used to
  carry a version string no release ever matched, which left a client pinning a
  release with two version identities to reconcile.

## [0.3.0] - 2026-10-27

The working product: a ticket workbench built for daily use, AI assistance
with consent and an audit trail, an ecosystem layer, and a plugin runtime
that runs untrusted code inside limits.

### Added

- A ticket workbench built for real work: three panes with inline notes,
  a time clock beside the work, scheduling and dispatch, editable contact
  fields, instant saves, and a layout that stacks into one column on narrow
  windows.
- AI assistance wherever admins grant it: a note inside a ticket, a drafting
  pass on a document, an email reply. The catalog behind it holds your own
  org or personal API keys in a sealed credential store, append-only usage
  records with org and personal caps, and per-surface model picks that stick.
- An AI agent that reads your tickets and knowledge base through scoped,
  consent-gated tools and proposes record changes for human approval. Every
  model call and tool call lands in the usage ledger and the audit log.
- Suggestion surfaces for triage, dispatch, alerts, contract scope, billing
  audits, and record matching. They stay suggestions: they apply only
  above per-surface thresholds you configure, and nothing acts when no decision
  model is configured.
- Theme system outside the default: a Tangerine start plus Slate and
  high-contrast presets, per-user override, and custom themes installed from
  theme packs that are validated so a pack can recolor the product without
  breaking its typography or motion rules.
- Guided merge workbench for client configurations: side-by-side source
  comparison, field-by-field decisions with one click on confident merges,
  batch actions, and contact and client dedupe across feeds like NinjaOne,
  IT Glue, Hudu, or Microsoft 365.
- New connectors and apps: a Zapier app over the webhook catalog, UniFi
  controller inventory, and 3CX call journals with click-to-call from tickets.
- An ecosystem layer: marketplace with ratings and verified publishers, a
  Rewst bridge plus Slack and Teams apps, a VoIP connector API, distributor
  pricing feeds, an advanced custom-roles editor, and a Stripe payment
  provider with typed decline reasons.
- The Tauri 2 desktop app for macOS with a signed bundle, automatic updates,
  and app icons regenerated from the brand source; a release and notarization
  runbook ships with the repo.
- This website's self-host guide, and a documentation site that covers the
  product: howtos organized by task for admins and daily staff, tutorials that
  carry a first-timer through a first ticket, a first inventory sync, a first
  invoice, and a first agent run, and short explanations for why things work
  the way they do. Every page
  is tagged by audience and link-checked.
- A public roadmap and changelog that both build from the files in the
  repository, with an RSS feed for the changelog.

- A plugin runtime: each plugin runs in an isolated worker where its spend is
  bounded, keeps its own data in a per-install key/value store, and reaches the
  network only through hosts its manifest declares and an admin consented to.
  Installs start disabled, a grant can never exceed what the manifest asks for,
  three worker failures in a row quarantine the install until an operator
  clears it, and every attempt lands one audit row whether it ran or was
  refused.

### Changed

- Every app area, from tickets to the client portal, passed a surface-by-surface
  design review in real browsing sessions: light and dark parity, WCAG 2.2 AA
  on the core flows, subtle motion that respects `prefers-reduced-motion`, and
  white-label portal branding.
- The design system is enforced by lint on every build: raw colors and
  off-contract styles fail CI before they ship.
- Documentation moved to a deterministic publishing pipeline: one renderer,
  byte-identical output, verified links, published straight from the markdown
  in this repository.
- Behind a proxy, the API now identifies the calling client from the address
  the connection actually came from, and only trusts `X-Forwarded-For` or
  `CF-Connecting-IP` from a proxy you declared with `TRUSTED_PROXIES` (default:
  loopback and private networks). A caller that reaches the API directly can no
  longer pick the address its throttling and audit entries are recorded under.
  A deploy that is reachable from the internet but still uses that default logs
  a warning at startup naming the fix; the reverse-proxy runbook carries the
  Cloudflare recipe. Rate limits and locks still hang off the account, not the
  address — this changes whose name is on the record, not what the record
  blocks.

### Security

- Password vault hardening: per-org write budgets that survive restarts,
  paced bulk ingestion, chunked streaming decryption for secret files,
  one-time share links, rotation reminders and automation hooks on passwords,
  and improved password-side link management.
- Code signing for plugins and skills with key rotation support, junior-role
  default grants on restricted chains, and a `vault:ingress` ciphertext-only
  plugin capability.
- A hardening pass to external-audit readiness: fail-closed realtime auth, and
  an envelope-encryption audit over every ciphertext surface in the product.

## [0.2.0] - 2026-09-03

The commercial engine and the platform underneath it, per the original build
plan.

### Added

- Contracts, invoicing drawn from recorded time, quotes with catalog lines,
  multi-currency with FX snapshots, the sales pipeline, approval queues, and a
  Stripe-class payment seam.
- Boards with real workflows, structured ticket notes, custom fields, email
  that opens tickets by parsing inbound messages, one server-authoritative
  timer per person, and missing-time detection.
- SLA-aware dispatch, scheduling, calendar sync, and the scoped client portal
  with invoices and knowledge base.
- The reporting engine: fixed-vertical-row specs, scorecards, and a report
  builder with keyboard-navigable tables beside every chart.
- Knowledge base with category trees, password vault with per-category RBAC,
  documents with immutable versions.
- Client asset lifecycle and configuration items with identity keys, dedupe
  candidates, and a merge queue that replays cleanly across sources.

## [0.1.0] - 2026-08-26

Stage 2, the daily driver: the open-core PSA an MSP runs on.

### Added

- Tickets, boards, structured notes, custom fields, and client records.
- Email-to-ticket with threading and per-channel notification preferences.
- Time entries, the workbar, one timer per person, and missing-time detection.
- Dispatch with SLA awareness and scheduling.
- The client portal with tickets, invoices, and the knowledge base.

[Unreleased]: https://github.com/MarulaHQ/marula-core/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/MarulaHQ/marula-core/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/MarulaHQ/marula-core/compare/v0.7.2...v0.8.0
[0.7.2]: https://github.com/MarulaHQ/marula-core/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/MarulaHQ/marula-core/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/MarulaHQ/marula-core/compare/v0.6.3...v0.7.0
[0.6.3]: https://github.com/MarulaHQ/marula-core/compare/v0.6.2...v0.6.3
[0.6.2]: https://github.com/MarulaHQ/marula-core/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/MarulaHQ/marula-core/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/MarulaHQ/marula-core/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/MarulaHQ/marula-core/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/MarulaHQ/marula-core/compare/v0.3.8...v0.4.0
[0.3.8]: https://github.com/MarulaHQ/marula-core/compare/v0.3.7...v0.3.8
[0.3.7]: https://github.com/MarulaHQ/marula-core/compare/v0.3.6...v0.3.7
[0.3.6]: https://github.com/MarulaHQ/marula-core/compare/v0.3.5...v0.3.6
[0.3.5]: https://github.com/MarulaHQ/marula-core/compare/v0.3.4...v0.3.5
[0.3.4]: https://github.com/MarulaHQ/marula-core/compare/v0.3.3...v0.3.4
[0.3.3]: https://github.com/MarulaHQ/marula-core/compare/v0.3.2...v0.3.3
