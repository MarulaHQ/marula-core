# ADR 0037: The install lifecycle and its record

Date: 2026-12-10 · Status: Accepted · Issues: [#267], [#268]

## Context

The installer has one direction. `marula install` plans and applies a stack, `marula update` applies a signed release and `marula doctor` reports health. There is no record of what the install owns, no repair, no supported reconfigure and no removal. An operator who needs any of those either walks the first-run wizard again or edits Compose by hand.

Three things make the gap expensive to close later:

1. **The files are written by different paths.** `marula.env`, the restart overlay and the image overlay come from a plan; `VERSION` comes from update. Nothing names the set, so repair and removal have to guess.
2. **The target interface has four verbs.** ADR 0026 defines `detect`, `plan`, `apply` and `status` and says there are no more. Removal is not a plan that writes, and adding a fifth verb to the same trait would make every target pretend it can remove a stack it does not own.
3. **Update is not repair or reconfigure.** An update changes the version and the images while keeping the answers. A repair restores the answers without changing them. A reconfigure changes the answers. Treating them as one act is how a value gets reset silently.

## Decision

### 1. An install is a record

`<dir>/install.json` is the object every act reads. It holds:

- `schema_version`
- profile, target and version
- image source and restart policy
- the Compose project and the Compose file the install runs
- the files the install owns, each with a SHA-256

It holds no secret value. It is written owner-only (`0600` on Unix), for the same reason `marula.env` is: a hash must not be readable by someone who cannot read the file it hashes.

The record is the **last** step of a successful plan. A failed apply never leaves a record that claims a healthy install. An update writes the record through the same plan and includes it in the backup it takes before applying.

An install with no record is **adopted**, never guessed. The installer reads `marula.env` and `VERSION`, names the profile and version it inferred, and asks before writing. A file carrying both the demo and all-in-one markers is refused.

The record can prove that a file changed. It cannot reconstruct a deleted secret. A missing `marula.env` is a restore-from-backup problem, because the existing Postgres volume holds a password the plan cannot know.

### 2. Four acts, one safety contract

- **Update** changes the version and the images, and keeps the shape and the values.
- **Repair** converges to the record. It restores missing generated files, starts missing services, and does not change a value, rotate a secret, change the version or delete data.
- **Reconfigure** changes recorded values through a diff. It names the effect of each change, backs the env file up, applies, and runs the doctor.
- **Remove** has two reach levels: services only, keeping data and configuration; or `--purge`, which also removes this install's volumes, owned files and backups.

Every act plans before it applies, names every resource, refuses when ownership is not proved, allows one operation at a time, stops on failure with the step named, and ends with a receipt.

### 3. Removal is its own target interface

A `RemovalTarget` owns `plan_removal` and `apply_removal`. `DeploymentTarget` keeps the four verbs ADR 0026 gave it. Compose is the first `RemovalTarget`. A Kubernetes or cloud target returns a refusal that names the owner of the act (Helm, Terraform) rather than pretending to remove a release it did not create.

Ownership is read from Compose labels: `com.docker.compose.project`, `com.docker.compose.project.working_dir` and the volume labels. A resource that does not match is named and refused. There is no `docker system prune`, no broad volume prune and no `down --volumes` shortcut.

### 4. The release path stays in the install programme

The release manifest, the image digests and the signed update channel belong to the install programme ([#182]). The lifecycle epic ([#267]) owns the record, the three maintenance verbs and the app and CLI surfaces. The update screen sits in the lifecycle epic, on top of the release path.

This is a boundary, not a second updater. `marula install --apply` remains the bundle path when there is no signed manifest; `marula update` remains the signed path.

### 5. The surfaces share one language

The app's lifecycle screens follow the contract in [#283]. The CLI's verbs follow the output grammar in [#284]. They render the same plan and the same refusals, so a person who learns one can read the other.

## Consequences

- A repair can name the file it will restore and the file it will not overwrite.
- A removal can list the volumes it will keep before it removes a container.
- A stale record is detectable without reading a secret.
- The record adds one file to the install and one entry to the update backup.
- A target that cannot remove has to say so, rather than growing a partial implementation.
- An install from before this decision is adopted once, explicitly; no migration writes a record silently.

## Alternatives rejected

| Option | Why not |
|---|---|
| Re-run `install --apply` as repair | It re-plans from the host and the defaults, so it can change the shape and reset values. A repair that changes something is not a repair. |
| Put `remove` on `DeploymentTarget` | Every target would need a partial implementation, and the trait would stop meaning "a place Marula can be installed". |
| Store the secrets in the record | A second copy of the eight values is a second thing to leak, and the record would stop being safe to read. |
| `docker compose down -v` for removal | It deletes every volume the file names, including one an operator did not mean to give up, and it cannot prove the project is ours. |
| Treat update, repair and reconfigure as one verb | The three have different answers to "what may change". Collapsing them is how a value gets reset without a person seeing it. |
