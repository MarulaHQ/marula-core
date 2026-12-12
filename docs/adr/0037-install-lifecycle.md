# ADR 0037: Install record and lifecycle

Date: 2026-12-10 · Status: Accepted · Issues: [#267], [#268]

## Context

The installer can create and update an install. It can check the result. It cannot repair, reconfigure or remove one, and it does not record what an install owns. Repair and removal therefore have to guess which files and volumes belong to it.

ADR 0026 gives `DeploymentTarget` four verbs: detect, plan, apply and status. Removal is not a write plan, so it does not fit that interface.

## Decision

### 1. The install record

`<dir>/install.json` stores:

- the profile, target and version,
- the image source and restart policy,
- the Compose project and Compose file,
- each owned file, with its SHA-256.

It stores no secret values. On Unix it is owner-only (`0600`).

The record is the last step of a successful plan, after the stack starts. An update backs it up. A rollback removes it if it did not exist before.

An install with no record is adopted, not guessed. The CLI reads `marula.env` and `VERSION`, infers what it can, and writes the record as part of the next `install --apply`. It does not ask a separate confirmation question first. An env file with no shape marker cannot distinguish split from a legacy demo, so the CLI refuses and asks for `--profile`. An explicit adoption confirmation is deferred to [#268]. A file with both the demo and all-in-one markers is refused.

The record can show that a file changed. It cannot rebuild a deleted secret. A missing `marula.env` has to come from a backup.

### 2. Four acts

- **Update** changes the version and images. It keeps the shape and the values, except a deliberate `--set NAME=value`. It does not change the shape.
- **Repair** restores missing files and services. It changes no value, rotates no secret, changes no version and deletes no data.
- **Reconfigure** changes values through a reviewed diff. It names what each change does and when it takes effect.
- **Remove** has two levels. The default removes services and keeps data and configuration. `--purge` also removes this install's volumes, owned files and backups.

Every act plans first. It names each resource, refuses when ownership is unclear, runs one operation at a time, stops on failure with the step named, and writes a receipt.

### 3. Removal

Removal gets its own `RemovalTarget` interface: `plan_removal` and `apply_removal`. `DeploymentTarget` keeps its four verbs.

Compose implements removal first. A Kubernetes or cloud target refuses and names the owner of the act.

Ownership comes from Compose labels: the project, the working directory and the volume labels. A resource that does not match is named and refused. There is no broad prune and no `down --volumes` shortcut.

### 4. Work boundaries

The release manifest, image digests and signed update channel belong to the install programme ([#182]). The record, the three maintenance verbs and the app and CLI surfaces belong to the lifecycle epic ([#267]).

`marula install --apply` stays the bundle path. `marula update` stays the signed path.

### 5. Surfaces

The app screens follow [#283]. The CLI output follows [#284]. Both render the same plan and the same refusals.

## Consequences

- Repair can name the file it will restore and the file it will leave.
- Remove can list the volumes it will keep before it removes a container.
- A stale record can be detected without reading a secret.
- An install gains one file, and an update adds one backup entry.
- A target that cannot remove has to say so.
- An install from before this decision is adopted once, without a separate confirmation prompt. The prompt is deferred to [#268].

## Alternatives

| Option | Why not |
|---|---|
| Use `install --apply` as repair | It plans from the host and the defaults. It can change the shape and reset values. |
| Add `remove` to `DeploymentTarget` | Every target would need a partial implementation. |
| Store secrets in the record | That is a second copy of the eight values, and a second thing to leak. |
| Use `docker compose down -v` | It deletes every volume the file names, and it cannot prove the project is ours. |
| Treat update, repair and reconfigure as one verb | They allow different changes. |

[#182]: https://github.com/MarulaHQ/marula-core/issues/182
[#267]: https://github.com/MarulaHQ/marula-core/issues/267
[#268]: https://github.com/MarulaHQ/marula-core/issues/268
[#283]: https://github.com/MarulaHQ/marula-core/issues/283
[#284]: https://github.com/MarulaHQ/marula-core/issues/284
