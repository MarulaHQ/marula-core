# The install lifecycle

Status: stage 1 in progress. Lifecycle epic: [#267](https://github.com/MarulaHQ/marula-core/issues/267). Install programme: [#182](https://github.com/MarulaHQ/marula-core/issues/182).

Marula can install itself, update from a signed release, and diagnose itself. It cannot repair a broken install, change one setting without walking the first-run wizard again, or remove itself. This page is the plan for the four acts that close that gap, the record they read, and the order the work lands in.

## Why the installer stops at apply

`marula install` plans and applies a stack. `marula update` verifies a signed manifest, backs the files up, applies the new release, runs the doctor and rolls the files back on failure. `marula doctor` says whether the result is healthy.

What none of them can do is answer "what is installed here, and what does it own". `marula.env`, `marula.restart.yml`, `marula.images.yml` and `VERSION` are written by different paths, and nothing records the set. So a deleted overlay, a stopped service, a changed URL or a volume left behind is a manual repair. Removal is a person reading Compose documentation and hoping they named the right volumes.

The cost is not one bad afternoon. It is that the installer is a front door with no exit, and every operator who needs to change a value or leave has to become a Docker operator first.

## The model

### One install record

`<dir>/install.json` records what the install is:

- `schema_version`
- profile, target and version
- image source and restart policy
- Compose project and the Compose file the install runs
- the files the install owns, each with a SHA-256

It carries no secret value, and it is owner-only (`0600` on Unix) for the same reason `marula.env` is. A hash can prove a file changed. It cannot reconstruct a deleted secret.

The record is written **after** the stack starts, as the last step of the plan, so a failed apply never leaves a record claiming a healthy install. An update writes it through the same plan and includes it in the update backup.

An install from an earlier release has no record. It is **adopted** explicitly: the installer reads `marula.env` and `VERSION`, says which profile and version it inferred, and asks before writing the record. Nothing is adopted silently. A demo marker and an all-in-one marker in the same file are refused rather than guessed.

### Four acts

**Update** reads a signed release, backs the install up, applies the new images and version through the same target, runs the doctor, and rolls the files back when either step fails. It keeps the shape and every value. Changing a value or a shape is reconfigure, not update.

**Repair** converges to the recorded install. It restores missing generated files, starts missing services and runs the doctor. It does not change a value, rotate a secret, change the version or delete data. A file that drifted from the record is reported, not overwritten, unless the operator asks for that. A deleted `marula.env` is not repairable from the record: its secrets cannot be regenerated against an existing volume, so repair names the newest backup that can restore it and refuses without one.

**Reconfigure** changes recorded values through a reviewed diff. It validates against the descriptor, states what each change does and when it takes effect, backs up `marula.env`, applies, and runs the doctor. Values that only work on a new volume, and values whose rotation signs everyone out, are named before the write.

**Remove** has two reach levels. The default removes the services and network, and keeps the volumes, `marula.env`, overlays and backups. `--purge` also removes this install's volumes, owned files and backups. Images are a separate opt-in. Every resource is proved to belong to this install from its Compose labels; a broad prune is never used.

### One safety contract

Plan before act. Name every resource. Refuse when ownership is not proven. Offer a backup before a purge. Allow one operation at a time. Stop on failure and name the step. End with a receipt that lists what was removed and what was kept.

## The surfaces

### The app

The installer becomes an instance-first app. When an install exists, it opens on that install rather than the first-run wizard: version, profile, directory, health, services, **Open Marula**, and four actions.

The four acts share one review page: summary, **What changes**, **What stays**, **After this**, backup, one specific primary button. Reconfigure is a diff with effect badges (`restart`, `recreate`, `first boot`, `signs out`), not a second install. Remove is a page with two reach levels, an itemized ledger and a typed confirmation for the destructive one.

The full screen contract, states, copy and references are in [#283](https://github.com/MarulaHQ/marula-core/issues/283).

### The CLI

`marula status` becomes the first command. Every mutating verb plans by default and runs on `--apply`; `--dry-run` is an alias. Human output uses one five-section grammar, plan and result go to stdout, progress goes to stderr, and `--json` is stable. `--purge` needs the directory typed interactively or `--confirm` in a script. Exit codes are `0` success, `1` failed, `2` refused before writing and `3` needs a person.

The full grammar and flags are in [#284](https://github.com/MarulaHQ/marula-core/issues/284).

## Closing order

The order is dependency order. Items in the same stage run in parallel.

### Stage 1 — foundations

| Order | Issue | Closes when |
|---|---|---|
| 1 | [#268](https://github.com/MarulaHQ/marula-core/issues/268) | The install record is written, read back and adopted explicitly. |
| 2 | [#283](https://github.com/MarulaHQ/marula-core/issues/283) | The shell, states and screen layouts are agreed. |
| 3 | [#284](https://github.com/MarulaHQ/marula-core/issues/284) | The five-section grammar, flags, streams and exit codes are agreed. |
| 4 | [#101](https://github.com/MarulaHQ/marula-core/issues/101) | A release verifies its tag before publishing. |
| 5 | [#107](https://github.com/MarulaHQ/marula-core/issues/107) | `install --apply` and `update` both keep the shape and values. |
| 6 | [#278](https://github.com/MarulaHQ/marula-core/issues/278) | A published release drives the update check and the image plan. |
| 7 | [#108](https://github.com/MarulaHQ/marula-core/issues/108) | A mirror can replace the third-party images with pinned digests. |
| 8 | [#183](https://github.com/MarulaHQ/marula-core/issues/183) | The Homebrew formula and cask install the CLI and the client. |
| 9 | [#184](https://github.com/MarulaHQ/marula-core/issues/184) | The apt repository is signed and installs the CLI. |
| 10 | [#185](https://github.com/MarulaHQ/marula-core/issues/185) | The dnf repository is signed and installs the CLI. |
| 11 | [#186](https://github.com/MarulaHQ/marula-core/issues/186) | The winget manifests install the CLI and the client. |
| 12 | [#187](https://github.com/MarulaHQ/marula-core/issues/187) | Windows Server has a tested path or an explicit client-only ruling. |
| 13 | [#95](https://github.com/MarulaHQ/marula-core/issues/95) | The x86_64 macOS build returns when the runners can carry it. |

### Stage 2 — verbs and packaging

| Order | Issue | Closes when |
|---|---|---|
| 14 | [#269](https://github.com/MarulaHQ/marula-core/issues/269) | `marula repair` restores a declared install without changing it. |
| 15 | [#270](https://github.com/MarulaHQ/marula-core/issues/270) | `marula reconfigure` changes a live install through a reviewed diff. |
| 16 | [#271](https://github.com/MarulaHQ/marula-core/issues/271) | `marula uninstall` removes an instance in tiers without guessing ownership. |
| 17 | [#112](https://github.com/MarulaHQ/marula-core/issues/112) | The clean-host hardened-image measurement is written down. |
| 18 | [#188](https://github.com/MarulaHQ/marula-core/issues/188) | The first desktop client release is downloadable on each platform. |

### Stage 3 — screens and channel

| Order | Issue | Closes when |
|---|---|---|
| 19 | [#272](https://github.com/MarulaHQ/marula-core/issues/272) | The app opens on the existing instance, with repair and reconfigure. |
| 20 | [#273](https://github.com/MarulaHQ/marula-core/issues/273) | The uninstall review names every file, volume and image. |
| 21 | [#280](https://github.com/MarulaHQ/marula-core/issues/280) | Update is the fourth action and a stale app refuses to write. |
| 22 | [#281](https://github.com/MarulaHQ/marula-core/issues/281) | The installer can check a signed channel without a hand-copied manifest. |
| 23 | [#274](https://github.com/MarulaHQ/marula-core/issues/274) | Removing the installer or desktop client never removes an instance. |

### Stage 4 — the gates

| Order | Issue | Closes when |
|---|---|---|
| 24 | [#275](https://github.com/MarulaHQ/marula-core/issues/275) | The repair, reconfigure and removal pages are published. |
| 25 | [#276](https://github.com/MarulaHQ/marula-core/issues/276) | Update, repair, reconfigure and uninstall pass on a real host. |
| 26 | [#189](https://github.com/MarulaHQ/marula-core/issues/189) | Every install path passes on the host it targets. |

### Signing posture

Code signing is deferred until the certificates are affordable. [#93](https://github.com/MarulaHQ/marula-core/issues/93) is not a child of [#182](https://github.com/MarulaHQ/marula-core/issues/182) and does not gate it. The first desktop release ships unsigned with the warning documented in its release note and on the install page, and [#189](https://github.com/MarulaHQ/marula-core/issues/189) tests that posture. Signing is added later without changing the install paths.

### When each epic closes

- **[#267](https://github.com/MarulaHQ/marula-core/issues/267)** closes after [#268](https://github.com/MarulaHQ/marula-core/issues/268)–[#273](https://github.com/MarulaHQ/marula-core/issues/273), [#275](https://github.com/MarulaHQ/marula-core/issues/275), [#276](https://github.com/MarulaHQ/marula-core/issues/276), [#280](https://github.com/MarulaHQ/marula-core/issues/280), [#283](https://github.com/MarulaHQ/marula-core/issues/283) and [#284](https://github.com/MarulaHQ/marula-core/issues/284). It also needs [#107](https://github.com/MarulaHQ/marula-core/issues/107) and [#278](https://github.com/MarulaHQ/marula-core/issues/278) from the install programme for the update screen and the lifecycle E2E. It can close before [#182](https://github.com/MarulaHQ/marula-core/issues/182).
- **[#182](https://github.com/MarulaHQ/marula-core/issues/182)** closes after every open child: [#95](https://github.com/MarulaHQ/marula-core/issues/95), [#101](https://github.com/MarulaHQ/marula-core/issues/101), [#107](https://github.com/MarulaHQ/marula-core/issues/107), [#108](https://github.com/MarulaHQ/marula-core/issues/108), [#112](https://github.com/MarulaHQ/marula-core/issues/112), [#183](https://github.com/MarulaHQ/marula-core/issues/183)–[#189](https://github.com/MarulaHQ/marula-core/issues/189), [#274](https://github.com/MarulaHQ/marula-core/issues/274), [#278](https://github.com/MarulaHQ/marula-core/issues/278) and [#281](https://github.com/MarulaHQ/marula-core/issues/281). The remaining long poles are the x86_64 macOS runner ([#95](https://github.com/MarulaHQ/marula-core/issues/95)), the first desktop release ([#188](https://github.com/MarulaHQ/marula-core/issues/188)) and the final host matrix ([#189](https://github.com/MarulaHQ/marula-core/issues/189)).

## Not in scope

- Removing Docker, the host operating system, a Kubernetes release (Helm owns that) or a cloud install (Terraform owns that).
- Moving data between shapes or hosts. Reconfigure can change a shape; it does not migrate a database.
- A backup scheduler. The removal flow offers the documented dump and stops when it fails.
- Automatic installation without a person's confirmation, or a cohort and telemetry system.

## References

- [ADR 0037](adr/0037-install-lifecycle.md): the record, the four acts and the removal target.
- [`install.md`](install.md): the install path, upgrades and backups.
- [`update.md`](update.md): the signed update engine and what a rollback restores.
- [#182](https://github.com/MarulaHQ/marula-core/issues/182): the install programme, from one line to a package.
- [#267](https://github.com/MarulaHQ/marula-core/issues/267): the lifecycle epic.
