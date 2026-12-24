//! marula-core-cli — the operator entrypoint for Marula's background
//! services.
//!
//! Purpose: wrap the operational tasks self-hosters need — applying
//! database migrations and launching the worker service with
//! environment-driven config identical to their standalone binaries, the
//! upgrade preflight (U6), and the upgrade-fixture manifest emitter (U7).
//!
//! Non-purpose: no server runtime code of its own (it orchestrates, it does
//! not implement), no interactive setup wizard yet (later Stage 0 work),
//! and no `dev` harness command until apps/web exists to serve.

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use marula_core_cli::install::grammar::{self, Document, Output};
use marula_core_cli::{
    attachments, data, deploy, fixture, install, secret_rewrap, update, upgrade,
};

mod tls_apply;
use tokio::sync::watch;

/// Database URL default mirroring `core_api::config::Config` so bare
/// `marula migrate` works against the dev compose stack.
const DEFAULT_DATABASE_URL: &str = "postgres://marula_app:marula_app@localhost:15432/marula";

#[derive(Debug, Parser)]
#[command(name = "marula", version, about = "Marula PSA operations CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Keep the result and drop progress lines.
    #[arg(long, global = true)]
    quiet: bool,
    /// Add the descriptor field and file paths beside the human output.
    #[arg(long, global = true)]
    verbose: bool,
    /// Never colour failure and warning words.
    #[arg(long = "no-color", global = true)]
    no_color: bool,
    /// Show diagnostic detail after a failure.
    #[arg(long, global = true)]
    debug: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Report what is installed here and whether it is healthy (lifecycle
    /// issue #284). Read-only: it reads the record, asks Compose what runs and
    /// compares that with the recorded shape. `--json` prints one stable
    /// object.
    #[command(
        before_help = "Examples:\n  marula status --dir /srv/marula\n  marula status --dir /srv/marula --json",
        after_help = "Exit codes: 0 success or nothing to do; 1 the act ran and failed; 2 refused before writing; 3 the act ran and needs a person.\n\nWhat this will not do: write a file, change a service, or make a network call.\n\nDocs: https://getmarula.com/docs"
    )]
    Status {
        /// Directory holding the install record.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// Print one stable JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Apply pending database migrations, then exit.
    Migrate,
    /// Run the outbox→Redis relay worker with its /healthz endpoint.
    ServeWorker,
    /// Upgrade preflight + fixture tooling (policy §5/§8).
    Upgrade {
        /// Run the offline preflight: scan the customization manifest (and,
        /// when given, a database copy) for deprecated-construct touchpoints.
        #[arg(long)]
        check: bool,
        /// Path to the U5 customization manifest JSON to analyze.
        #[arg(long, requires = "check")]
        manifest: Option<std::path::PathBuf>,
        /// Path to the deprecation registry (defaults to ./deprecations.json).
        #[arg(long, requires = "check")]
        registry: Option<std::path::PathBuf>,
        /// Optional database copy URL for the second preflight leg.
        #[arg(long, requires = "check")]
        database_url: Option<String>,
    },
    /// Upgrade-fixture tooling (U7) — hidden support for fixture capture.
    #[command(hide = true)]
    Fixture {
        /// Emit the org's customization manifest (U5 envelope) as JSON.
        #[arg(long)]
        manifest: bool,
        /// Org to emit the manifest for.
        #[arg(long)]
        org_id: uuid::Uuid,
        /// Write to this path instead of stdout.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// The demo tier: a one-box install with a seeded organisation, for showing
    /// the product to somebody. `marula install --profile demo --apply` creates
    /// one; this command resets it between showings.
    Demo {
        #[command(subcommand)]
        action: DemoAction,
    },
    /// Seed the deterministic demo org (the private build tracker DX1). Dev-only: refuses
    /// unless MARULA_DEV_TOOLS=1.
    SeedDemo {
        /// Wipe the demo org (if present) and reseed from scratch.
        #[arg(long)]
        force: bool,
    },
    /// Operator signing-key management (Wave 19 lane 2, ADR 0009
    /// rotation semantics, docs/reference/plugin-signing-rotation-runbook.md).
    PluginKey {
        #[command(subcommand)]
        action: PluginKeyAction,
    },
    /// Deployment descriptor tooling (Wave 49 lane R7): the interface a
    /// commercial control plane consumes. Emits the machine-readable
    /// descriptor and keeps the checked-in profile files in step with it.
    Deploy {
        #[command(subcommand)]
        action: DeployAction,
    },
    /// Internal transport TLS: generate the CA and leaves for the internal
    /// services, rotate the leaves, and prove a live link negotiated the hybrid
    /// group. No service reads these files yet.
    Tls {
        #[command(subcommand)]
        action: TlsAction,
    },
    /// Data lifecycle: the tenant erasure verb (docs/reference/data-lifecycle.md).
    /// There is no HTTP surface for this on purpose; an erasure is an operator
    /// decision with a receipt.
    Data {
        #[command(subcommand)]
        action: DataAction,
    },
    /// Stored-object maintenance. The verdict backfill is the pass an install
    /// runs BEFORE it turns a scanner on, so files stored without a scan are
    /// not locked out of every download door (Wave 55, follow-up F30).
    Attachments {
        #[command(subcommand)]
        action: AttachmentAction,
    },
    /// Install Marula on this machine (Wave 60 lane W60-2). Prints the plan by
    /// default; `--apply` writes the env file and starts the stack, and returns
    /// only when the profile's healthchecks pass. On a directory that already
    /// holds an install, the plan keeps its shape, values and image choices
    /// unless a flag says otherwise.
    Install {
        /// Profile to install. Default: the shape this host fits.
        #[arg(long)]
        profile: Option<String>,
        /// Print the plan and write nothing (the default).
        #[arg(long)]
        dry_run: bool,
        /// Execute the plan.
        #[arg(long)]
        apply: bool,
        /// Where the deployment's files go.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// Override a lever: NAME=value (repeatable).
        #[arg(long = "set", value_name = "NAME=value")]
        set: Vec<String>,
        /// Compose file to run.
        #[arg(long, default_value = "deploy/docker-compose.yml")]
        compose_file: std::path::PathBuf,
        /// Declare this host's memory when the platform publishes no reading
        /// (the same value MARULA_HOST_MEMORY_MB carries).
        #[arg(long)]
        memory_mb: Option<u32>,
        /// Where the application images come from: `build` compiles this
        /// checkout, `registry` pulls the release's images by digest. Default:
        /// what the install already uses, or `build` for a new install.
        #[arg(long, value_name = "build|registry")]
        images: Option<String>,
        /// Registry prefix for `--images registry`, e.g.
        /// `ghcr.io/marulahq/marula`. Each service is `<prefix>-<service>`.
        #[arg(long)]
        image_base: Option<String>,
        /// Pin one service to a digest: `service=sha256:...` (repeatable).
        #[arg(long = "image-digest", value_name = "service=sha256:...")]
        image_digest: Vec<String>,
        /// The release bundle's `release.json`, whose `images` map carries one
        /// digest per service. Defaults to `release.json` beside --dir, then the
        /// working directory, so a released bundle describes itself.
        #[arg(long, value_name = "release.json")]
        image_manifest: Option<std::path::PathBuf>,
        /// What the long-running services do after an exit:
        /// `unless-stopped`, `always` or `no`. Default: what the install
        /// already uses, or `unless-stopped` for a new install.
        #[arg(long, value_name = "unless-stopped|always|no")]
        restart: Option<String>,
        /// Serve the wizard over loopback instead of printing the plan. This is
        /// the browser fallback; the native installer app is the primary, and
        /// both render the same front-end (ADR 0027).
        #[arg(long)]
        ui: bool,
        /// Port the wizard binds. `0` asks the OS for a free one.
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// The built front-end the wizard serves.
        #[arg(long, default_value = "apps/installer/dist")]
        ui_dir: std::path::PathBuf,
        /// Do not open a browser when `--ui` starts.
        #[arg(long)]
        no_open: bool,
        /// Plan a shape this machine cannot carry. The plan runs, and it names
        /// the floors it misses; nothing stops the stack starting and failing
        /// under load later. A developer install only.
        #[arg(long)]
        allow_unfit: bool,
    },
    /// Update Marula from a signed release (Wave 60 lane W60-5). `--check`
    /// prints whether a newer release exists and what it fixes; `--apply`
    /// backs the install up, applies the release through the same target,
    /// verifies, and rolls the files back if either step fails.
    #[command(
        before_help = "Examples:\n  marula update --check --manifest release.json\n  marula update --apply --manifest release.json --release ./marula-0.4.0-linux-x64 --dir /srv/marula",
        after_help = "Exit codes: 0 success or nothing to do; 1 the act ran and failed; 2 refused before writing; 3 the act ran and needs a person.\n\nWhat this will not do: fetch an archive, change the shape, or apply an unsigned release.\n\nDocs: https://getmarula.com/docs"
    )]
    Update {
        /// Ask what is available; change nothing.
        #[arg(long)]
        check: bool,
        /// Apply the update. Refused without a signature and a trusted key.
        #[arg(long)]
        apply: bool,
        /// The signed release document the release publishes (`release.json`,
        /// and its `.sig` beside it). Pass this, or `--channel`.
        #[arg(long)]
        manifest: Option<std::path::PathBuf>,
        /// Fetch the signed channel document instead of reading a file. Only
        /// with `--check`: an update still applies an unpacked `--release`
        /// directory's compose files and images.
        #[arg(long)]
        channel: Option<String>,
        /// The channel's base URL. Defaults to the project's installer channel;
        /// a mirror or a test names its own.
        #[arg(long = "channel-url", value_name = "URL")]
        channel_url: Option<String>,
        /// The shape this install is. Default: the shape `install.json`
        /// records, or the one `marula.env` names. Required when a legacy
        /// install carries neither, because split and demo look alike.
        #[arg(long)]
        profile: Option<String>,
        /// Detached signature over the manifest's bytes (hex).
        #[arg(long)]
        signature: Option<std::path::PathBuf>,
        /// Trust material: an `allowed_signers` file for an OpenSSH signature,
        /// or an ed25519 public key in hex (repeatable).
        #[arg(long = "key")]
        key: Vec<std::path::PathBuf>,
        /// Optional ML-DSA-65 trust anchor (`release-keys/mldsa65.pub`). When
        /// given, the detached ML-DSA-65 signature (`--mldsa-signature` or
        /// `release.json.mldsa`) is required and verified.
        #[arg(long = "mldsa-key")]
        mldsa_key: Vec<std::path::PathBuf>,
        /// Detached ML-DSA-65 signature over the manifest's bytes. Defaults to
        /// `<manifest>.mldsa` when `--mldsa-key` is given.
        #[arg(long = "mldsa-signature")]
        mldsa_signature: Option<std::path::PathBuf>,
        /// The identity line an OpenSSH signature names.
        #[arg(long, default_value = "releases@getmarula.com")]
        identity: String,
        /// Directory holding the install.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// The unpacked release directory this update applies: its compose files
        /// and its `release.json` image digests, which is what makes a registry
        /// install pull the new release instead of building it. Unpack the
        /// release archive and point this at the directory it made.
        #[arg(long)]
        release: Option<std::path::PathBuf>,
        /// Compose file the install runs. Default: `deploy/docker-compose.yml`
        /// inside `--release` when one is given, otherwise the path beside the
        /// install.
        #[arg(long)]
        compose_file: Option<std::path::PathBuf>,
        /// Change one value during the update: NAME=value (repeatable). The
        /// update keeps every other value the install already holds.
        #[arg(long = "set", value_name = "NAME=value")]
        set: Vec<String>,
        /// Report the host floors as waived instead of failing on them. The
        /// same waiver install, doctor, reconfigure and repair take.
        #[arg(long)]
        allow_unfit: bool,
        /// Print one stable JSON object instead of the human sections.
        #[arg(long)]
        json: bool,
        /// Plan the update without applying it.
        #[arg(long)]
        dry_run: bool,
        /// Print the numbered plan without the surrounding prose.
        #[arg(long)]
        plan: bool,
    },
    /// Verify a release bundle before anything executes it (Wave 60 lane
    /// W60-5).
    Artifact {
        #[command(subcommand)]
        action: ArtifactAction,
    },
    /// Check this machine and the install on it against the descriptor (Wave
    /// 60 lane W60-2). Exits non-zero when a check fails.
    Doctor {
        /// Profile the install claims to be. Default: the shape `install.json`
        /// records, or the shape this host fits when there is no record.
        #[arg(long)]
        profile: Option<String>,
        /// Directory holding `marula.env`.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// Compose file the install runs, for the running-services line.
        #[arg(long, default_value = "deploy/docker-compose.yml")]
        compose_file: std::path::PathBuf,
        /// Declare this host's memory when the platform publishes no reading.
        #[arg(long)]
        memory_mb: Option<u32>,
        /// Check everything except the host floors. A CI host or a deliberately
        /// undersized box still gets the other checks, and the floors line says
        /// it was waived rather than passing silently.
        #[arg(long)]
        allow_unfit: bool,
    },
    /// Change values in a live install through a reviewed diff (lifecycle
    /// issue #270). Prints added, changed and removed values with the effect of
    /// each one; `--apply` backs `marula.env` up, writes it, starts the stack
    /// and runs the doctor.
    #[command(
        before_help = "Examples:\n  marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090\n  marula reconfigure --dir /srv/marula --profile all-in-one --apply",
        after_help = "Exit codes: 0 success or nothing to do; 1 the act ran and failed; 2 refused before writing; 3 the act ran and needs a person.\n\nWhat this will not do: migrate data between shapes, change the version, or edit a file the record does not own.\n\nDocs: https://getmarula.com/docs"
    )]
    Reconfigure {
        /// Directory holding the install record.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// Change one value: NAME=value (repeatable).
        #[arg(long = "set", value_name = "NAME=value")]
        set: Vec<String>,
        /// The shape to move to. Default: the shape the record names.
        #[arg(long)]
        profile: Option<String>,
        /// Execute the diff.
        #[arg(long)]
        apply: bool,
        /// Print the plan and write nothing (the default).
        #[arg(long)]
        dry_run: bool,
        /// Print the numbered steps without the surrounding prose.
        #[arg(long)]
        plan: bool,
        /// Print one stable JSON object.
        #[arg(long)]
        json: bool,
        /// Plan a shape this host's floors forbid. A developer install only.
        #[arg(long)]
        allow_unfit: bool,
    },
    /// Converge a recorded install back to health (lifecycle issue #269).
    /// Prints the plan by default; `--apply` restores missing generated files,
    /// starts services that are down, and runs the doctor. It never changes a
    /// value, rotates a secret, changes the version or deletes data.
    #[command(
        before_help = "Examples:\n  marula repair --dir /srv/marula\n  marula repair --dir /srv/marula --apply",
        after_help = "Exit codes: 0 success or nothing to do; 1 the act ran and failed; 2 refused before writing; 3 the act ran and needs a person.\n\nWhat this will not do: change a value, rotate a secret, change the version, or delete data.\n\nDocs: https://getmarula.com/docs"
    )]
    Repair {
        /// Directory holding the install record.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// Execute the plan.
        #[arg(long)]
        apply: bool,
        /// Print the plan and write nothing (the default).
        #[arg(long)]
        dry_run: bool,
        /// Print the numbered plan without the surrounding prose.
        #[arg(long)]
        plan: bool,
        /// Print one stable JSON object.
        #[arg(long)]
        json: bool,
        /// Restore the files the record owns from a backup directory. The only
        /// way repair overwrites a file that drifted.
        #[arg(long = "restore-files")]
        restore_files: bool,
        /// The backup directory `--restore-files` reads.
        #[arg(long, value_name = "DIR")]
        from: Option<std::path::PathBuf>,
        /// Confirm a restore without the interactive prompt.
        #[arg(long)]
        yes: bool,
        /// Refuse rather than prompt when a person is needed.
        #[arg(long = "no-input")]
        no_input: bool,
        /// Report the host floors as waived instead of failing on them. The
        /// same waiver install and doctor take, for a deliberately undersized
        /// host whose other checks should still run.
        #[arg(long)]
        allow_unfit: bool,
    },
    /// Remove an install in tiers (lifecycle issue #271).
    /// The default removes the containers and network and keeps the volumes,
    /// the env file, the overlays, `VERSION`, the record and `backups/`.
    /// `--purge` also removes this install's volumes, owned files and backups,
    /// after a typed confirmation and a backup. Prints the plan by default.
    #[command(
        before_help = "Examples:\n  marula uninstall --dir /srv/marula\n  marula uninstall --dir /srv/marula --apply\n  marula uninstall --dir /srv/marula --purge --apply",
        after_help = "Exit codes: 0 success or nothing to do; 1 the act ran and failed; 2 refused before writing; 3 the act ran and needs a person.\n\nWhat this will never do: prune broadly, remove a resource whose Compose labels are not this install's, or delete a volume by name alone.\n\nDocs: https://getmarula.com/docs"
    )]
    Uninstall {
        /// Directory holding the install record.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// Execute the plan.
        #[arg(long)]
        apply: bool,
        /// Print the plan and remove nothing (the default).
        #[arg(long)]
        dry_run: bool,
        /// Print the numbered plan with its notes and manual items. With
        /// --apply the receipt is printed instead, because the run says what
        /// it did.
        #[arg(long)]
        plan: bool,
        /// Print one stable JSON object.
        #[arg(long)]
        json: bool,
        /// Also remove this install's volumes, owned files and earlier backups.
        #[arg(long)]
        purge: bool,
        /// Also remove the images the record pins, by digest.
        #[arg(long = "remove-images")]
        remove_images: bool,
        /// Confirm a purge without the interactive prompt.
        #[arg(long)]
        yes: bool,
        /// The install directory's basename, typed, as the scriptable form of
        /// the destructive confirmation. `--yes` remains the older form.
        #[arg(long, value_name = "NAME")]
        confirm: Option<String>,
        /// Refuse rather than prompt when a person is needed.
        #[arg(long = "no-input")]
        no_input: bool,
        /// Purge without a database dump and an env copy.
        #[arg(long = "no-backup")]
        no_backup: bool,
        /// Write the receipt here instead of stdout.
        #[arg(long, value_name = "PATH")]
        receipt: Option<std::path::PathBuf>,
    },
}

/// Artifact verification and signing verbs.
#[derive(Debug, Subcommand)]
enum ArtifactAction {
    /// Verify a signed `SHA256SUMS` and every file it names.
    Verify {
        /// The checksum file shipped beside the bundle.
        #[arg(long)]
        sums: std::path::PathBuf,
        /// Detached signature over the sums file: an OpenSSH signature (as the
        /// release pipeline produces) or hex ed25519.
        #[arg(long)]
        signature: Option<std::path::PathBuf>,
        /// Trust material: an `allowed_signers` file for an OpenSSH signature,
        /// or an ed25519 public key in hex (repeatable).
        #[arg(long = "key")]
        key: Vec<std::path::PathBuf>,
        /// Optional ML-DSA-65 trust anchor (`release-keys/mldsa65.pub`). When
        /// given, the detached ML-DSA-65 signature (`--mldsa-signature` or
        /// `<sums>.mldsa`) is required and verified; a missing or malformed
        /// signature refuses.
        #[arg(long = "mldsa-key")]
        mldsa_key: Vec<std::path::PathBuf>,
        /// Detached ML-DSA-65 signature over the sums file. Defaults to
        /// `<sums>.mldsa` when `--mldsa-key` is given.
        #[arg(long = "mldsa-signature")]
        mldsa_signature: Option<std::path::PathBuf>,
        /// The identity line an OpenSSH signature names.
        #[arg(long, default_value = "releases@getmarula.com")]
        identity: String,
        /// Directory the checksum paths are relative to.
        #[arg(long, default_value = ".")]
        root: std::path::PathBuf,
    },
    /// Print the SHA-256 of one file, as `SHA256SUMS` writes it.
    Checksum { file: std::path::PathBuf },
    /// Generate an ML-DSA-65 signing key. Writes the secret seed to `--out`
    /// (mode 0600, refuses to overwrite) and prints or writes the public key.
    Keygen {
        /// Path for the secret key seed. Keep it offline; production keys live
        /// only in release secrets.
        #[arg(long)]
        out: std::path::PathBuf,
        /// Path for the public key (`mldsa65:<hex>`). Printed to stdout when
        /// omitted.
        #[arg(long = "public-out")]
        public_out: Option<std::path::PathBuf>,
    },
    /// Sign a file's exact bytes with ML-DSA-65, writing a detached signature.
    Sign {
        /// Secret key file (32-byte seed or expanded private key).
        #[arg(long)]
        key: std::path::PathBuf,
        /// File to sign.
        #[arg(long)]
        input: std::path::PathBuf,
        /// Detached signature output path. Defaults to `<input>.mldsa`.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Sign a plugin catalog's v2 registry statement with ML-DSA-65. Prints
    /// the signature hex, or writes it to `--out`.
    SignStatement {
        /// Secret key file (32-byte seed or expanded private key).
        #[arg(long)]
        key: std::path::PathBuf,
        /// Catalog JSON whose `artifact.digest` and `manifest` are bound.
        #[arg(long)]
        catalog: Option<std::path::PathBuf>,
        /// Artifact sha256 hex when not reading a catalog.
        #[arg(long = "artifact-digest")]
        artifact_digest: Option<String>,
        /// Canonical manifest sha256 hex when not reading a catalog.
        #[arg(long = "manifest-sha256")]
        manifest_sha256: Option<String>,
        /// Write the hex signature here instead of stdout.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Verify a detached ML-DSA-65 signature over a file.
    VerifyMldsa {
        /// ML-DSA-65 public key file (`mldsa65:<hex>` or allowed-signers line).
        #[arg(long = "key", required = true)]
        key: Vec<std::path::PathBuf>,
        /// File whose exact bytes were signed.
        #[arg(long)]
        input: std::path::PathBuf,
        /// Detached ML-DSA-65 signature file.
        #[arg(long)]
        signature: std::path::PathBuf,
    },
}

/// Data-lifecycle verbs.
#[derive(Debug, Subcommand)]
enum DataAction {
    /// Erase one tenant: rows (via the org cascade), then objects, then a
    /// receipt. Prints the plan first; deletes nothing without --confirm.
    #[command(name = "purge-org")]
    PurgeOrg {
        /// The org to erase.
        #[arg(long)]
        org_id: uuid::Uuid,
        /// Who asked. Required to execute; recorded on the receipt.
        #[arg(long)]
        requested_by: Option<String>,
        /// Why, in your words. Recorded on the receipt.
        #[arg(long)]
        reason: Option<String>,
        /// The org's label, repeated back. Required to execute.
        #[arg(long)]
        confirm: Option<String>,
        /// Show what would be deleted and stop.
        #[arg(long)]
        dry_run: bool,
        /// Owner-role connection string (defaults to DATABASE_URL). The RLS app
        /// role cannot erase a tenant.
        #[arg(long)]
        database_url: Option<String>,
    },
    /// Rewrap stored at-rest ciphertexts from previous MARULA_SECRET_KEY
    /// generations to the active key after a rotation. Reads with the active
    /// key plus MARULA_SECRET_KEY_PREVIOUS; legacy ciphertexts and vault
    /// frames migrate to the envelope format.
    #[command(name = "rewrap-secrets")]
    RewrapSecrets {
        /// Report what would change and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// The changed-count the dry run reported. Required to write.
        #[arg(long)]
        confirm: Option<i64>,
        /// Rows fetched per query batch.
        #[arg(long, default_value_t = 200)]
        batch_size: i64,
        /// Owner-role connection string (defaults to DATABASE_URL). The RLS app
        /// role cannot read across organizations.
        #[arg(long)]
        database_url: Option<String>,
    },
}

/// Stored-object verbs.
#[derive(Debug, Subcommand)]
enum AttachmentAction {
    /// Give every stored object without an admission verdict one, by reading
    /// its bytes back and running them through the configured scanner. An
    /// object that already carries a verdict is never re-scanned, so a second
    /// run finds nothing. Run before enabling a scanner on an install that
    /// stored files without one (Wave 55, follow-up F30).
    #[command(name = "backfill-verdicts")]
    BackfillVerdicts {
        /// Report the plan and stop. Records nothing and scans nothing.
        #[arg(long)]
        dry_run: bool,
        /// The number of objects the dry run reported. Required to execute:
        /// the run re-counts first and refuses if the plan moved.
        #[arg(long)]
        confirm: Option<i64>,
        /// Restrict the walk to one org. The connection still has to be the
        /// deployment role: a narrowed walk is only a smaller plan.
        #[arg(long)]
        org_id: Option<uuid::Uuid>,
        /// Objects fetched per query batch.
        #[arg(long, default_value_t = core_api::scan_backfill::DEFAULT_BATCH)]
        batch_size: i64,
        /// Owner-role connection string (defaults to DATABASE_URL).
        #[arg(long)]
        database_url: Option<String>,
    },
}

/// Deployment-descriptor verbs.
#[derive(Debug, Subcommand)]
enum DeployAction {
    /// Emit the deploy descriptor: a human summary by default, the
    /// machine-readable JSON with `--json`.
    Describe {
        /// Emit the machine-readable JSON (the interface hq consumes).
        #[arg(long)]
        json: bool,
        /// Narrow the descriptor to one profile.
        #[arg(long)]
        profile: Option<String>,
        /// Probe this database for retrieval-mode satisfiability and the
        /// per-tenant embedding distribution. Defaults to `DATABASE_URL`;
        /// without either the descriptor reports `probe: not_run` instead of
        /// claiming the mode can run.
        #[arg(long)]
        database_url: Option<String>,
        /// Write to this path instead of stdout.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Regenerate `deploy/profiles/*.yaml` from the descriptor. A drift test
    /// in the crate fails when the checked-in copy falls behind.
    Profiles {
        #[arg(long, default_value = "deploy/profiles")]
        dir: std::path::PathBuf,
    },
}

/// Internal transport TLS verbs.
#[derive(Debug, Subcommand)]
enum TlsAction {
    /// Generate the internal root CA, one leaf per service in the internal
    /// service inventory, and the combined trust bundle.
    Init {
        /// Directory to write into. The default is gitignored.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Replace an existing root. Every leaf issued from the old root
        /// becomes untrusted, so this is never the default.
        #[arg(long)]
        force: bool,
        /// Explicitly confirm replacing a live root with `--force`. Prefer
        /// `marula tls ca rotate --stage` for a dual-trust rollover.
        #[arg(long, requires = "force")]
        replace_root: bool,
    },
    /// Show CA expiry and fingerprint, each leaf's expiry, verification and
    /// SAN drift, the bundle and rollover state. Exits non-zero on a failure.
    Status {
        /// Directory holding `ca.crt` and the service leaves.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
        /// Write the redacted status snapshot `<dir>/status/status.json` the
        /// API's certificate view reads without touching key material.
        #[arg(long)]
        write_snapshot: bool,
        /// Exit 0 even when the status reports a problem, after writing the
        /// snapshot. Used by installer steps that persist an unhealthy snapshot
        /// without turning publication into a health gate.
        #[arg(long)]
        allow_unhealthy: bool,
    },
    /// Reissue every leaf from the existing CA. The root and its key do not
    /// change. `--apply` copies the leaves through the one-shots, reloads or
    /// restarts each running service, proves the served leaf and rolls back
    /// the host generation on failure. `--dry-run` names every action first.
    Rotate {
        /// Directory holding `ca.crt` and `ca.key`.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Copy, reload/restart and verify the running compose services.
        #[arg(long)]
        apply: bool,
        /// Name every service and action without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Compose file the install runs (used with `--apply`).
        #[arg(long, default_value = "deploy/docker-compose.yml")]
        compose_file: std::path::PathBuf,
        /// Compose env file the install runs (used with `--apply`).
        #[arg(long, default_value = "marula.env")]
        env_file: std::path::PathBuf,
        /// Compose project name (used with `--apply`).
        #[arg(long, default_value = install::plan::COMPOSE_PROJECT)]
        project: String,
    },
    /// Renew leaves inside the window (default 30 days) or repair missing,
    /// expired or drifted leaves. Never replaces the CA. `--apply` copies and
    /// reloads the running services; a no-op writes nothing else.
    Renew {
        /// Directory holding `ca.crt` and `ca.key`.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Reissue when a leaf has fewer than this many days remaining.
        #[arg(long, default_value_t = core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)]
        within: i64,
        /// Copy, reload/restart and verify the running compose services when
        /// leaves were reissued or a due rollover committed.
        #[arg(long)]
        apply: bool,
        /// Show what a renewal would do without writing.
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = "deploy/docker-compose.yml")]
        compose_file: std::path::PathBuf,
        #[arg(long, default_value = "marula.env")]
        env_file: std::path::PathBuf,
        #[arg(long, default_value = install::plan::COMPOSE_PROJECT)]
        project: String,
    },
    /// Refresh the public staging directory the TLS copy one-shots mount.
    Sync {
        /// Directory holding `ca.crt` and `ca.key`.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
    },
    /// Stage or commit a replacement internal root CA with a dual-trust
    /// overlap window.
    Ca {
        #[command(subcommand)]
        action: CaAction,
    },
    /// Encrypt the active CA certificate and key to an offline backup file.
    Backup {
        /// Directory holding `ca.crt` and `ca.key`.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// File to write (created 0600).
        #[arg(long)]
        out: std::path::PathBuf,
        /// Read the passphrase from this file instead of
        /// `MARULA_TLS_BACKUP_PASSPHRASE`.
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
    },
    /// Reinstate a backed-up CA pair on a replacement host.
    Restore {
        /// Directory to restore into; must hold no CA yet.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Backup file written by `marula tls backup`.
        #[arg(long)]
        input: std::path::PathBuf,
        /// Read the passphrase from this file instead of
        /// `MARULA_TLS_BACKUP_PASSPHRASE`.
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
    },
    /// Read the append-only certificate lifecycle audit trail
    /// (`$TLS_DIR/audit.jsonl`). Safe metadata only: timestamps, action,
    /// generation, root fingerprint, actor, source, outcome and detail.
    Audit {
        /// Directory holding `audit.jsonl`.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Print the records as one JSON array.
        #[arg(long)]
        json: bool,
    },
    /// Negotiate a real TLS handshake and report the version, cipher and
    /// key-exchange group. Exits non-zero when the group is not hybrid.
    ///
    /// With `--link NAME` or `--all`, probe the named internal inventory
    /// link(s) with the process trust bundle: Postgres, PgBouncer, Valkey,
    /// Garage/S3, the four internal HTTP seams, and SMTP only when
    /// `SMTP_TLS_MODE` selects `starttls` or `implicit`. Each probe verifies
    /// the certificate against the bundle and checks the hybrid group; no
    /// credentials are sent.
    Probe {
        /// `host:port` to dial (omit when using `--link` or `--all`).
        #[arg(conflicts_with = "link")]
        target: Option<String>,
        /// SNI name to verify. Defaults to the host part of the target, which
        /// is what `verify-full` checks on a real internal link.
        #[arg(long)]
        servername: Option<String>,
        /// Protocol preamble: `postgres` (SSLRequest) or `smtp` (EHLO then
        /// STARTTLS). Everything else uses a bare handshake.
        #[arg(long, value_name = "postgres|smtp")]
        starttls: Option<String>,
        /// Trust bundle to verify the peer. Defaults to `SSL_CERT_FILE`, then
        /// `deploy/tls/bundle.crt`, then the container mount.
        #[arg(long)]
        ca: Option<std::path::PathBuf>,
        /// Probe one named internal link: postgres, pgbouncer, valkey (redis),
        /// garage (s3), core-api, worker, ollama, otel-collector or smtp.
        #[arg(long, value_name = "NAME", conflicts_with = "all")]
        link: Option<String>,
        /// Probe every configured internal link.
        #[arg(long, conflicts_with_all = ["target", "link"])]
        all: bool,
        /// Read link switches (`MARULA_POSTGRES_SSL`, `MARULA_REDIS_SSL`,
        /// `MARULA_S3_SSL`, `MARULA_HTTP_TLS`, `SMTP_*`, database URLs) from
        /// the install's Compose env file instead of the process environment.
        #[arg(long)]
        env_file: Option<std::path::PathBuf>,
        /// Per-link connect and I/O timeout in seconds.
        #[arg(long, default_value_t = 5)]
        timeout_secs: u64,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Root CA rollover verbs.
#[derive(Debug, Subcommand)]
enum CaAction {
    /// Replace the root through a dual-trust window: mint a new root, issue
    /// leaves from it, and bundle both roots until `--commit`.
    Rotate {
        /// Directory holding the CA and leaves.
        #[arg(long, default_value = core_tls::HOST_TLS_DIR)]
        dir: std::path::PathBuf,
        /// Mint the new root and leaves, keeping the old root trusted.
        #[arg(long)]
        stage: bool,
        /// Retire the old root and trust only the active root.
        #[arg(long)]
        commit: bool,
        /// Days both roots stay trusted after `--stage`.
        #[arg(long, default_value_t = core_tls::cert::DEFAULT_CA_OVERLAP_DAYS)]
        overlap_days: i64,
        /// Commit before the overlap has elapsed.
        #[arg(long)]
        force: bool,
    },
}

/// The rotation runbook, as CLI verbs (one step per rotation, never a
/// combined command — every state change is deliberate and printed).
#[derive(Debug, Subcommand)]
enum PluginKeyAction {
    /// List every registered signing key (the rotation state, with
    /// statuses — the roster the runbook starts and ends with).
    #[command(name = "list")]
    List,
    /// Register a public key as ACTIVE (a new key in the trust set).
    /// `--public-key` is a 64-hex ed25519 PUBLIC key or an
    /// `mldsa65:<3904 hex>` ML-DSA-65 public key — private keys never enter
    /// this surface.
    #[command(name = "add")]
    Add {
        /// Stable trust identity; defaults to the first 16 hex chars of
        /// the public key material.
        #[arg(long)]
        key_id: Option<String>,
        /// The ed25519 public key (64 hex chars) or ML-DSA-65 public key
        /// (`mldsa65:<3904 hex>`).
        #[arg(long)]
        public_key: String,
        /// Free-label for the operator's runbook trail (e.g. "HSM slot
        /// 1, quarterly 2026Q4 key").
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Rotation step: mark an ACTIVE key RETIRED. It stops being named
    /// by new publications but KEEPS VERIFYING pre-rotation artifacts
    /// (retired is past-trust, not distrust — revoke is different).
    #[command(name = "retire")]
    Retire {
        #[arg(long)]
        key_id: String,
    },
    /// COMPROMISE response: the key verifies nothing from now on
    /// (retroactively). Requires a reason; the key_id stays occupied
    /// forever — never re-registered.
    #[command(name = "revoke")]
    Revoke {
        #[arg(long)]
        key_id: String,
        /// Why (recorded on the registry row forever).
        #[arg(long)]
        reason: String,
    },
}

#[derive(Debug)]
struct UpdateFailure {
    message: String,
    kind: &'static str,
    code: i32,
    applied: Vec<String>,
    rolled_back: bool,
    restored: Vec<String>,
    restore_error: Option<String>,
    manual: Vec<String>,
    backup: Option<String>,
}

impl std::fmt::Display for UpdateFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for UpdateFailure {}

fn update_failure_json(
    dir: &std::path::Path,
    installed: &str,
    kind: &str,
    message: String,
    failure: Option<&UpdateFailure>,
) -> serde_json::Value {
    let (applied, rolled_back, restored, restore_error, manual, backup) = match failure {
        Some(failure) => (
            failure.applied.clone(),
            failure.rolled_back,
            failure.restored.clone(),
            failure.restore_error.clone(),
            failure.manual.clone(),
            failure.backup.clone(),
        ),
        None => (Vec::new(), false, Vec::new(), None, Vec::new(), None),
    };
    serde_json::json!({
        "schema": "marula.update/1",
        "installed": {
            "dir": dir.display().to_string(),
            "profile": serde_json::Value::Null,
            "version": installed,
        },
        "target": "compose",
        "plan": serde_json::Value::Null,
        "changes": serde_json::Value::Null,
        "keeps": serde_json::Value::Null,
        "manual": manual,
        "error": {
            "kind": kind,
            "message": message,
            "applied": applied,
            "rolled_back": rolled_back,
            "restored": restored,
            "restore_error": restore_error,
            "needs_operator": restore_error_requires_operator(&failure),
            "backup": backup,
        },
    })
}

fn restore_error_requires_operator(failure: &Option<&UpdateFailure>) -> bool {
    failure
        .and_then(|failure| failure.restore_error.as_ref())
        .is_some()
}

fn write_panic_log(info: &str) -> Option<std::path::PathBuf> {
    let mut dir = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join(".local").join("state"))
        })?;
    dir.push("marula");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(&dir).ok()?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(&dir).ok()?;
    }
    let metadata = std::fs::symlink_metadata(&dir).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return None;
    }
    let path = dir.join(format!("panic-{}.log", uuid::Uuid::now_v7()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path).ok()?;
    use std::io::Write as _;
    file.write_all(info.as_bytes()).ok()?;
    Some(path)
}

fn redact_url_userinfo(value: &str) -> Option<String> {
    let scheme_end = value.find("://")?;
    let rest = &value[scheme_end + 3..];
    let at = rest.find('@')?;
    let slash = rest.find('/').unwrap_or(rest.len());
    if at > slash {
        return None;
    }
    Some(format!("{}…@{}", &value[..scheme_end + 3], &rest[at + 1..]))
}

fn mask_update_set_assignment(assignment: &str) -> String {
    let Some((raw_name, value)) = assignment.split_once('=') else {
        return assignment.to_string();
    };
    let name = raw_name.trim();
    let upper = name.to_ascii_uppercase();
    let sensitive_name = [
        "PASSWORD",
        "SECRET",
        "TOKEN",
        "KEY",
        "CREDENTIAL",
        "AUTH",
        "DATABASE_URL",
        "REDIS_URL",
        "VALKEY_URL",
    ]
    .iter()
    .any(|needle| upper.contains(needle));
    if sensitive_name {
        return format!("{name}=…");
    }
    match redact_url_userinfo(value.trim()) {
        Some(redacted) => format!("{name}={redacted}"),
        None => assignment.to_string(),
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let output = Output {
        quiet: cli.quiet,
        verbose: cli.verbose,
        no_color: cli.no_color,
        debug: cli.debug,
    };
    let debug = output.debug;
    std::panic::set_hook(Box::new(move |info| {
        eprintln!(
            "{}",
            output.failure("error: marula stopped on an internal error")
        );
        eprintln!("why: {info}");
        if let Some(path) = write_panic_log(&format!("{info}\n")) {
            eprintln!(
                "next: panic details were written to {}; run again with --debug for the trace.",
                path.display()
            );
        } else {
            eprintln!("next: run again with --debug for the trace.");
        }
        if debug {
            eprintln!("debug: {info}");
        }
    }));
    if let Err(error) = run(cli).await {
        report_error(&error, output);
        std::process::exit(1);
    }
}

fn report_error(error: &anyhow::Error, output: Output) {
    let message = format!("{error:#}");
    let mut lines = message.lines();
    let what = lines.next().unwrap_or("the command failed");
    let rest: Vec<&str> = lines.collect();
    let why = rest
        .first()
        .copied()
        .unwrap_or("the command did not complete successfully.");
    let next = rest
        .iter()
        .rev()
        .find(|line| line.contains("Run `") || line.contains("run `"))
        .copied()
        .or_else(|| {
            message
                .lines()
                .rev()
                .find(|line| line.contains("Run `") || line.contains("run `"))
        })
        .unwrap_or("Run the command again with --debug for detail.");
    eprintln!("{}", output.failure(&format!("error: {what}")));
    eprintln!("why: {why}");
    eprintln!("next: {next}");
    if output.debug {
        eprintln!("debug: {error:?}");
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let output = Output {
        quiet: cli.quiet,
        verbose: cli.verbose,
        no_color: cli.no_color,
        debug: cli.debug,
    };
    // Hybrid post-quantum key exchange, including the worker loops this
    // binary can host.
    core_tls::install()?;

    // Held for the process lifetime; drop flushes/shuts down telemetry.
    let _telemetry = init_tracing();
    match cli.command {
        Command::Status { dir, json } => {
            let request = install::status::Request { json, output };
            let code = tokio::task::spawn_blocking(move || install::status::run(&dir, &request))
                .await
                .map_err(|error| anyhow::anyhow!("the status task failed: {error}"))?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Migrate => migrate().await,
        Command::ServeWorker => serve_worker().await,
        Command::Upgrade {
            check,
            manifest,
            registry,
            database_url,
        } => {
            anyhow::ensure!(check, "use `marula upgrade --check` to run the preflight");
            upgrade_check(manifest, registry, database_url).await
        }
        Command::Fixture {
            manifest,
            org_id,
            out,
        } => {
            anyhow::ensure!(
                manifest,
                "use `marula fixture --manifest` to emit a manifest"
            );
            let url =
                std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());
            fixture::emit_manifest(&url, org_id, out).await
        }
        Command::Demo { action } => demo_command(action),
        Command::SeedDemo { force } => seed_demo(force).await,
        Command::PluginKey { action } => plugin_key(action).await,
        Command::Deploy { action } => deploy_command(action).await,
        Command::Tls { action } => {
            // Certificate generation and the probe are blocking by nature; keep
            // them off the async workers the rest of this binary carries.
            Ok(tokio::task::spawn_blocking(move || tls_command(action)).await??)
        }
        Command::Data { action } => data_command(action).await,
        Command::Attachments { action } => attachments_command(action).await,
        Command::Install {
            profile,
            dry_run,
            apply,
            dir,
            set,
            compose_file,
            memory_mb,
            images,
            image_base,
            image_digest,
            image_manifest,
            restart,
            ui,
            port,
            ui_dir,
            no_open,
            allow_unfit,
        } => {
            install_command(
                profile,
                dry_run,
                apply,
                dir,
                set,
                compose_file,
                memory_mb,
                (ui, port, ui_dir, no_open),
                (images, image_base, image_digest, image_manifest, restart),
                allow_unfit,
            )
            .await
        }
        Command::Update {
            check,
            apply,
            manifest,
            channel,
            channel_url,
            profile,
            signature,
            key,
            mldsa_key,
            mldsa_signature,
            identity,
            dir,
            release,
            compose_file,
            set,
            allow_unfit,
            json,
            dry_run,
            plan,
        } => {
            let json_dir = dir.clone();
            let result = update_command(
                check,
                apply,
                manifest,
                channel,
                channel_url,
                profile,
                signature,
                key,
                mldsa_key,
                mldsa_signature,
                identity,
                dir,
                release,
                compose_file,
                set,
                allow_unfit,
                output,
                json,
                dry_run,
                plan,
            )
            .await;
            if let Err(error) = result {
                let message = format!("{error:#}");
                let failure = error.downcast_ref::<UpdateFailure>();
                let (kind, code) = match failure {
                    Some(failure) => (failure.kind, failure.code),
                    None => ("refused", 2),
                };
                if json {
                    let installed = update::installed_version(&json_dir);
                    let value = update_failure_json(&json_dir, &installed, kind, message, failure);
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
                    );
                }
                report_error(&error, output);
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Artifact { action } => {
            // Artifact verification and keygen read/write files and run the
            // ML-DSA-65 verifier synchronously; keep them off the async workers
            // like the TLS and lifecycle verbs.
            Ok(tokio::task::spawn_blocking(move || artifact_command(action)).await??)
        }
        Command::Reconfigure {
            dir,
            set,
            profile,
            apply,
            dry_run,
            plan,
            json,
            allow_unfit,
        } => {
            // Conflicting execution flags are a refusal before anything is read,
            // and it goes through the same renderer so `--json` still gets one
            // object rather than an empty stdout.
            if apply && dry_run {
                std::process::exit(install::reconfigure::refusal(
                    json,
                    output,
                    "--apply executes the diff; --dry-run prints it. Pick one.",
                ));
            }
            let request = install::reconfigure::Request {
                apply,
                plan_only: plan,
                json,
                sets: set,
                profile,
                allow_unfit,
                output,
            };
            // Reconfigure reads the record, the file and the Compose state
            // synchronously. Run it on a blocking worker like the other
            // lifecycle verbs.
            let code =
                tokio::task::spawn_blocking(move || install::reconfigure::run(&dir, &request))
                    .await
                    .map_err(|error| anyhow::anyhow!("the reconfigure task failed: {error}"))?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Repair {
            dir,
            apply,
            dry_run,
            plan,
            json,
            restore_files,
            from,
            yes,
            no_input,
            allow_unfit,
        } => {
            anyhow::ensure!(
                !(apply && dry_run),
                "--apply executes the plan; --dry-run prints it. Pick one."
            );
            let request = install::repair::Request {
                apply,
                plan_only: plan,
                json,
                restore_files,
                from,
                yes,
                no_input,
                allow_unfit,
                output,
            };
            // Repair reads the record and the Compose state synchronously. Run
            // it on a blocking worker like the install and update reads.
            let code = tokio::task::spawn_blocking(move || install::repair::run(&dir, &request))
                .await
                .map_err(|error| anyhow::anyhow!("the repair task failed: {error}"))?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Uninstall {
            dir,
            apply,
            dry_run,
            plan,
            json,
            purge,
            remove_images,
            yes,
            confirm,
            no_input,
            no_backup,
            receipt,
        } => {
            anyhow::ensure!(
                !(apply && dry_run),
                "--apply executes the plan; --dry-run prints it. Pick one."
            );
            let request = install::removal::Request {
                apply,
                plan_only: plan,
                json,
                purge,
                remove_images,
                yes,
                confirm,
                no_input,
                no_backup,
                receipt,
                output,
            };
            // Uninstall reads the record and the Docker state synchronously. Run
            // it on a blocking worker like the install, update and repair reads.
            let code = tokio::task::spawn_blocking(move || install::removal::run(&dir, &request))
                .await
                .map_err(|error| anyhow::anyhow!("the uninstall task failed: {error}"))?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Doctor {
            profile,
            dir,
            compose_file,
            memory_mb,
            allow_unfit,
        } => {
            // The doctor reads the install record and env synchronously. Run it
            // on a blocking worker like the install and update reads, so a slow
            // install filesystem does not hold the async runtime.
            tokio::task::spawn_blocking(move || {
                doctor_command(profile, dir, compose_file, memory_mb, allow_unfit)
            })
            .await
            .map_err(|error| anyhow::anyhow!("the doctor task failed: {error}"))?
        }
    }
}

/// The signature the release publishes beside its document.
///
/// `release.json.sig` sits next to `release.json` on the release page, so a
/// command that names the document and the key need not name the signature.
fn signature_beside(manifest: &std::path::Path) -> Option<std::path::PathBuf> {
    let beside = std::path::PathBuf::from(format!("{}.sig", manifest.display()));
    beside.is_file().then_some(beside)
}

/// Verifies a release document's detached signatures.
///
/// One rule for the whole command family: an OpenSSH signature is verified by
/// the tool that made it, a hex signature by the ed25519 verifier, and an
/// ML-DSA-65 sidecar by the shared post-quantum verifier. A manifest signed by
/// the release pipeline is the OpenSSH shape, and refusing it as "not hex" was
/// the W60-5 gap this lane found.
///
/// An ML-DSA-65 key in `mldsa_keys` makes the ML-DSA-65 signature required: a
/// missing or malformed sidecar refuses rather than being skipped. A sidecar
/// present with no ML-DSA-65 key configured is noted, never reported as
/// verified.
#[allow(clippy::too_many_arguments)]
fn verify_manifest_file(
    manifest: &std::path::Path,
    text: &str,
    signature: Option<&std::path::Path>,
    keys: &[std::path::PathBuf],
    mldsa_keys: &[std::path::PathBuf],
    mldsa_signature: Option<&std::path::Path>,
    identity: &str,
    output: Output,
    json: bool,
) -> anyhow::Result<bool> {
    let trusted_mldsa = update::read_mldsa_public_key_files(mldsa_keys)?;
    let mut verified = false;

    // The Ed25519/OpenSSH leg. When an ML-DSA-only trust anchor is configured
    // and no --key was given, the base signature is not checked (it is a
    // separate trust root the operator did not ask for); ML-DSA covers the same
    // bytes below.
    if let Some(path) = signature {
        if !keys.is_empty() || trusted_mldsa.is_empty() {
            let detached = std::fs::read_to_string(path)
                .with_context(|| format!("reading the signature at {}", path.display()))?;
            if update::artifact::is_ssh_signature(&detached) {
                let anchor = keys.first().ok_or_else(|| {
                    anyhow::anyhow!(
                        "an OpenSSH signature needs --key <allowed_signers>; trust is a file the \
                         operator names"
                    )
                })?;
                update::artifact::verify_ssh_signature(manifest, path, anchor, identity)?;
                if !json && output.progress() {
                    eprintln!(
                        "the signature over {} holds, against {}",
                        manifest.display(),
                        anchor.display()
                    );
                }
            } else {
                let trusted = keys
                    .iter()
                    .map(|path| update::read_public_key(path))
                    .collect::<Result<Vec<_>, _>>()?;
                update::verify_signature(&trusted, text.as_bytes(), &detached)?;
                if !json && output.progress() {
                    eprintln!(
                        "the signature over {} holds, against {} key(s)",
                        manifest.display(),
                        trusted.len()
                    );
                }
            }
            verified = true;
        }
    }

    // The ML-DSA-65 leg.
    if trusted_mldsa.is_empty() {
        if let Some(explicit) = mldsa_signature {
            anyhow::bail!(
                "--mldsa-signature names {} but no --mldsa-key was given, so it cannot be verified",
                explicit.display()
            );
        }
        if let Some(sidecar) = update::mldsa_signature_beside(manifest) {
            if !json && output.progress() {
                eprintln!(
                    "note: {} is present; pass --mldsa-key <mldsa65.pub> to verify its ML-DSA-65 \
                     signature. Only the Ed25519/OpenSSH signature was checked.",
                    sidecar.display()
                );
            }
        }
    } else {
        let path = match mldsa_signature {
            Some(path) => path.to_path_buf(),
            None => update::mldsa_signature_beside(manifest).ok_or_else(|| {
                anyhow::anyhow!(
                    "--mldsa-key is configured, so an ML-DSA-65 signature is required. Expected \
                     {}.mldsa beside {}, or pass --mldsa-signature. Refusing to treat the manifest \
                     as post-quantum verified without it.",
                    manifest.display(),
                    manifest.display()
                )
            })?,
        };
        let detached = std::fs::read_to_string(&path)
            .with_context(|| format!("reading the ML-DSA-65 signature at {}", path.display()))?;
        update::verify_mldsa_signature(&trusted_mldsa, text.as_bytes(), &detached)?;
        if !json && output.progress() {
            eprintln!(
                "the ML-DSA-65 signature over {} holds, against {} key(s)",
                manifest.display(),
                trusted_mldsa.len()
            );
        }
        verified = true;
    }
    Ok(verified)
}

/// `marula update` (Wave 60 lane W60-5). Reads a signed release, says what is
/// available, and — only with a verified signature — backs the install up,
/// applies through the same target the installer used, verifies the result and
/// rolls the files back on failure.
#[allow(clippy::too_many_arguments)]
async fn update_command(
    check: bool,
    apply: bool,
    manifest: Option<std::path::PathBuf>,
    channel: Option<String>,
    channel_url: Option<String>,
    profile: Option<String>,
    signature: Option<std::path::PathBuf>,
    keys: Vec<std::path::PathBuf>,
    mldsa_keys: Vec<std::path::PathBuf>,
    mldsa_signature: Option<std::path::PathBuf>,
    identity: String,
    dir: std::path::PathBuf,
    release: Option<std::path::PathBuf>,
    compose_file: Option<std::path::PathBuf>,
    set: Vec<String>,
    allow_unfit: bool,
    output: Output,
    json: bool,
    dry_run: bool,
    plan_only: bool,
) -> anyhow::Result<()> {
    use install::DeploymentTarget as _;

    let manifest_path = manifest.clone();
    let channel_arg = channel.clone();
    let signature_arg = signature.clone();
    let keys_arg = keys.clone();
    let mldsa_keys_arg = mldsa_keys.clone();
    let mldsa_signature_arg = mldsa_signature.clone();
    let release_arg = release.clone();
    let compose_arg = compose_file.clone();
    let set_arg = set.clone();
    let profile_arg = profile.clone();
    let identity_arg = identity.clone();
    let preview = dry_run || plan_only;
    anyhow::ensure!(
        !(check && (apply || preview)),
        "--check asks what is available; --apply or --dry-run plans the update. Pick one."
    );
    anyhow::ensure!(
        !(apply && preview),
        "--apply executes the plan; --dry-run and --plan print it. Pick one."
    );
    anyhow::ensure!(
        check || apply || preview,
        "pick --check, --apply, --dry-run or --plan."
    );
    anyhow::ensure!(
        !(release.is_some() && compose_file.is_some()),
        "the release directory names its own compose files, so --compose-file would replace one \
         of them with a file from another release. Pass --release, or --compose-file, not both."
    );

    let (os, arch) = update::platform();
    let (text, verified) = match (&manifest, &channel) {
        (Some(_), Some(_)) => anyhow::bail!(
            "--manifest reads a document you downloaded; --channel fetches one. Pick one."
        ),
        (None, None) => anyhow::bail!(
            "pass --manifest <release.json>, or --channel <name> to fetch the signed channel \
             document."
        ),
        (Some(manifest), None) => {
            let text = std::fs::read_to_string(manifest)
                .with_context(|| format!("reading the manifest at {}", manifest.display()))?;
            // The release publishes `release.json.sig` beside the document, which
            // is how a person downloads it. Reading it by default means the
            // common command is the verified one, and an explicit --signature
            // still wins.
            let signature = signature.or_else(|| signature_beside(manifest));
            // Verification reads the manifest, detached signatures and key
            // files and runs the ML-DSA-65 verifier synchronously; keep it off
            // the async runtime.
            let manifest_owned = manifest.clone();
            let text_owned = text.clone();
            let signature_owned = signature.clone();
            let keys_owned = keys.clone();
            let mldsa_keys_owned = mldsa_keys.clone();
            let mldsa_signature_owned = mldsa_signature.clone();
            let identity_owned = identity.clone();
            let verified = tokio::task::spawn_blocking(move || {
                verify_manifest_file(
                    &manifest_owned,
                    &text_owned,
                    signature_owned.as_deref(),
                    &keys_owned,
                    &mldsa_keys_owned,
                    mldsa_signature_owned.as_deref(),
                    &identity_owned,
                    output,
                    json,
                )
            })
            .await
            .map_err(|error| anyhow::anyhow!("verifying the manifest failed: {error}"))??;
            (text, verified)
        }
        (None, Some(channel)) => {
            anyhow::ensure!(
                signature.is_none(),
                "--signature names a detached signature for --manifest. A channel check reads the \
                 signature the channel serves; drop --signature."
            );
            anyhow::ensure!(
                mldsa_signature.is_none(),
                "--mldsa-signature names a detached signature for --manifest. A channel check reads \
                 the ML-DSA-65 signature the channel serves; drop --mldsa-signature."
            );
            anyhow::ensure!(
                check,
                "--channel reports what is published; --apply installs from an unpacked --release \
                 directory. Run the check, then unpack the release and pass --manifest."
            );
            // Trust is `--key` if the operator names one, else a bundle's own
            // `allowed_signers`, else the key compiled into this binary. The
            // last is the release key this repository commits, so a check
            // never asks a person to find a file just to read an answer.
            let anchor = keys.first().cloned().or_else(|| {
                let bundled = dir.join("allowed_signers");
                bundled.is_file().then_some(bundled)
            });
            let request = update::channel::Request {
                channel: channel.clone(),
                os: os.to_string(),
                arch: arch.to_string(),
                installed: update::installed_version(&dir),
                base: channel_url.unwrap_or_else(|| update::channel::DEFAULT_BASE.to_string()),
            };
            let Some(fetched) = update::channel::fetch(&request)
                .await
                .map_err(anyhow::Error::msg)?
            else {
                if json {
                    let installed_version = request.installed.clone();
                    let value = serde_json::json!({
                        "schema": "marula.update/1",
                        "installed": {
                            "dir": dir.display().to_string(),
                            "profile": serde_json::Value::Null,
                            "version": installed_version,
                        },
                        "target": "compose",
                        "plan": serde_json::Value::Null,
                        "changes": serde_json::Value::Null,
                        "keeps": serde_json::Value::Null,
                        "manual": serde_json::Value::Null,
                        "update": {
                            "available": serde_json::Value::Null,
                            "availability": "no-release",
                            "severity": serde_json::Value::Null,
                            "revoked": false,
                            "advisories": [],
                        },
                        "error": serde_json::Value::Null,
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
                    );
                } else {
                    println!(
                        "no release is published on channel {channel} for {os}-{arch} yet; nothing \
                         to check."
                    );
                }
                return Ok(());
            };
            update::channel::verify(&fetched, anchor.as_deref(), &identity)
                .map_err(anyhow::Error::msg)?;
            if !json && output.progress() {
                match &anchor {
                    Some(path) => eprintln!(
                        "the signature over the channel document holds, against {}",
                        path.display()
                    ),
                    None => eprintln!(
                        "the signature over the channel document holds, against the project's \
                         pinned release key"
                    ),
                }
            }
            let trusted_mldsa = {
                let paths = mldsa_keys.clone();
                tokio::task::spawn_blocking(move || update::read_mldsa_public_key_files(&paths))
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("reading the ML-DSA-65 trust anchors failed: {error}")
                    })??
            };
            if trusted_mldsa.is_empty() {
                if fetched.mldsa_signature.is_some() && !json && output.progress() {
                    eprintln!(
                        "note: the channel answer carries an ML-DSA-65 signature; pass --mldsa-key \
                         <mldsa65.pub> to verify it. Only the Ed25519/OpenSSH signature was checked."
                    );
                }
            } else {
                update::channel::verify_mldsa(&fetched, &trusted_mldsa)
                    .map_err(anyhow::Error::msg)?;
                if !json && output.progress() {
                    eprintln!(
                        "the ML-DSA-65 signature over the channel document holds, against {} key(s)",
                        trusted_mldsa.len()
                    );
                }
            }
            (fetched.manifest, true)
        }
    };

    if apply && !verified {
        anyhow::bail!(
            "--apply needs --signature and at least one --key. An unsigned manifest is a \
             suggestion, not an instruction."
        );
    }
    if !verified {
        eprintln!(
            "{}",
            output.warning(
                "warning: no --signature/--key in this run, so the manifest is read but not \
                 trusted. --apply refuses this."
            )
        );
    }

    let manifest = update::Manifest::parse(&text)?;
    let installed = update::installed_version(&dir);
    let report = update::check(&manifest, &installed, os, arch);
    let status_dir = dir.clone();
    let status_view = tokio::task::spawn_blocking(move || install::status::view(&status_dir))
        .await
        .map_err(|error| anyhow::anyhow!("reading the install status failed: {error}"))?;
    let header_version = status_view
        .installed
        .as_ref()
        .and_then(|installed| installed.version.clone())
        .unwrap_or_else(|| installed.clone());
    let header_profile = status_view
        .installed
        .as_ref()
        .and_then(|installed| installed.profile.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let health = status_view.health.sentence.clone();
    let update_body = |report: &update::Check| -> String {
        let mut body = format!(
            "  installed   {}\n  available   {}\n  severity    {}",
            report.installed,
            report.latest.as_deref().unwrap_or("none"),
            report
                .severity
                .map(update::Severity::word)
                .unwrap_or("none")
        );
        for advisory in &report.advisories {
            body.push_str(&format!(
                "\n  advisory    {} [{}] {} (fixed in {})",
                advisory.id,
                advisory.severity.word(),
                advisory.summary,
                advisory.fixed_in
            ));
        }
        body
    };
    let next_update = |apply_flags: &str| -> String {
        let dir_arg = grammar::shell_arg(&dir.display().to_string());
        let mut parts: Vec<String> = vec![
            "marula".to_string(),
            "update".to_string(),
            apply_flags.to_string(),
            "--dir".to_string(),
            dir_arg,
        ];
        let mut notes: Vec<String> = Vec::new();
        if let Some(manifest) = &manifest_path {
            parts.push("--manifest".to_string());
            parts.push(grammar::shell_arg(&manifest.display().to_string()));
            if let Some(signature) = &signature_arg {
                parts.push("--signature".to_string());
                parts.push(grammar::shell_arg(&signature.display().to_string()));
            }
            if keys_arg.is_empty() {
                parts.push("--key".to_string());
                parts.push("<allowed_signers>".to_string());
                notes.push(
                    "Replace <allowed_signers> with the trust file the release published."
                        .to_string(),
                );
            } else {
                for key in &keys_arg {
                    parts.push("--key".to_string());
                    parts.push(grammar::shell_arg(&key.display().to_string()));
                }
            }
            if let Some(signature) = &mldsa_signature_arg {
                parts.push("--mldsa-signature".to_string());
                parts.push(grammar::shell_arg(&signature.display().to_string()));
            }
            if identity_arg != "releases@getmarula.com" {
                parts.push("--identity".to_string());
                parts.push(grammar::shell_arg(&identity_arg));
            }
            if let Some(profile) = &profile_arg {
                parts.push("--profile".to_string());
                parts.push(grammar::shell_arg(profile));
            }
            if let Some(release) = &release_arg {
                parts.push("--release".to_string());
                parts.push(grammar::shell_arg(&release.display().to_string()));
            } else if let Some(compose) = &compose_arg {
                parts.push("--compose-file".to_string());
                parts.push(grammar::shell_arg(&compose.display().to_string()));
            } else {
                parts.push("--release".to_string());
                parts.push("<unpacked-release-dir>".to_string());
                notes.push(
                    "Unpack the release archive and replace <unpacked-release-dir>; a build \
                     install uses --compose-file instead."
                        .to_string(),
                );
            }
            for assignment in &set_arg {
                parts.push("--set".to_string());
                parts.push(grammar::shell_arg(&mask_update_set_assignment(assignment)));
            }
            if allow_unfit {
                parts.push("--allow-unfit".to_string());
            }
        } else {
            parts.extend([
                "--manifest".to_string(),
                "<release.json>".to_string(),
                "--key".to_string(),
                "<allowed_signers>".to_string(),
                "--release".to_string(),
                "<unpacked-release-dir>".to_string(),
            ]);
            let channel_label = channel_arg.as_deref().unwrap_or("<channel>");
            notes.push(format!(
                "The channel {channel_label} check only reports what is published; download \
                 the signed release.json, unpack the archive, and replace the placeholders."
            ));
        }
        // ML-DSA-65 trust anchors apply to both a local manifest apply and the
        // channel follow-up command. A detached --mldsa-signature is only for a
        // local manifest (the channel answer carries its own).
        for key in &mldsa_keys_arg {
            parts.push("--mldsa-key".to_string());
            parts.push(grammar::shell_arg(&key.display().to_string()));
        }
        let note = if notes.is_empty() {
            String::new()
        } else {
            format!(" {}", notes.join(" "))
        };
        format!("Run `{}` to apply this update.{note}", parts.join(" "))
    };
    let check_json = |error: Option<serde_json::Value>| -> serde_json::Value {
        serde_json::json!({
            "schema": "marula.update/1",
            "installed": {
                "dir": dir.display().to_string(),
                "profile": header_profile,
                "version": report.installed,
            },
            "target": "compose",
            "plan": serde_json::Value::Null,
            "changes": serde_json::Value::Null,
            "keeps": serde_json::Value::Null,
            "manual": serde_json::Value::Null,
            "update": {
                "available": report.latest,
                "availability": match report.availability {
                    update::Availability::UpToDate => "up-to-date",
                    update::Availability::Available => "available",
                    update::Availability::NoRelease => "no-release",
                },
                "severity": report.severity.map(update::Severity::word),
                "revoked": report.revoked,
                "advisories": report.advisories.iter().map(|advisory| serde_json::json!({
                    "id": advisory.id,
                    "severity": advisory.severity.word(),
                    "summary": advisory.summary,
                    "fixed_in": advisory.fixed_in,
                })).collect::<Vec<_>>(),
            },
            "error": error,
        })
    };

    if check {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&check_json(None))
                    .unwrap_or_else(|_| "{}".to_string())
            );
        } else {
            let mut doc = Document::new(output, &header_version, &dir, &header_profile, &health);
            let mut body = update_body(&report);
            body.push_str(&format!("\n  {}", report.sentence()));
            doc.section(grammar::UPDATE, &body);
            let next = if report.availability == update::Availability::Available {
                next_update("--apply")
            } else {
                grammar::status_next(&dir)
            };
            println!("{}", doc.finish(Some(&next)));
        }
        return Ok(());
    }
    anyhow::ensure!(
        report.availability == update::Availability::Available,
        "nothing to apply: {} is current.",
        installed
    );

    let release_version = report.latest.clone().ok_or_else(|| {
        anyhow::anyhow!("the manifest reports an available update but names no release version")
    })?;

    // The install record names the shape, the image source and the restart
    // policy; `marula.env` names every value. Read both, so an update changes
    // the version and nothing the operator chose. Both are filesystem reads, so
    // they run on a blocking worker rather than stalling the async runtime.
    let baseline_dir = dir.clone();
    let baseline = tokio::task::spawn_blocking(move || {
        install::record::baseline(&baseline_dir, deploy::descriptor().core_version)
    })
    .await
    .map_err(|error| anyhow::anyhow!("reading the install failed: {error}"))?;
    if let Some(reason) = baseline.refusal {
        anyhow::bail!("this directory holds an install this build cannot read: {reason}");
    }
    // An install from before `install.json` whose env file carries no shape
    // marker cannot be told apart from a demo. Guessing split drops the demo
    // overlay, so the operator names the shape. `--profile` identifies an
    // ambiguous install or confirms a known one; it cannot change the shape an
    // update keeps.
    let profile = match (profile, baseline.profile.clone()) {
        (Some(asked), Some(found)) if asked != found => anyhow::bail!(
            "--profile {asked} conflicts with {found}, the shape this install records. An update \
             keeps the shape; change it with reconfigure (or a deliberate install --profile) \
             instead."
        ),
        (Some(asked), _) => asked,
        (None, Some(found)) => found,
        (None, None) if baseline.source == Some("adopted") => anyhow::bail!(
            "{} holds an install this build cannot name: marula.env carries no shape marker, so \
             split and demo cannot be told apart. Pass --profile <shape> to say which it is.",
            dir.display()
        ),
        (None, None) => anyhow::bail!(
            "{} holds no install to update: there is no install record and no marula.env. Run \
             `marula install --apply` first.",
            dir.display()
        ),
    };

    // Where the new compose files come from. A registry install applies the
    // unpacked release's own files, so the digests, the compose file and the
    // wizard in that directory describe one release. A build install keeps the
    // checkout it was run from, and `--release` is refused for it below.
    let compose_file = match compose_file {
        Some(chosen) => chosen,
        None => release
            .as_ref()
            .map(|release| release.join("deploy").join("docker-compose.yml"))
            .unwrap_or_else(|| std::path::PathBuf::from("deploy/docker-compose.yml")),
    };
    if let Some(release) = &release {
        anyhow::ensure!(
            baseline.images == Some(install::plan::ImageSource::Registry),
            "{} does not pull its images from a registry, so there is nothing in {} to pin. A \
             build install updates from a checkout: run the update there with --compose-file. \
             `--release` is for an install that runs the published images.",
            dir.display(),
            release.display()
        );
        anyhow::ensure!(
            release.join("deploy").join("docker-compose.yml").is_file(),
            "--release {} holds no deploy/docker-compose.yml, so it is not an unpacked release. \
             Unpack the release archive and point --release at the directory it made.",
            release.display()
        );
    }

    let session = install::Session::new(dir.clone(), compose_file.clone(), None);
    let target = install::ComposeTarget::new(deploy::descriptor(), compose_file.clone())
        .with_env_file(dir.join("marula.env"))
        .with_version(release_version.clone())
        .with_baseline(baseline.clone());
    let facts = install::HostFacts::detect(&dir);
    let mut selection = install::Selection::new(profile.clone(), &dir);
    baseline.apply_to(&mut selection);
    // The record is the fallback for a build install and for an older record,
    // but a registry update with no bundle would pin the previous release and
    // then report the new one. Refuse before the backup instead. The install
    // directory is consulted only when the working directory holds no bundle,
    // so a malformed file there cannot abort an update that already has one.
    if selection.images == install::plan::ImageSource::Registry {
        let bundle = match &release {
            // The release directory the operator unpacked is both the files and
            // the digests, and `release_dir` checks that its version is the one
            // the signed document names. It is a filesystem read, so it runs on
            // a blocking worker like the resolution below.
            Some(release) => {
                let release = release.clone();
                let expected = release_version.clone();
                tokio::task::spawn_blocking(move || update::release_dir(&release, &expected))
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("reading the release directory failed: {error}")
                    })??
            }
            None => {
                let bundle_dir = dir.clone();
                let found = tokio::task::spawn_blocking(move || {
                    match install::release::resolve(std::path::Path::new("."), None)? {
                        Some(bundle) => Ok(Some(bundle)),
                        None => install::release::resolve(&bundle_dir, None),
                    }
                })
                .await
                .map_err(|error| anyhow::anyhow!("reading the release bundle failed: {error}"))?
                .map_err(|reason| anyhow::anyhow!(reason))?;
                let bundle = found.ok_or_else(|| {
                    anyhow::anyhow!(
                        "this install pulls its images from a registry, and no release.json is \
                         beside the update or in {}. Pass --release <unpacked release directory> \
                         so the new images' digests and compose files come from the release, or \
                         copy the release's release.json beside the install.",
                        dir.display()
                    )
                })?;
                // The digests drive what is pulled, and the manifest is what
                // was signed. A bundle that names a different version is not
                // evidence for this release, so its digests are refused rather
                // than trusted.
                match bundle.version.as_deref() {
                    Some(named) if named == release_version => {}
                    Some(named) => anyhow::bail!(
                        "the release.json beside the update describes {named}, but the signed \
                         manifest names {release_version}. Refusing to pull images the signed \
                         update does not name."
                    ),
                    None => anyhow::bail!(
                        "the release.json beside the update does not name its version, so its \
                         image digests cannot be tied to the signed {release_version} release."
                    ),
                }
                bundle
            }
        };
        update::require_signed_digests(&bundle, &manifest.images)?;
        // Every image this shape starts has to come from this release. Mixing a
        // new core-api with the previous worker would apply a version the image
        // map does not describe, and the recorded version would claim it did.
        let required = deploy::descriptor()
            .profiles
            .iter()
            .find(|shipped| shipped.name == profile)
            .map(install::compose::app_services)
            .unwrap_or_default();
        let missing: Vec<&str> = required
            .iter()
            .copied()
            .filter(|service| !bundle.digests.contains_key(*service))
            .collect();
        if !missing.is_empty() {
            anyhow::bail!(
                "the release does not pin {}. A registry update needs this release's digest for \
                 every image the {} shape starts.",
                missing.join(", "),
                profile
            );
        }
        // A mirror is the operator's pull location; the digests are this
        // release's. The previous record's digests never complete the map.
        selection.image_base = baseline
            .image_base
            .clone()
            .or_else(|| Some(bundle.base.clone()));
        selection.image_digests = bundle.digests.clone();
    }
    selection.allow_unfit = allow_unfit;
    for assignment in &set {
        selection.set(assignment)?;
    }
    // Postgres applies `POSTGRES_PASSWORD` when it initialises the data volume
    // and never again. A changed value would reach the clients but not the
    // database, and the migrate step would fail authentication after the stack
    // started. Refuse before the backup rather than half-rotate an install.
    if install::plan::owner_password_change(&selection.overrides, &baseline.env) {
        anyhow::bail!(
            "POSTGRES_PASSWORD is set when the data volume is first initialised, and changing it \
             on an existing install leaves Postgres with the old password. Change the role \
             password in Postgres first, or leave it unchanged."
        );
    }
    // The app-role one-shot applies a changed password to the database, and a
    // rollback restores `marula.env` but not the role. A doctor failure after
    // that would leave the files naming a password the database no longer
    // accepts, so an update does not rotate it.
    if install::plan::secret_changed("MARULA_APP_PASSWORD", &selection.overrides, &baseline.env) {
        anyhow::bail!(
            "MARULA_APP_PASSWORD is applied to the database role when the stack starts, and a \
             rollback restores the env file but not the role. Rotate it with the procedure in \
             deploy/README.md and leave it unchanged in the update."
        );
    }
    let plan = {
        // The plan reads the pooler marker and, for an install, probes the
        // docker volume. Both are synchronous; the async caller hands them to a
        // blocking worker like the baseline read.
        let plan_target = target.clone();
        let plan_selection = selection.clone();
        let plan_facts = facts.clone();
        tokio::task::spawn_blocking(move || plan_target.plan(&plan_facts, &plan_selection))
            .await
            .map_err(|error| anyhow::anyhow!("planning failed: {error}"))??
    };
    let plan_steps: Vec<serde_json::Value> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            serde_json::json!({
                "number": index + 1,
                "step": step.headline(),
                "reason": step.reason,
                "source": step.source,
            })
        })
        .collect();
    let update_json = |applied: &[String],
                       error: Option<serde_json::Value>,
                       checks: &[install::view::CheckView]|
     -> serde_json::Value {
        let doctor_lines: Vec<serde_json::Value> = checks
            .iter()
            .map(|check| {
                serde_json::json!({
                    "name": check.name,
                    "ok": check.ok,
                    "warning": check.warning,
                    "detail": check.detail,
                })
            })
            .collect();
        let waived_floors: Vec<String> = if checks.is_empty() {
            plan.notes
                .iter()
                .filter(|note| note.contains("waived by --allow-unfit"))
                .cloned()
                .collect()
        } else {
            checks
                .iter()
                .filter(|check| check.detail.starts_with("waived by --allow-unfit"))
                .map(|check| check.detail.clone())
                .collect()
        };
        serde_json::json!({
            "schema": "marula.update/1",
            "installed": {
                "dir": dir.display().to_string(),
                "profile": profile,
                "version": report.installed,
            },
            "target": plan.target,
            "plan": plan_steps,
            "changes": plan_steps,
            "keeps": [
                "the shape and every value the update keeps",
                "the volumes and their data",
                "backups/",
            ],
            "manual": plan.manual.clone(),
            "notes": plan.notes.clone(),
            "applied": applied,
            "doctor": doctor_lines,
            "waived_floors": waived_floors,
            "update": {
                "available": report.latest,
                "severity": report.severity.map(update::Severity::word),
            },
            "error": error,
        })
    };
    let steps_body = plan
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            grammar::step_line(output, index, &step.headline(), &step.reason, &step.source)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut after_body = String::new();
    for note in &plan.notes {
        after_body.push_str(&format!("  note: {note}\n"));
    }
    for item in &plan.manual {
        after_body.push_str(&format!("  {item}\n"));
    }
    if plan_only {
        if preview && !json {
            if plan.steps.is_empty() {
                println!("nothing to change.");
            } else {
                println!("{steps_body}");
            }
        }
    } else {
        let mut doc = Document::new(output, &header_version, &dir, &profile, &health);
        let mut update_section = update_body(&report);
        update_section.push_str(&format!("\n  {}", report.sentence()));
        doc.section(grammar::UPDATE, &update_section);
        doc.section(grammar::WHAT_CHANGES, &steps_body);
        doc.section(
            grammar::WHAT_STAYS,
            &format!(
                "  the shape ({profile}) and every value in marula.env the update keeps, the \
                 volumes and their data, and backups/."
            ),
        );
        if !after_body.trim().is_empty() {
            doc.section(grammar::AFTER_THIS, &after_body);
        }
        let next = if apply {
            grammar::status_next(&dir)
        } else {
            next_update("--apply")
        };
        if !json {
            if preview {
                println!("{}", doc.finish(Some(&next)));
            } else {
                println!("{}", doc.finish(None));
            }
        }
    }
    if preview {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&update_json(&[], None, &[]))
                    .unwrap_or_else(|_| "{}".to_string())
            );
        }
        return Ok(());
    }
    // Hold the shared lifecycle lock through the backup-to-rollback window so
    // another app, CLI verb or installer cannot commit inside it.
    let _lifecycle_lock = install::InstallLock::acquire(&dir).map_err(anyhow::Error::msg)?;
    let backup = update::backup(&dir, &installed, &plan)?;
    if !json && output.progress() {
        eprintln!(
            "backed up {} file(s) to {}",
            backup.files().len(),
            backup.dir.display()
        );
    }
    let doctor_checks = std::cell::RefCell::new(Vec::<install::view::CheckView>::new());
    let outcome = update::run(&target, &plan, &backup, || {
        match session.doctor_waived(&profile, allow_unfit) {
            Ok(verdict) if verdict.ok => {
                *doctor_checks.borrow_mut() = verdict.checks;
            }
            Ok(verdict) => {
                return Err(format!(
                "the doctor reports the install is not healthy after the update ({} checks failed)",
                verdict.checks.iter().filter(|check| !check.ok).count()
            ))
            }
            Err(reason) => return Err(reason),
        }
        // The version write is inside the rollback-controlled window: a
        // failure here restores the files instead of leaving the deployment
        // and VERSION disagreeing.
        match &report.latest {
            Some(version) => {
                update::record_version(&dir, version).map_err(|error| error.to_string())
            }
            None => Ok(()),
        }
    });

    if !json && output.progress() {
        for line in &outcome.applied.done {
            eprintln!("  ok  {line}");
        }
    }
    let checks = doctor_checks.into_inner();
    if let Some(reason) = &outcome.rolled_back {
        let message = match &outcome.restore_error {
            Some(error) => format!(
                "update rolled back: {reason}\nthe files could not all be restored: {error}\n\
                 the backup is at {}, and nothing was deleted from it",
                backup.dir.display()
            ),
            None => format!(
                "update rolled back: {reason}\nthe files were restored from {}: {}",
                backup.dir.display(),
                outcome.restored.join(", ")
            ),
        };
        eprintln!("{}", output.failure(&message));
        let partial = outcome.restore_error.is_some();
        return Err(anyhow::Error::new(UpdateFailure {
            message: "the update did not take".to_string(),
            kind: if partial { "needs-person" } else { "failed" },
            code: if partial { 3 } else { 1 },
            applied: outcome.applied.done.clone(),
            rolled_back: true,
            restored: outcome.restored.clone(),
            restore_error: outcome.restore_error.clone(),
            manual: outcome.manual.clone(),
            backup: Some(backup.dir.display().to_string()),
        }));
    }
    let waived: Vec<String> = checks
        .iter()
        .filter(|check| check.detail.starts_with("waived by --allow-unfit"))
        .map(|check| check.detail.clone())
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&update_json(&outcome.applied.done, None, &checks))
                .unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        let mut text = format!(
            "updated to {} ({} steps).",
            report.latest.as_deref().unwrap_or("the new release"),
            outcome.applied.done.len()
        );
        for line in &waived {
            text.push_str(&format!("\nwaiver: {line}"));
        }
        text.push_str(&format!("\n\n{}", grammar::status_next(&dir)));
        println!("{text}");
    }
    Ok(())
}

/// `marula artifact verify|checksum` (Wave 60 lane W60-5). The verification a
/// release bootstrap runs before it executes anything.
fn artifact_command(action: ArtifactAction) -> anyhow::Result<()> {
    match action {
        ArtifactAction::Checksum { file } => {
            println!("{}  {}", update::checksum_file(&file)?, file.display());
            Ok(())
        }
        ArtifactAction::Verify {
            sums,
            signature,
            key,
            mldsa_key,
            mldsa_signature,
            identity,
            root,
        } => {
            let bytes =
                std::fs::read(&sums).with_context(|| format!("reading {}", sums.display()))?;
            match signature {
                Some(path) => {
                    let detached = std::fs::read_to_string(&path)
                        .with_context(|| format!("reading the signature at {}", path.display()))?;
                    if update::artifact::is_ssh_signature(&detached) {
                        let anchor = key.first().ok_or_else(|| {
                            anyhow::anyhow!(
                                "an OpenSSH signature needs --key <allowed_signers>. Trust is a \
                                 file the operator names, not a key this binary carries."
                            )
                        })?;
                        update::artifact::verify_ssh_signature(&sums, &path, anchor, &identity)?;
                        println!(
                            "OpenSSH signature verified for {identity} against {}",
                            anchor.display()
                        );
                    } else {
                        let keys = key
                            .iter()
                            .map(|key| update::read_public_key(key))
                            .collect::<Result<Vec<_>, _>>()?;
                        update::verify_signature(&keys, &bytes, &detached)?;
                        println!("ed25519 signature verified against {} key(s)", keys.len());
                    }
                }
                None => eprintln!(
                    "warning: no --signature/--key, so only the checksums are verified. A checksum \
                     proves the bytes arrived intact, not who published them."
                ),
            }
            let trusted_mldsa = update::read_mldsa_public_key_files(&mldsa_key)?;
            if trusted_mldsa.is_empty() {
                if let Some(explicit) = mldsa_signature {
                    anyhow::bail!(
                        "--mldsa-signature names {} but no --mldsa-key was given, so it cannot be verified",
                        explicit.display()
                    );
                }
                if let Some(sidecar) = update::mldsa_signature_beside(&sums) {
                    eprintln!(
                        "note: {} is present; pass --mldsa-key <mldsa65.pub> to verify its \
                         ML-DSA-65 signature. Only the Ed25519/OpenSSH signature was checked.",
                        sidecar.display()
                    );
                }
            } else {
                let path = match mldsa_signature {
                    Some(path) => path,
                    None => update::mldsa_signature_beside(&sums).ok_or_else(|| {
                        anyhow::anyhow!(
                            "--mldsa-key is configured, so an ML-DSA-65 signature is required. \
                             Expected {}.mldsa beside {}, or pass --mldsa-signature. Refusing to \
                             treat the checksum list as post-quantum verified without it.",
                            sums.display(),
                            sums.display()
                        )
                    })?,
                };
                let detached = std::fs::read_to_string(&path).with_context(|| {
                    format!("reading the ML-DSA-65 signature at {}", path.display())
                })?;
                update::verify_mldsa_signature(&trusted_mldsa, &bytes, &detached)?;
                println!(
                    "ML-DSA-65 signature verified against {} key(s)",
                    trusted_mldsa.len()
                );
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|error| anyhow::anyhow!("{} is not UTF-8: {error}", sums.display()))?;
            let count = update::verify_sums(text, &root)?;
            println!("verified {count} file(s) under {}", root.display());
            Ok(())
        }
        ArtifactAction::Keygen { out, public_out } => {
            let anchor =
                marula_core_cli::artifact_signing::generate_keypair(&out, public_out.as_deref())?;
            match public_out {
                Some(path) => {
                    eprintln!(
                        "wrote ML-DSA-65 secret key to {} (mode 0600) and public key to {}",
                        out.display(),
                        path.display()
                    );
                }
                None => {
                    eprintln!(
                        "wrote ML-DSA-65 secret key to {} (mode 0600); keep it offline or in release secrets",
                        out.display()
                    );
                    println!("{anchor}");
                }
            }
            Ok(())
        }
        ArtifactAction::Sign { key, input, out } => {
            let secret = marula_core_cli::artifact_signing::read_secret_key(&key)?;
            let bytes =
                std::fs::read(&input).with_context(|| format!("reading {}", input.display()))?;
            let signature = marula_core_cli::artifact_signing::sign_message(&secret, &bytes)?;
            let path = out
                .unwrap_or_else(|| std::path::PathBuf::from(format!("{}.mldsa", input.display())));
            std::fs::write(&path, format!("{signature}\n"))
                .with_context(|| format!("writing {}", path.display()))?;
            println!(
                "signed {} with ML-DSA-65; wrote {}",
                input.display(),
                path.display()
            );
            Ok(())
        }
        ArtifactAction::SignStatement {
            key,
            catalog,
            artifact_digest,
            manifest_sha256,
            out,
        } => {
            let secret = marula_core_cli::artifact_signing::read_secret_key(&key)?;
            let signature = match (catalog, artifact_digest, manifest_sha256) {
                (Some(catalog_path), None, None) => {
                    let text = std::fs::read_to_string(&catalog_path)
                        .with_context(|| format!("reading {}", catalog_path.display()))?;
                    let value: serde_json::Value = serde_json::from_str(&text)
                        .with_context(|| format!("{} is not JSON", catalog_path.display()))?;
                    marula_core_cli::artifact_signing::sign_catalog_statement(&secret, &value)?
                }
                (None, Some(digest), Some(manifest)) => {
                    let message = marula_core_cli::artifact_signing::statement_message_checked(
                        &digest, &manifest,
                    )?;
                    marula_core_cli::artifact_signing::sign_message(&secret, &message)?
                }
                _ => anyhow::bail!(
                    "pass either --catalog <catalog.json>, or both --artifact-digest <hex> and --manifest-sha256 <hex>"
                ),
            };
            if let Some(path) = out {
                std::fs::write(&path, format!("{signature}\n"))
                    .with_context(|| format!("writing {}", path.display()))?;
                eprintln!("wrote ML-DSA-65 statement signature to {}", path.display());
            } else {
                println!("{signature}");
            }
            Ok(())
        }
        ArtifactAction::VerifyMldsa {
            key,
            input,
            signature,
        } => {
            let trusted = update::read_mldsa_public_key_files(&key)?;
            let bytes =
                std::fs::read(&input).with_context(|| format!("reading {}", input.display()))?;
            let detached = std::fs::read_to_string(&signature)
                .with_context(|| format!("reading {}", signature.display()))?;
            update::verify_mldsa_signature(&trusted, &bytes, &detached)?;
            println!(
                "ML-DSA-65 signature verified against {} key(s)",
                trusted.len()
            );
            Ok(())
        }
    }
}

/// `marula data purge-org` (Wave 52 lane R6). The store is resolved from the
/// process environment exactly as core-api resolves it, so the verb deletes the
/// bytes the API wrote.
async fn data_command(action: DataAction) -> anyhow::Result<()> {
    match action {
        DataAction::PurgeOrg {
            org_id,
            requested_by,
            reason,
            confirm,
            dry_run,
            database_url,
        } => {
            let url = database_url
                .or_else(|| std::env::var("DATABASE_URL").ok())
                .unwrap_or_else(|| DEFAULT_DATABASE_URL.to_string());
            if !dry_run && std::env::var("OBJECT_STORE").is_err() {
                eprintln!(
                    "warning: OBJECT_STORE is unset, so the object leg targets the default local \
                     directory. Point the store variables at what core-api writes, or the receipt \
                     will say objects_incomplete."
                );
            }
            let choice = core_store::StoreChoice::from_env();
            let store = tokio::task::spawn_blocking(move || core_store::build(&choice)).await?;
            let args = data::PurgeArgs {
                org_id,
                requested_by,
                reason,
                confirm,
                dry_run,
            };
            data::purge_org(&url, store.as_ref(), &args).await
        }
        DataAction::RewrapSecrets {
            dry_run,
            confirm,
            batch_size,
            database_url,
        } => {
            let url = database_url
                .or_else(|| std::env::var("DATABASE_URL").ok())
                .unwrap_or_else(|| DEFAULT_DATABASE_URL.to_string());
            if batch_size <= 0 {
                anyhow::bail!("--batch-size must be at least 1 (0 would fetch nothing)");
            }
            let active = std::env::var("MARULA_SECRET_KEY").map_err(|_| {
                anyhow::anyhow!(
                    "MARULA_SECRET_KEY must be set to the active key being rotated to                      (64 hex chars)"
                )
            })?;
            let previous = std::env::var("MARULA_SECRET_KEY_PREVIOUS").ok();
            let key = core_api::config::SecretKey::from_hex(&active, previous.as_deref())
                .map_err(|error| anyhow::anyhow!(error))?;
            if std::env::var("OBJECT_STORE").is_err() {
                eprintln!(
                    "warning: OBJECT_STORE is unset, so the object leg targets the default local                      directory. Point the store variables at what core-api writes, or vault files                      will be reported unreadable."
                );
            }
            let choice = core_store::StoreChoice::from_env();
            let store = tokio::task::spawn_blocking(move || core_store::build(&choice)).await?;
            let args = secret_rewrap::RewrapArgs {
                dry_run,
                confirm,
                batch_size,
            };
            secret_rewrap::run(&url, store.as_ref(), &key, &args).await
        }
    }
}

/// `marula attachments backfill-verdicts` (Wave 55, follow-up F30). The store
/// and the scanner are resolved from the process environment exactly as
/// core-api resolves them, so the walk reads the bytes the API wrote and asks
/// the scanner the API asks.
async fn attachments_command(action: AttachmentAction) -> anyhow::Result<()> {
    match action {
        AttachmentAction::BackfillVerdicts {
            dry_run,
            confirm,
            org_id,
            batch_size,
            database_url,
        } => {
            let url = database_url
                .or_else(|| std::env::var("DATABASE_URL").ok())
                .unwrap_or_else(|| DEFAULT_DATABASE_URL.to_string());
            if std::env::var("OBJECT_STORE").is_err() {
                eprintln!(
                    "warning: OBJECT_STORE is unset, so the walk reads the default local \
                     directory. Point the store variables at what core-api writes, or every object \
                     reports unreadable."
                );
            }
            anyhow::ensure!(
                batch_size > 0,
                "--batch-size must be at least 1 (0 would fetch nothing and report success)"
            );
            let args = attachments::BackfillArgs {
                org_id,
                batch_size,
                dry_run,
                confirm,
            };
            attachments::backfill_verdicts(&url, &args).await
        }
    }
}

/// `marula deploy describe|profiles` (Wave 49 lane R7). Pure and synchronous:
/// it reads and writes files, never the network or the database.
async fn deploy_command(action: DeployAction) -> anyhow::Result<()> {
    match action {
        DeployAction::Describe {
            json,
            profile,
            database_url,
            out,
        } => {
            let database_url = database_url.or_else(|| std::env::var("DATABASE_URL").ok());
            let text = if json {
                deploy::describe_json_probed(profile.as_deref(), database_url.as_deref()).await?
            } else {
                deploy::describe_summary_probed(database_url.as_deref()).await
            };
            match out {
                Some(path) => {
                    std::fs::write(&path, text)
                        .with_context(|| format!("write {}", path.display()))?;
                    println!("wrote {}", path.display());
                }
                None => println!("{text}"),
            }
        }
        DeployAction::Profiles { dir } => {
            for path in deploy::write_profiles(&dir)? {
                println!("wrote {}", path.display());
            }
        }
    }
    Ok(())
}

/// The arguments that decide where images come from and what happens after an
/// exit. Named because the tuple is too wide to read at the call site and too
/// easy to transpose.
type ImageShape = (
    Option<String>,
    Option<String>,
    Vec<String>,
    Option<std::path::PathBuf>,
    Option<String>,
);

/// `marula tls ...` (internal transport TLS).
///
/// Blocking on purpose: certificate generation is a few milliseconds of CPU
/// and the probe drives one blocking socket. The dispatch runs this on a
/// blocking thread so the async workers the rest of the binary carries are not
/// held while it waits.
fn tls_command(action: TlsAction) -> anyhow::Result<()> {
    core_tls::audit::with_source("cli", move || tls_command_inner(action))
}

fn tls_command_inner(action: TlsAction) -> anyhow::Result<()> {
    match action {
        TlsAction::Init {
            dir,
            force,
            replace_root,
        } => {
            if force && !replace_root && core_tls::ca_cert_path(&dir).exists() {
                anyhow::bail!(
                    "refusing to replace the live root CA in {} with --force. Run `marula tls ca rotate --stage --dir {}` for a dual-trust rollover, or pass --replace-root as well to replace it outright",
                    dir.display(),
                    dir.display()
                );
            }
            let generation = core_tls::cert::init(&dir, force)?;
            println!("generated an internal CA in {}", generation.dir.display());
            print_generation(&generation);
            print_warning(generation.audit_warning.clone());
            print_warning(generation.public_warning.clone());
            write_tls_status_snapshot(&dir).map_err(|error| {
                snapshot_failure_after(&dir, "transport TLS initialization completed", error)
            })?;
            Ok(())
        }
        TlsAction::Status {
            dir,
            json,
            write_snapshot,
            allow_unhealthy,
        } => {
            if write_snapshot {
                write_tls_status_snapshot(&dir)?;
            }
            let status = core_tls::lifecycle::status(&dir);
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_tls_status(&status);
            }
            if !status.ok && !allow_unhealthy {
                anyhow::bail!(
                    "transport TLS status found {} problem(s); {}",
                    status.problems.len().max(1),
                    status.fix_command
                );
            }
            Ok(())
        }
        TlsAction::Rotate {
            dir,
            apply,
            dry_run,
            compose_file,
            env_file,
            project,
        } => {
            if apply || dry_run {
                let options = tls_apply::ApplyOptions::new(compose_file, env_file, project);
                let mut runner = tls_apply::SystemRunner;
                let result =
                    tls_apply::perform_rotation(&dir, &mut runner, &options, None, dry_run);
                let snapshot_result = if dry_run {
                    Ok(())
                } else {
                    write_tls_status_snapshot(&dir)
                };
                match result {
                    Ok(message) => {
                        println!("{message}");
                        snapshot_result.map_err(|error| {
                            snapshot_failure_after(&dir, "transport TLS rotation completed", error)
                        })?;
                        Ok(())
                    }
                    Err(error) => {
                        if let Err(snapshot_error) = snapshot_result {
                            eprintln!(
                                "warning: transport TLS rotation failed and the status snapshot could not be written: {snapshot_error}"
                            );
                        }
                        Err(anyhow::Error::msg(error))
                    }
                }
            } else {
                let result = core_tls::cert::rotate(&dir);
                let snapshot_result = write_tls_status_snapshot(&dir);
                match result {
                    Ok(generation) => {
                        println!(
                            "reissued every leaf from the CA in {} (the root did not change)",
                            generation.dir.display()
                        );
                        print_generation(&generation);
                        print_warning(generation.audit_warning.clone());
                        print_warning(generation.public_warning.clone());
                        snapshot_result.map_err(|error| {
                            snapshot_failure_after(
                                &dir,
                                "transport TLS leaf rotation completed",
                                error,
                            )
                        })?;
                        Ok(())
                    }
                    Err(error) => {
                        if let Err(snapshot_error) = snapshot_result {
                            eprintln!(
                                "warning: transport TLS leaf rotation failed and the status snapshot could not be written: {snapshot_error}"
                            );
                        }
                        Err(error.into())
                    }
                }
            }
        }
        TlsAction::Renew {
            dir,
            within,
            apply,
            dry_run,
            compose_file,
            env_file,
            project,
        } => {
            if apply || dry_run {
                let options = tls_apply::ApplyOptions::new(compose_file, env_file, project);
                let mut runner = tls_apply::SystemRunner;
                let result =
                    tls_apply::perform_renewal(&dir, &mut runner, &options, None, dry_run, within);
                let snapshot_result = if dry_run {
                    Ok(())
                } else {
                    write_tls_status_snapshot(&dir)
                };
                match result {
                    Ok(message) => {
                        println!("{message}");
                        snapshot_result.map_err(|error| {
                            snapshot_failure_after(&dir, "transport TLS renewal completed", error)
                        })?;
                        Ok(())
                    }
                    Err(error) => {
                        if let Err(snapshot_error) = snapshot_result {
                            eprintln!(
                                "warning: transport TLS renewal failed and the status snapshot could not be written: {snapshot_error}"
                            );
                        }
                        Err(anyhow::Error::msg(error))
                    }
                }
            } else {
                let outcome = core_tls::lifecycle::renew_now(&dir, within);
                let snapshot_result = write_tls_status_snapshot(&dir);
                match outcome {
                    Ok(outcome) => {
                        println!("{}", outcome.summary);
                        print_warning(outcome.audit_warning.clone());
                        print_warning(outcome.public_warning.clone());
                        snapshot_result.map_err(|error| {
                            snapshot_failure_after(&dir, "transport TLS renewal completed", error)
                        })?;
                        Ok(())
                    }
                    Err(error) => {
                        if let Err(snapshot_error) = snapshot_result {
                            eprintln!(
                                "warning: transport TLS renewal failed and the status snapshot could not be written: {snapshot_error}"
                            );
                        }
                        Err(error.into())
                    }
                }
            }
        }
        TlsAction::Sync { dir } => {
            let warning = core_tls::cert::sync_staging(&dir)?;
            println!(
                "refreshed the public TLS staging directory {} (ca.crt and leaves, no ca.key)",
                dir.join(core_tls::STAGING_DIR).display()
            );
            print_warning(warning);
            Ok(())
        }
        TlsAction::Ca { action } => match action {
            CaAction::Rotate {
                dir,
                stage,
                commit,
                overlap_days,
                force,
            } => {
                match (stage, commit) {
                    (true, false) => {
                        let generation =
                            core_tls::lifecycle::stage_ca_rollover_now(&dir, overlap_days)?;
                        println!(
                            "staged a new internal root in {}; both roots stay trusted until `marula tls ca rotate --commit --dir {}` retires the old one",
                            generation.dir.display(),
                            dir.display()
                        );
                        print_generation(&generation);
                        print_warning(generation.audit_warning.clone());
                        print_warning(generation.public_warning.clone());
                    }
                    (false, true) => {
                        let generation = core_tls::lifecycle::commit_ca_rollover_now(&dir, force)?;
                        println!(
                            "committed the CA rollover in {}; the retired root is no longer trusted\nrun `marula tls rotate --dir {} --apply --env-file <install>/marula.env --compose-file deploy/docker-compose.yml --project marula` to replace the dual-trust copies in running services with the new root alone",
                            generation.dir.display(),
                            dir.display()
                        );
                        print_generation(&generation);
                        print_warning(generation.audit_warning.clone());
                        print_warning(generation.public_warning.clone());
                    }
                    _ => anyhow::bail!("pass exactly one of --stage or --commit"),
                }
                write_tls_status_snapshot(&dir).map_err(|error| {
                    snapshot_failure_after(&dir, "transport TLS CA rollover completed", error)
                })?;
                Ok(())
            }
        },
        TlsAction::Backup {
            dir,
            out,
            passphrase_file,
        } => {
            let passphrase = read_backup_passphrase(passphrase_file.as_deref())?;
            let audit_warning = core_tls::lifecycle::write_ca_backup(&dir, &out, &passphrase)?;
            println!(
                "wrote an encrypted CA backup to {} (0600); keep it offline and copy neither key into a service volume",
                out.display()
            );
            print_warning(audit_warning);
            Ok(())
        }
        TlsAction::Restore {
            dir,
            input,
            passphrase_file,
        } => {
            let text = std::fs::read_to_string(&input)
                .with_context(|| format!("reading the CA backup at {}", input.display()))?;
            let passphrase = read_backup_passphrase(passphrase_file.as_deref())?;
            let (cert, key) = core_tls::lifecycle::read_ca_backup(&text, &passphrase)?;
            let generation = core_tls::lifecycle::restore_ca(&dir, &cert, &key)?;
            println!(
                "restored the internal CA into {}; issue fresh leaves with `marula tls rotate --dir {}`",
                generation.dir.display(),
                dir.display()
            );
            print_warning(generation.audit_warning.clone());
            print_warning(generation.public_warning.clone());
            write_tls_status_snapshot(&dir).map_err(|error| {
                snapshot_failure_after(&dir, "transport TLS CA restore completed", error)
            })?;
            Ok(())
        }
        TlsAction::Audit { dir, json } => {
            let trail = core_tls::audit::read(&dir)
                .with_context(|| format!("reading the TLS audit trail in {}", dir.display()))?;
            for damaged in &trail.damaged {
                eprintln!(
                    "warning: audit trail line {} is damaged and was skipped: {}",
                    damaged.line, damaged.reason
                );
            }
            let records = trail.records;
            if json {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else if records.is_empty() {
                println!(
                    "no certificate lifecycle audit records in {}",
                    dir.display()
                );
            } else {
                for record in &records {
                    println!("{}", core_tls::audit::render(record));
                }
            }
            Ok(())
        }
        TlsAction::Probe {
            target,
            servername,
            starttls,
            ca,
            link,
            all,
            env_file,
            timeout_secs,
            json,
        } => tls_probe(ProbeRequest {
            target,
            servername,
            starttls,
            ca,
            link,
            all,
            env_file,
            timeout_secs,
            json,
        }),
    }
}

fn print_warning(warning: Option<String>) {
    if let Some(warning) = warning {
        eprintln!("warning: {warning}");
    }
}

fn write_tls_status_snapshot(dir: &std::path::Path) -> anyhow::Result<()> {
    core_tls::snapshot::write_status_snapshot(dir)
        .map(|_| ())
        .map_err(|error| anyhow::anyhow!("{error}"))
}

/// A snapshot failure after the TLS mutation itself already completed. The
/// message names the finished operation and the recovery command so the
/// operator repairs the snapshot path instead of repeating a completed (and
/// non-repeatable) mutation.
fn snapshot_failure_after(
    dir: &std::path::Path,
    completed: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    anyhow::anyhow!(
        "{completed}, but the status snapshot could not be written: {error}. Repair the snapshot path and run `marula tls status --write-snapshot --dir \"{}\"` to refresh it; do not repeat the completed operation.",
        dir.display()
    )
}

fn read_backup_passphrase(file: Option<&std::path::Path>) -> anyhow::Result<String> {
    if let Some(file) = file {
        let text = std::fs::read_to_string(file)
            .with_context(|| format!("reading the passphrase file {}", file.display()))?;
        let passphrase = text.trim_end_matches(['\r', '\n']).to_string();
        anyhow::ensure!(
            !passphrase.is_empty(),
            "the passphrase file {} is empty",
            file.display()
        );
        return Ok(passphrase);
    }
    if let Ok(passphrase) = std::env::var("MARULA_TLS_BACKUP_PASSPHRASE") {
        anyhow::ensure!(
            !passphrase.is_empty(),
            "MARULA_TLS_BACKUP_PASSPHRASE is empty"
        );
        return Ok(passphrase);
    }
    anyhow::bail!(
        "passphrase required: set MARULA_TLS_BACKUP_PASSPHRASE or pass --passphrase-file <file>"
    );
}

fn print_tls_status(status: &core_tls::lifecycle::Status) {
    println!("Transport TLS at {}", status.dir);
    println!(
        "Overall  {}",
        if !status.ok {
            "FAIL"
        } else if status.has_warnings {
            "warning"
        } else {
            "ok"
        }
    );
    match (&status.ca.fingerprint_sha256, &status.ca.subject) {
        (Some(fingerprint), Some(subject)) => {
            println!(
                "CA       SHA-256 {} · {} · expires {} · {} day(s) remaining{}",
                fingerprint,
                subject,
                status.ca.not_after.as_deref().unwrap_or("unknown"),
                status.ca.days_remaining.unwrap_or(0),
                if status.ca.expired {
                    " · EXPIRED"
                } else if status.ca.key_matches_cert {
                    ""
                } else {
                    " · KEY MISMATCH"
                }
            );
        }
        _ => println!(
            "CA       missing or unreadable ({})",
            status.ca.error.as_deref().unwrap_or("unknown error")
        ),
    }
    if !status.ca.previous_fingerprints.is_empty() {
        println!(
            "Previous root(s): {}",
            status.ca.previous_fingerprints.join(", ")
        );
    }
    println!(
        "Bundle   {}",
        if status.bundle.ok {
            "carries the internal CA after the public roots".to_string()
        } else {
            format!(
                "FAIL — {}",
                status.bundle.error.as_deref().unwrap_or("not usable")
            )
        }
    );
    println!("Leaves:");
    for leaf in &status.leaves {
        let state = match leaf.severity {
            core_tls::lifecycle::Severity::Ok => "ok",
            core_tls::lifecycle::Severity::Warning => "warning",
            core_tls::lifecycle::Severity::Failure => "FAIL",
        };
        match (&leaf.subject, leaf.not_after.as_deref()) {
            (Some(subject), Some(not_after)) if leaf.present => {
                println!(
                    "  {:<24} {:<7} {} · expires {} · {} day(s) · CA verify {} · SANs [{}]",
                    leaf.service,
                    state,
                    subject,
                    not_after,
                    leaf.days_remaining.unwrap_or(0),
                    if leaf.verifies_against_ca {
                        "yes"
                    } else {
                        "NO"
                    },
                    leaf.dns_names.join(", ")
                );
            }
            _ => println!(
                "  {:<24} {:<7} {}",
                leaf.service,
                state,
                leaf.error.as_deref().unwrap_or("missing")
            ),
        }
        if leaf.drift {
            println!(
                "      drift: missing [{}], extra [{}]",
                leaf.missing_dns_names.join(", "),
                leaf.extra_dns_names.join(", ")
            );
        }
        if leaf.present && (!leaf.key_present || !leaf.key_matches_cert) {
            println!("      private key missing, unreadable or does not match the certificate");
        }
    }
    println!(
        "Rollover {}",
        match status.rollover.state.as_str() {
            "staged" => format!(
                "staged · commit after {} · old root {} · new root {}{}",
                status.rollover.commit_after.as_deref().unwrap_or("unknown"),
                status
                    .rollover
                    .old_fingerprint
                    .as_deref()
                    .unwrap_or("unknown"),
                status
                    .rollover
                    .new_fingerprint
                    .as_deref()
                    .unwrap_or("unknown"),
                if status.rollover.due { " · due" } else { "" }
            ),
            "committed" => format!(
                "committed at {} · old root {} retired",
                status.rollover.committed_at.as_deref().unwrap_or("unknown"),
                status
                    .rollover
                    .old_fingerprint
                    .as_deref()
                    .unwrap_or("unknown")
            ),
            _ => "none".to_string(),
        }
    );
    match &status.schedule {
        Some(schedule) => println!(
            "Schedule {} ({}) · {}",
            schedule.schedule, schedule.runner, schedule.command
        ),
        None => println!("Schedule not installed (run `marula tls renew --dir {}` from cron or the installer's timer)", status.dir),
    }
    match &status.last_renewal {
        Some(last) => println!(
            "Renewal  last run {} · {} · {}",
            last.last_run, last.result, last.summary
        ),
        None => println!("Renewal  no result recorded yet"),
    }
    if !status.problems.is_empty() {
        println!("Problems:");
        for problem in &status.problems {
            println!("  - {problem}");
        }
    }
}

fn print_generation(generation: &core_tls::cert::Generation) {
    println!("  ca:     {}", generation.ca_cert.display());
    println!("  ca key: {} (0600)", generation.ca_key.display());
    println!(
        "  bundle: {} ({} public roots, then the internal CA)",
        generation.bundle.display(),
        core_tls::cert::public_root_count()
    );
    for leaf in &generation.leaves {
        println!(
            "  leaf:   {} -> {}  [{}]",
            leaf.service,
            leaf.cert.display(),
            leaf.dns_names.join(", ")
        );
    }
    println!("running services are reloaded with `marula tls rotate --dir <dir> --apply`.");
}

struct ProbeRequest {
    target: Option<String>,
    servername: Option<String>,
    starttls: Option<String>,
    ca: Option<std::path::PathBuf>,
    link: Option<String>,
    all: bool,
    env_file: Option<std::path::PathBuf>,
    timeout_secs: u64,
    json: bool,
}

fn read_env_file_into(
    path: &std::path::Path,
    env: &mut std::collections::BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading env file {}", path.display()))?;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_start_matches("export ").trim();
        if key.is_empty() {
            continue;
        }
        env.insert(key.to_owned(), parse_env_value(value));
    }
    Ok(())
}

/// Parse one env-file value the way Compose does for the cases the probe cares
/// about: strip an unquoted `#` comment (outside quotes) and remove matching
/// surrounding quotes while preserving literal `#` inside quoted values.
fn parse_env_value(raw: &str) -> String {
    let raw = raw.trim();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut end = raw.len();
    let mut previous: Option<char> = None;
    for (index, character) in raw.char_indices() {
        if escaped {
            escaped = false;
            previous = Some(character);
            continue;
        }
        match quote {
            Some('"') => {
                if character == '\\' {
                    escaped = true;
                } else if character == '"' {
                    quote = None;
                }
            }
            Some(open) => {
                if character == open {
                    quote = None;
                }
            }
            None => {
                if character == '"' || character == '\'' {
                    quote = Some(character);
                } else if character == '#'
                    && (previous.is_none_or(|prior| prior.is_whitespace())
                        || matches!(previous, Some('"') | Some('\'')))
                {
                    end = index;
                    break;
                }
            }
        }
        previous = Some(character);
    }
    let value = raw[..end].trim();
    if value.len() >= 2 {
        let first = value.as_bytes()[0];
        let last = value.as_bytes()[value.len() - 1];
        if first == b'"' && last == b'"' {
            return unescape_double_quoted(&value[1..value.len() - 1]);
        }
        if first == b'\'' && last == b'\'' {
            return value[1..value.len() - 1].to_owned();
        }
    }
    value.to_owned()
}

fn unescape_double_quoted(value: &str) -> String {
    let mut unescaped = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            unescaped.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => unescaped.push('\n'),
            Some('r') => unescaped.push('\r'),
            Some('t') => unescaped.push('\t'),
            Some('"') => unescaped.push('"'),
            Some('\\') => unescaped.push('\\'),
            Some('$') => unescaped.push('$'),
            Some(other) => {
                unescaped.push('\\');
                unescaped.push(other);
            }
            None => unescaped.push('\\'),
        }
    }
    unescaped
}

fn resolve_smtp_trust_bundle(
    env: &std::collections::BTreeMap<String, String>,
    ca: Option<&std::path::Path>,
) -> Result<(std::path::PathBuf, Vec<u8>), String> {
    if let Some(path) = env
        .get("SMTP_TLS_CA")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
    {
        return std::fs::read(&path)
            .map(|bytes| (path.clone(), bytes))
            .map_err(|error| format!("reading SMTP trust bundle {}: {error}", path.display()));
    }
    resolve_trust_bundle(ca).map_err(|error| format!("{error:#}"))
}

fn tls_probe(request: ProbeRequest) -> anyhow::Result<()> {
    let ProbeRequest {
        target,
        servername,
        starttls,
        ca,
        link,
        all,
        env_file,
        timeout_secs,
        json,
    } = request;
    let timeout = std::time::Duration::from_secs(timeout_secs.max(1));
    if all || link.is_some() {
        let mut env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        if let Some(path) = env_file.as_deref() {
            read_env_file_into(path, &mut env)?;
        }
        let mut inventory = if all {
            core_tls::links::link_inventory(&env)?
        } else {
            let name = link
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("--link needs a link name"))?;
            let spec = core_tls::links::resolve_link(name, &env)?;
            core_tls::links::LinkInventory {
                enabled: vec![spec],
                skipped: Vec::new(),
            }
        };
        let links = std::mem::take(&mut inventory.enabled);
        if links.is_empty() {
            let skipped: Vec<String> = inventory
                .skipped
                .iter()
                .map(|skip| format!("{}: {}", skip.name, skip.reason))
                .collect();
            anyhow::bail!(
                "no internal links are enabled in this environment ({})",
                skipped.join("; ")
            );
        }
        // Resolve each trust source into a per-link Result so an unreadable
        // relay bundle cannot abort the internal probes, and an SMTP-only
        // probe never requires the internal CA it does not use.
        let internal_bundle = if links.iter().any(|link| link.name != "smtp") {
            Some(resolve_trust_bundle(ca.as_deref()).map_err(|error| format!("{error:#}")))
        } else {
            None
        };
        let smtp_bundle = if links.iter().any(|link| link.name == "smtp") {
            Some(resolve_smtp_trust_bundle(&env, ca.as_deref()))
        } else {
            None
        };
        if !json {
            for skip in &inventory.skipped {
                println!("skip  {:<16} {}", skip.name, skip.reason);
            }
            if links.iter().all(|link| link.name != "smtp") {
                if let Some(Ok((path, _))) = &internal_bundle {
                    println!(
                        "probing {} internal link(s) with trust {}",
                        links.len(),
                        path.display()
                    );
                } else {
                    println!("probing {} internal link(s)", links.len());
                }
            } else {
                println!("probing {} internal link(s)", links.len());
            }
        }
        let mut outcomes = Vec::new();
        let mut failures = 0usize;
        for link in &links {
            let result: Result<core_tls::probe::Report, String> = if link.name == "smtp" {
                match smtp_bundle.as_ref() {
                    Some(Ok((_, bundle))) => core_tls::links::probe_link(link, bundle, timeout)
                        .map_err(|e| e.to_string()),
                    Some(Err(error)) => Err(error.clone()),
                    None => Err("SMTP trust bundle was not resolved".to_string()),
                }
            } else {
                match internal_bundle.as_ref() {
                    Some(Ok((_, bundle))) => core_tls::links::probe_link(link, bundle, timeout)
                        .map_err(|e| e.to_string()),
                    Some(Err(error)) => Err(error.clone()),
                    None => Err("internal trust bundle was not resolved".to_string()),
                }
            };
            let ok = matches!(&result, Ok(report) if report.is_hybrid());
            if !ok {
                failures += 1;
            }
            if !json {
                let starttls = match link.starttls {
                    None => "none",
                    Some(core_tls::probe::StartTls::Postgres) => "postgres",
                    Some(core_tls::probe::StartTls::Smtp) => "smtp",
                };
                match &result {
                    Ok(report) if report.is_hybrid() => println!(
                        "ok    {:<16} {} as {:?} ({starttls}) · {} · {} · key exchange {} · leaf {}",
                        link.name,
                        link.target(),
                        link.servername,
                        report.protocol_version,
                        report.cipher_suite,
                        report
                            .key_exchange_group
                            .as_deref()
                            .unwrap_or("none"),
                        report.leaf_fingerprint_sha256.as_deref().unwrap_or("unknown")
                    ),
                    Ok(report) => println!(
                        "FAIL  {:<16} {} as {:?} ({starttls}) · negotiated {} · {} · key exchange {} · required {} · leaf {}",
                        link.name,
                        link.target(),
                        link.servername,
                        report.protocol_version,
                        report.cipher_suite,
                        report
                            .key_exchange_group
                            .as_deref()
                            .unwrap_or("none"),
                        core_tls::REQUIRED_KX_GROUP_NAME,
                        report.leaf_fingerprint_sha256.as_deref().unwrap_or("unknown")
                    ),
                    Err(error) => println!(
                        "FAIL  {:<16} {} as {:?} ({starttls}) · {error}",
                        link.name,
                        link.target(),
                        link.servername
                    ),
                }
            }
            outcomes.push((link, result));
        }
        if json {
            let mut rows: Vec<serde_json::Value> = inventory
                .skipped
                .iter()
                .map(|skip| {
                    serde_json::json!({
                        "link": skip.name,
                        "probed": false,
                        "skipped": skip.reason,
                    })
                })
                .collect();
            rows.extend(outcomes.iter().map(|(link, result)| {
                let starttls = link.starttls.map(|mode| match mode {
                    core_tls::probe::StartTls::Postgres => "postgres",
                    core_tls::probe::StartTls::Smtp => "smtp",
                });
                match result {
                    Ok(report) => serde_json::json!({
                        "link": link.name,
                        "target": link.target(),
                        "servername": link.servername,
                        "starttls": starttls,
                        "probed": true,
                        "ok": report.is_hybrid(),
                        "protocol": report.protocol_version,
                        "cipher": report.cipher_suite,
                        "key_exchange_group": report.key_exchange_group,
                        "hybrid": report.is_hybrid(),
                        "leaf_sha256": report.leaf_fingerprint_sha256,
                        "required_group": core_tls::REQUIRED_KX_GROUP_NAME,
                    }),
                    Err(error) => serde_json::json!({
                        "link": link.name,
                        "target": link.target(),
                        "servername": link.servername,
                        "starttls": starttls,
                        "probed": true,
                        "ok": false,
                        "hybrid": false,
                        "required_group": core_tls::REQUIRED_KX_GROUP_NAME,
                        "error": error.to_string(),
                    }),
                }
            }));
            println!("{}", serde_json::to_string_pretty(&rows)?);
        }
        if failures > 0 {
            anyhow::bail!(
                "{failures} of {} internal link(s) failed the verified hybrid handshake",
                links.len()
            );
        }
        return Ok(());
    }

    let target = target
        .ok_or_else(|| anyhow::anyhow!("pass a host:port target, --link <name>, or --all"))?;
    let (host, port) = parse_host_port(&target)?;
    let servername = servername.unwrap_or_else(|| host.clone());
    let preamble = match starttls.as_deref() {
        None => None,
        Some("postgres") => Some(core_tls::probe::StartTls::Postgres),
        Some("smtp") => Some(core_tls::probe::StartTls::Smtp),
        Some(other) => {
            anyhow::bail!("--starttls takes `postgres` or `smtp`, not {other:?}")
        }
    };
    let (bundle_path, bundle) = resolve_trust_bundle(ca.as_deref())?;

    if !json {
        println!(
            "probing {host}:{port} as {servername:?} (trust: {})",
            bundle_path.display()
        );
    }
    let report = core_tls::probe::probe_with_deadline(
        core_tls::probe::Target {
            host: &host,
            port,
            servername: &servername,
            starttls: preamble,
        },
        &bundle,
        timeout,
    )?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "target": format!("{host}:{port}"),
                "servername": servername,
                "ok": report.is_hybrid(),
                "protocol": report.protocol_version,
                "cipher": report.cipher_suite,
                "key_exchange_group": report.key_exchange_group,
                "hybrid": report.is_hybrid(),
                "leaf_sha256": report.leaf_fingerprint_sha256,
                "required_group": core_tls::REQUIRED_KX_GROUP_NAME,
            }))?
        );
    } else {
        println!(
            "TLS {} · cipher {} · key exchange {} · leaf {}",
            report.protocol_version,
            report.cipher_suite,
            report.key_exchange_group.as_deref().unwrap_or("none"),
            report
                .leaf_fingerprint_sha256
                .as_deref()
                .unwrap_or("unknown")
        );
    }
    report.ensure_hybrid()?;
    if !json {
        println!(
            "hybrid post-quantum key exchange confirmed ({})",
            core_tls::REQUIRED_KX_GROUP_NAME
        );
    }
    Ok(())
}

fn parse_host_port(target: &str) -> anyhow::Result<(String, u16)> {
    let (host, port) = target.rsplit_once(':').ok_or_else(|| {
        anyhow::anyhow!("`{target}` is not host:port — for example postgres:5432")
    })?;
    // `[::1]:443` splits to `[::1]`; strip the brackets so the DNS/SNI name
    // is what the certificate is checked against.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    anyhow::ensure!(!host.is_empty(), "`{target}` names no host");
    let port: u16 = port
        .parse()
        .with_context(|| format!("`{port}` is not a TCP port (0-65535)"))?;
    Ok((host.to_owned(), port))
}

/// Resolve the trust bundle the probe verifies against. An explicit `--ca`
/// wins; otherwise the same environment contract the services use
/// (`SSL_CERT_FILE`), then the generation directory, then the container mount.
fn resolve_trust_bundle(
    explicit: Option<&std::path::Path>,
) -> anyhow::Result<(std::path::PathBuf, Vec<u8>)> {
    let candidates: Vec<std::path::PathBuf> = match explicit {
        Some(path) => vec![path.to_path_buf()],
        None => {
            let mut candidates = Vec::new();
            if let Ok(path) = std::env::var("SSL_CERT_FILE") {
                if !path.is_empty() {
                    candidates.push(std::path::PathBuf::from(path));
                }
            }
            candidates
                .push(std::path::PathBuf::from(core_tls::HOST_TLS_DIR).join(core_tls::BUNDLE_FILE));
            candidates.push(
                std::path::PathBuf::from(core_tls::CONTAINER_TLS_DIR).join(core_tls::BUNDLE_FILE),
            );
            candidates
        }
    };

    for path in &candidates {
        match std::fs::read(path) {
            Ok(bytes) => return Ok((path.clone(), bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(anyhow::Error::new(error)
                    .context(format!("reading the trust bundle at {}", path.display())))
            }
        }
    }

    let tried = candidates
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    anyhow::bail!(
        "no trust bundle found (tried {tried}); run `marula tls init` or pass --ca <bundle.crt>"
    )
}
/// `marula install` (Wave 60 lane W60-2): the recommendation, the plan, and,
/// with `--apply`, the execution. ADR 0026: one target per host, and `--apply`
/// runs exactly the steps the dry run printed.
#[allow(clippy::too_many_arguments)]
async fn install_command(
    profile: Option<String>,
    dry_run: bool,
    apply: bool,
    dir: std::path::PathBuf,
    set: Vec<String>,
    compose_file: std::path::PathBuf,
    memory_mb: Option<u32>,
    wizard: (bool, u16, std::path::PathBuf, bool),
    shape: ImageShape,
    allow_unfit: bool,
) -> anyhow::Result<()> {
    use install::DeploymentTarget as _;

    anyhow::ensure!(
        !(dry_run && apply),
        "--dry-run prints the plan; --apply executes it. Pick one."
    );

    let (ui, port, ui_dir, no_open) = wizard;
    if ui {
        anyhow::ensure!(
            !dry_run && !apply && set.is_empty() && profile.is_none(),
            "--ui serves the wizard, which plans and applies on its own. Drop --dry-run, \
             --apply, --set and --profile; the wizard asks for the same things."
        );
        return install::server::serve(install::server::Options {
            dir,
            compose_file,
            memory_mb,
            port,
            ui_dir,
            open: !no_open,
        })
        .await;
    }

    let descriptor = deploy::descriptor();
    let facts = install::HostFacts::detect(&dir).with_declared_memory(memory_mb);
    let recommendation = install::recommend(&descriptor, &facts);
    // What this directory already is. Without a record, the env file names the
    // shape it holds; with neither, this is a new install. The read runs on a
    // blocking worker so planning never stalls the async runtime.
    let baseline_dir = dir.clone();
    let fallback_version = descriptor.core_version;
    let baseline = tokio::task::spawn_blocking(move || {
        install::record::baseline(&baseline_dir, fallback_version)
    })
    .await
    .map_err(|error| anyhow::anyhow!("reading the install failed: {error}"))?;
    if let Some(reason) = baseline.refusal {
        anyhow::bail!("this directory holds an install this build cannot read: {reason}");
    }
    // A legacy install with no shape marker could be split or demo. Guessing
    // split drops the demo's overlay and loopback binding, so the operator has
    // to name the shape.
    if profile.is_none() && baseline.source == Some("adopted") && baseline.profile.is_none() {
        anyhow::bail!(
            "{} holds an install with no install record and no shape marker in marula.env, so \
             split and demo cannot be told apart. Pass --profile <shape> to say which it is.",
            dir.display()
        );
    }
    let kept_installed = profile.is_none() && baseline.profile.is_some();

    let chosen = match profile
        .clone()
        .or_else(|| baseline.profile.clone())
        .or_else(|| recommendation.profile.clone())
    {
        Some(name) => name,
        // With the floors waived there is nothing to recommend, and refusing here
        // is the same bug the flag exists to prevent: a CI host or a deliberately
        // small box is what asks for it.
        None if allow_unfit => descriptor
            .profiles
            .iter()
            .find(|candidate| candidate.name != install::plan::DEMO_PROFILE)
            .map(|candidate| candidate.name.to_string())
            .unwrap_or_default(),
        None => {
            let mut out =
                String::from("no shipped profile fits this host. What each one needs beyond it:\n");
            for shipped in &descriptor.profiles {
                let missing = install::plan::missing_for(shipped, &facts);
                if !missing.is_empty() {
                    out.push_str(&format!("  {}: {}\n", shipped.name, missing.join("; ")));
                }
            }
            if facts.ram_mb.is_none() {
                out.push_str(
                    "\nThis platform publishes no memory reading, so every profile was \
                     refused on memory. Declare it with --memory-mb or \
                     MARULA_HOST_MEMORY_MB, and the same host can be scored again.\n",
                );
            }
            out.push_str(
                "A smaller box can still run `all-in-one` with cloud embeddings: set \
                 MARULA_EMBEDDING_PROVIDER=openai and MARULA_EMBEDDING_API_KEY, then \
                 name a host that meets its cores and disk floors.",
            );
            anyhow::bail!("{out}");
        }
    };

    let mut selection = install::Selection::new(chosen.clone(), &dir);
    baseline.apply_to(&mut selection);
    // The `install` command is the one place a real volume matters, so this is
    // where the plan is allowed to look at the host.
    selection.probe_volumes = true;
    for assignment in &set {
        selection.set(assignment)?;
    }

    let (images, image_base, image_digest, image_manifest, restart) = shape;
    if let Some(raw) = &images {
        selection.images = install::plan::ImageSource::parse(raw)
            .ok_or_else(|| anyhow::anyhow!("--images takes `build` or `registry`, not `{raw}`"))?;
    }
    // A digest named on the command line is the one thing neither the record nor
    // the bundle may overwrite, so it is collected now and applied last.
    let mut explicit_digests = Vec::new();
    for pair in &image_digest {
        let (service, digest) = pair.split_once('=').ok_or_else(|| {
            anyhow::anyhow!("--image-digest takes `service=sha256:...`, not `{pair}`")
        })?;
        explicit_digests.push((service.trim().to_string(), digest.trim().to_string()));
    }
    // The recorded prefix is the operator's registry choice, so a mirror stays
    // the source. A bundle is this release's content, and it is only read when
    // this run is a fresh install or the operator asked for an image change: an
    // ordinary re-apply keeps the digests the record already has, so a stale
    // `release.json` left in the directory cannot downgrade the images.
    let image_change_requested = images.is_some()
        || image_base.is_some()
        || !image_digest.is_empty()
        || image_manifest.is_some();
    let bundle = if selection.images == install::plan::ImageSource::Registry
        && (baseline.source.is_none() || image_change_requested)
    {
        let bundle_dir = dir.clone();
        tokio::task::spawn_blocking(move || {
            install::release::resolve(&bundle_dir, image_manifest.as_deref())
        })
        .await
        .map_err(|error| anyhow::anyhow!("reading the release bundle failed: {error}"))?
        .map_err(|reason| anyhow::anyhow!(reason))?
    } else {
        None
    };
    let bundle_version = bundle.as_ref().and_then(|bundle| bundle.version.clone());
    let choices = install::record::merge_images(image_base, &explicit_digests, &baseline, bundle);
    // Compare the result with the record, not the request: passing the digest
    // an install already runs, or a bundle carrying those digests, changes
    // nothing and must stay an ordinary re-apply.
    let changes_image_content = choices.digests != baseline.image_digests;
    if baseline.source.is_some()
        && selection.images == install::plan::ImageSource::Registry
        && changes_image_content
        && bundle_version.is_none()
    {
        anyhow::bail!(
            "this re-apply changes the images, but nothing names the release they come from. \
             Pass --image-manifest with a release.json that records its version, so install.json \
             names the version it runs."
        );
    }
    selection.image_base = choices.base;
    selection.image_digests = choices.digests;

    if let Some(raw) = &restart {
        selection.restart = install::plan::RestartPolicy::parse(raw).ok_or_else(|| {
            anyhow::anyhow!("--restart takes `unless-stopped`, `always` or `no`, not `{raw}`")
        })?;
    }
    selection.allow_unfit = allow_unfit;

    if kept_installed {
        println!(
            "keeping the installed profile {chosen} (from {}); pass --profile to plan a \
             different shape.\n",
            baseline.source.unwrap_or("the existing install")
        );
    }

    // A plan that clears the floors quietly is a plan that lies about the box.
    if allow_unfit {
        if let Some(shipped) = descriptor
            .profiles
            .iter()
            .find(|shipped| shipped.name == selection.profile.as_str())
        {
            let missing = install::plan::missing_for(shipped, &facts);
            if !missing.is_empty() {
                println!(
                    "this machine is short of what {} needs:\n  {}\n\
                     the plan runs anyway, because --allow-unfit says so. A shape that \
                     starts here can fail under load, and no step of this plan prevents \
                     that.\n",
                    shipped.name,
                    missing.join("\n  ")
                );
            }
        }
    }

    let record_version = bundle_version.clone().or_else(|| {
        (selection.images == install::plan::ImageSource::Registry && !changes_image_content)
            .then(|| baseline.version.clone())
            .flatten()
    });
    let mut target =
        install::ComposeTarget::new(descriptor, compose_file).with_baseline(baseline.clone());
    if let Some(version) = record_version {
        target = target.with_version(version);
    }
    let plan = {
        // Planning performs synchronous reads (the install record, the pooler
        // marker) and, for an install, a docker volume probe. Keep them off the
        // async runtime.
        let plan_target = target.clone();
        let plan_selection = selection.clone();
        let plan_facts = facts.clone();
        tokio::task::spawn_blocking(move || plan_target.plan(&plan_facts, &plan_selection))
            .await
            .map_err(|error| anyhow::anyhow!("planning failed: {error}"))??
    };
    println!("{}", plan.render());

    if profile.is_none() && baseline.profile.is_none() {
        println!("recommendation for this host:");
        for line in &recommendation.why {
            println!("  - {line}");
        }
        if let Some(shortfall) = &recommendation.shortfall {
            println!(
                "  - {} would also need: {}",
                shortfall.profile,
                shortfall.needs.join("; ")
            );
        }
    }
    if !recommendation.embedding_fits {
        println!(
            "\nthe profile's local embedding model does not fit this host. Set \
             MARULA_EMBEDDING_PROVIDER=openai and MARULA_EMBEDDING_API_KEY, or the \
             process will refuse to boot (R14: cloud is the default when no local \
             model fits)."
        );
    }

    if !apply {
        println!(
            "\nnothing was written. Run again with --apply to execute these steps, \
             or keep this output as the plan."
        );
        return Ok(());
    }

    target.available(&facts)?;
    let applied = target.apply(&plan);
    for line in &applied.done {
        println!("  + {line}");
    }
    if let Some(failed) = &applied.failed {
        for item in &applied.manual {
            println!("  manual: {item}");
        }
        anyhow::bail!("install stopped: {failed}");
    }
    // Every step ran, so this install started the recorded shape from the files
    // on disk and wrote the record those files hash. A reconfigure marker left
    // by a failed run describes a stack this start just reconciled, so this is
    // the recovery that marker's message names. A marker whose file and record
    // still disagree is left for reconfigure to report.
    install::reconfigure::settle_after_install(&dir);
    println!("\ninstall applied. Still yours to do:");
    for item in &applied.manual {
        println!("  - {item}");
    }
    println!("\nRun `marula doctor` to check the result.");
    Ok(())
}

/// `marula doctor` (Wave 60 lane W60-2): the planner's facts, read back as a
/// verdict. Reads `<dir>/marula.env` when it exists, and the process
/// environment otherwise, so it answers for an install it did not create.
fn doctor_command(
    profile: Option<String>,
    dir: std::path::PathBuf,
    compose_file: std::path::PathBuf,
    memory_mb: Option<u32>,
    allow_unfit: bool,
) -> anyhow::Result<()> {
    let descriptor = deploy::descriptor();
    let facts = install::HostFacts::detect(&dir).with_declared_memory(memory_mb);
    let recommendation = install::recommend(&descriptor, &facts);
    // The install record names the shape it is. Checking a split profile against
    // an all-in-one install is a check of a stack this directory does not run.
    let installed = install::record::baseline(&dir, descriptor.core_version);
    if profile.is_none() {
        if let Some(reason) = &installed.refusal {
            anyhow::bail!(
                "this directory holds an install this build cannot read: {reason}. Pass \
                 --profile to check a named shape anyway, or fix the record."
            );
        }
        if installed.source == Some("adopted") && installed.profile.is_none() {
            anyhow::bail!(
                "{} holds an install with no install record and no shape marker in marula.env, so \
                 split and demo cannot be told apart. Pass --profile <shape> to check a named \
                 shape.",
                dir.display()
            );
        }
    }
    let name = profile
        .or_else(|| installed.profile.clone())
        .or_else(|| recommendation.profile.clone())
        .or_else(|| {
            // With the floors waived there is nothing to recommend, so the check
            // needs a shape to run against. The shipped default, minus the demo,
            // is the one an install would have chosen on a bigger host.
            allow_unfit.then(|| {
                descriptor
                    .profiles
                    .iter()
                    .find(|candidate| candidate.name != install::plan::DEMO_PROFILE)
                    .map(|candidate| candidate.name.to_string())
                    .unwrap_or_default()
            })
        })
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no shipped profile fits this host; name one with --profile to check it anyway"
            )
        })?;
    let chosen = descriptor
        .profiles
        .iter()
        .find(|candidate| candidate.name == name)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "unknown profile {name:?} — known: {}",
                descriptor
                    .profiles
                    .iter()
                    .map(|profile| profile.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;

    let env_path = dir.join("marula.env");
    let (env, source) = match std::fs::read_to_string(&env_path) {
        Ok(text) => (
            install::doctor::parse_env_file(&text),
            env_path.display().to_string(),
        ),
        Err(_) => (
            std::env::vars().collect(),
            "the process environment (no marula.env here)".to_string(),
        ),
    };

    // The compose status answers first: it decides whether the port question is
    // "is this free" (no install running) or "does this install own it".
    use install::DeploymentTarget as _;
    let target = install::ComposeTarget::new(deploy::descriptor(), compose_file)
        .with_env_file(dir.join("marula.env"));
    let status = target.status();
    let running = !status.services.is_empty();

    println!("marula doctor — profile {name}, values from {source}\n");
    let mut checks = install::doctor::run_default(&descriptor, chosen, &facts, &env, !running);
    if let Some(check) = install::doctor::tls_check(&dir, &env) {
        checks.push(check);
    }
    let waived = if allow_unfit {
        // The floors are the one check a CI host is allowed to miss. It is
        // marked waived rather than removed, so the output still says the host
        // is small instead of pretending it passed.
        install::doctor::waive_floors(&mut checks)
    } else {
        0
    };
    for check in &checks {
        println!("{}", check.render());
    }
    println!("\nservices ({} target):", status.target);
    match status.error {
        Some(error) => println!("  {error}"),
        None if status.services.is_empty() => println!("  nothing running"),
        None => {
            for service in &status.services {
                println!("  {service}");
            }
        }
    }

    if install::doctor::all_ok(&checks) {
        if waived > 0 {
            println!("\nall {} checks passed ({waived} waived)", checks.len());
        } else {
            println!("\nall {} checks passed", checks.len());
        }
        return Ok(());
    }
    let failed = checks.iter().filter(|check| !check.ok).count();
    anyhow::bail!("{failed} of {} checks failed", checks.len());
}

/// Connects with the same env contract as core-api (`DATABASE_URL`) and
/// applies every pending migration via core-db.
async fn migrate() -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());
    core_db::transport_tls::require_postgres_tls([("DATABASE_URL", Some(url.as_str()))])
        .map_err(anyhow::Error::msg)?;
    tracing::info!("applying migrations");
    let pool = core_db::connect(&url).await.context(
        "connecting to Postgres — set DATABASE_URL and make sure the \
         database is reachable (dev compose: `docker compose up -d postgres`)",
    )?;
    core_db::run_migrations(&pool).await.context(
        "running migrations — migrations must run as the schema owner \
         (the compose `migrate` one-shot role), NOT as the RLS-scoped \
         app role, which cannot CREATE TABLE on fresh installs",
    )?;
    // The retrieval index is DDL and this is the owner path, so a deployment
    // that selected `iterative` or `index` builds its index here. `exact`
    // (the default) builds nothing: an index costs build time and memory that
    // the many-small-tenants shape should not pay (Wave 52 lane R15).
    let mode = core_domain::retrieval::RetrievalMode::from_lookup(&|key| std::env::var(key).ok())
        .context("MARULA_RETRIEVAL_MODE names no retrieval mode")?;
    if mode != core_domain::retrieval::RetrievalMode::Exact {
        let report = core_db::retrieval::ensure_index(&pool, mode)
            .await
            .context("building the retrieval index")?;
        tracing::info!(
            mode = %mode,
            index = ?report.index,
            present = report.present,
            detail = %report.detail,
            "retrieval index"
        );
    }
    tracing::info!("migrations applied");
    Ok(())
}

/// The U6 preflight: registry + manifest are required; the database-copy
/// leg is optional and strictly read-only.
async fn upgrade_check(
    manifest: Option<std::path::PathBuf>,
    registry: Option<std::path::PathBuf>,
    database_url: Option<String>,
) -> anyhow::Result<()> {
    let manifest_path = manifest.ok_or_else(|| {
        anyhow::anyhow!(
            "--manifest <path> is required for upgrade --check — pass the \
             org's U5 customization manifest (emit one first: \
             `marula fixture --manifest --org-id <uuid> --out m.json`)"
        )
    })?;
    let registry_path =
        registry.unwrap_or_else(|| std::path::PathBuf::from(upgrade::DEFAULT_REGISTRY_PATH));

    let reg = upgrade::load_registry(&registry_path).map_err(|e| {
        anyhow::anyhow!(
            "loading the deprecation registry from {} failed: {e} — ship the \
             repo's deprecations.json alongside the binary, or point \
             --registry at it",
            registry_path.display()
        )
    })?;
    let manifest_json = upgrade::load_manifest(&manifest_path).map_err(|e| {
        anyhow::anyhow!(
            "loading the customization manifest from {} failed: {e} — \
             regenerate it with `marula fixture --manifest --org-id <uuid>` \
             against the pre-upgrade database",
            manifest_path.display()
        )
    })?;
    let findings = upgrade::scan_manifest(&reg, &manifest_json);

    println!(
        "marula upgrade --check — registry v{} with {} registered deprecation(s)",
        reg.version,
        reg.deprecations.len()
    );
    println!("manifest: {}", manifest_path.display());
    if findings.is_empty() {
        println!("\nNo deprecated-construct touchpoints found in this org's customizations.");
    }
    let mut judgment_calls = 0usize;
    for f in &findings {
        println!(
            "\n[{}] {} (kind {}, deprecated in {}, removal target {})",
            match f.classification {
                upgrade::Classification::AutoMigratable => "auto-migratable",
                upgrade::Classification::JudgmentCall => "JUDGMENT CALL",
            },
            f.construct,
            f.kind,
            f.deprecated_in,
            f.removal_target
        );
        for tp in &f.touchpoints {
            match &tp.anchor {
                Some(anchor) => println!("  - {} = {:?}  ({anchor})", tp.path, tp.value),
                None => println!("  - {} = {:?}", tp.path, tp.value),
            }
        }
        println!("  {}", f.guidance);
        if let Some(doc) = &f.doc {
            println!("  note: {doc}");
        }
        if f.classification == upgrade::Classification::JudgmentCall {
            judgment_calls += 1;
        }
    }

    if let Some(url) = database_url {
        report_db_copy(&url).await;
    } else {
        println!("\n(Database-copy leg skipped — pass --database-url to include it.)");
    }

    if judgment_calls > 0 {
        println!("\nRESULT: {judgment_calls} judgment-call finding(s) — review before upgrading.");
        std::process::exit(1);
    }
    println!("\nRESULT: safe to proceed with the upgrade.");
    Ok(())
}

/// Read-only survey of a database copy: migration state plus per-surface
/// customization counts, so the operator sees what the upgrade will touch.
/// Never writes; failures degrade to a warning, not a crash.
async fn report_db_copy(url: &str) {
    println!("\nDatabase copy leg ({url}):");
    match core_db::connect(url).await {
        Ok(pool) => {
            let version: Option<(i64, String)> = sqlx::query_as(
                "SELECT version, description FROM _sqlx_migrations ORDER BY version DESC LIMIT 1",
            )
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten();
            match version {
                Some((v, desc)) => println!("  schema at migration {v} ({desc})"),
                None => println!("  schema version unknown (no _sqlx_migrations rows visible)"),
            }
            for (label, table) in [
                ("custom field defs", "custom_field_defs"),
                ("board statuses", "board_statuses"),
                ("automation rules", "automation_rules"),
                ("webhooks", "webhooks"),
                ("settings (org+user)", "settings"),
                ("SLA calendars", "sla_calendars"),
                ("SLA policies", "sla_policies"),
                ("report definitions", "report_definitions"),
            ] {
                let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                    .fetch_one(&pool)
                    .await
                    .unwrap_or(0);
                println!("  {label}: {count}");
            }
        }
        Err(e) => {
            println!("  warning: could not reach database copy ({e}); manifest analysis only")
        }
    }
}

#[derive(Debug, Subcommand)]
enum DemoAction {
    /// Wipe the demo organisation and seed it again. Keeps the install, its
    /// keys and its volumes; only the demo org's data is replaced.
    Reset {
        /// The install directory holding `marula.env`.
        #[arg(long, default_value = ".")]
        dir: std::path::PathBuf,
        /// The compose file that install runs.
        #[arg(long, default_value = "deploy/docker-compose.yml")]
        compose_file: std::path::PathBuf,
    },
}

/// `marula demo reset`: the same seed the installer runs, on demand.
///
/// It goes through Compose rather than connecting to Postgres directly: the
/// stack does not publish the database, and publishing it so a CLI could reach
/// it would change the install's attack surface to save one argument.
fn demo_command(action: DemoAction) -> anyhow::Result<()> {
    let DemoAction::Reset { dir, compose_file } = action;
    let descriptor = deploy::descriptor();
    let profile = descriptor
        .profiles
        .iter()
        .find(|candidate| candidate.name == install::plan::DEMO_PROFILE)
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!("this build ships no demo profile, so there is nothing to reset")
        })?;
    let env_path = dir.join("marula.env");
    anyhow::ensure!(
        env_path.is_file(),
        "{} holds no marula.env. Create a demo first: marula install --profile demo --dir {} --apply",
        dir.display(),
        dir.display()
    );
    // The overlays an install writes beside the env file. They are part of what
    // defines this install, so the seed runs with the same compose shape.
    let overrides: Vec<std::path::PathBuf> = ["marula.restart.yml", "marula.images.yml"]
        .iter()
        .map(|name| dir.join(name))
        .filter(|path| path.is_file())
        .collect();
    let target = install::ComposeTarget::new(descriptor, compose_file);
    let args = target.demo_seed_args(&env_path, &profile, &overrides);
    let mut command = std::process::Command::new("docker");
    install::compose::scrub_environment(&mut command);
    let status = command
        .args(&args)
        .status()
        .context("running docker compose to reseed the demo")?;
    anyhow::ensure!(status.success(), "the demo reset failed ({status})");
    println!(
        "\ndemo reset. sign in as {} with password {}",
        core_db::demo::DEMO_OWNER_EMAIL,
        core_db::demo::DEMO_PASSWORD
    );
    println!(
        "this is a published password: do not put this instance on a network you do not control."
    );
    Ok(())
}

/// Runtime gate for the dev-tool surface (hard rule: never default-on).
fn dev_tools_enabled() -> bool {
    std::env::var("MARULA_DEV_TOOLS").as_deref() == Ok("1")
}

/// The at-rest seal key for demo secrets, using the same precedence as
/// core-api's config: `MARULA_SECRET_KEY` (64 hex chars) when set, else
/// derived from an explicitly exported `JWT_SECRET` — no compiled-in
/// default, so a dev tool can never seal demo secrets with a key the
/// source carries.
fn dev_seal_key() -> anyhow::Result<core_db::demo::DemoSeedOptions> {
    let key = match std::env::var("MARULA_SECRET_KEY") {
        Ok(hex_key) if hex_key.len() == 64 => {
            let mut bytes = [0u8; 32];
            hex::decode_to_slice(&hex_key, &mut bytes)
                .map_err(|e| anyhow::anyhow!("MARULA_SECRET_KEY is not valid hex: {e}"))?;
            bytes
        }
        _ => {
            let jwt = std::env::var("JWT_SECRET").map_err(|_| {
                anyhow::anyhow!(
                    "no MARULA_SECRET_KEY, so seed-demo derives the seal key from \
                     JWT_SECRET; export JWT_SECRET (the value the compose/dev install \
                     runs with) or set MARULA_SECRET_KEY first — this dev surface \
                     falls back to no compiled-in default"
                )
            })?;
            core_db::demo::derive_dev_seal_key(&jwt)
        }
    };
    // Demo attachments are stored beside the ones a real upload would use,
    // so the download endpoint finds them. Same env var core-api's config
    // reads for the local object store; unset leaves the seeded rows
    // metadata-only, which the route reports as a missing object.
    let object_store_dir = std::env::var("OBJECT_STORE_LOCAL_DIR")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .map(std::path::PathBuf::from);
    Ok(core_db::demo::DemoSeedOptions {
        seal_key: key,
        object_store_dir,
    })
}

/// Seeds (or reseeds, with `--force`) the demo org and prints the summary
/// table + login hint. Same key derivation as core-api so the seeded
/// webhook/alert-source secrets are openable by the running stack.
async fn seed_demo(force: bool) -> anyhow::Result<()> {
    if !dev_tools_enabled() {
        anyhow::bail!(
            "seed-demo is a dev-only surface: set MARULA_DEV_TOOLS=1 to enable \
             (keep it unset in production — the surface must not exist there)"
        );
    }
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());
    let pool = core_db::connect(&url).await.context(
        "connecting to Postgres for the demo seed — set DATABASE_URL and \
         start the dev compose stack (`docker compose up -d postgres`)",
    )?;
    core_db::run_migrations(&pool).await?;
    let opts = dev_seal_key()?;

    let outcome = if force {
        core_db::demo::reset(&pool, &opts).await.map(Err)
    } else {
        core_db::demo::seed(&pool, &opts).await.map(Ok)
    };
    match outcome {
        Ok(Err(report)) => print_seed_summary(&report),
        // --force path: always fresh.
        Ok(Ok(report)) => print_seed_summary(&report),
        Err(core_db::demo::DemoError::AlreadySeeded(org_id)) => {
            println!("demo org already seeded (org_id {org_id}) — nothing written.");
            println!("wipe + reseed: MARULA_DEV_TOOLS=1 marula seed-demo --force");
            println!("or POST /api/dev/reset-org on a dev API with MARULA_DEV_TOOLS=1.");
            println!();
            println!("logins: owner@demo.local / dispatcher@demo.local / tech@demo.local / bookkeeper@demo.local");
            println!("password: {}", core_db::demo::DEMO_PASSWORD);
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// The end-of-seed summary: counts table, login hint, and the dev secrets
/// (alert HMAC + webhook signing secret) printed ONCE, per the DX1 contract.
fn print_seed_summary(report: &core_db::demo::DemoSeedReport) {
    let rows: &[(&str, String)] = &[
        ("org", format!("{} ({})", report.org_name, report.slug)),
        ("users", report.users.to_string()),
        ("clients (sites/contacts)", report.clients.to_string()),
        (
            "portal logins (one per client)",
            report.portal_users.to_string(),
        ),
        ("boards", report.boards.to_string()),
        ("tickets", report.tickets.to_string()),
        (
            "comments / checklist items",
            format!("{} / {}", report.comments, report.checklist_items),
        ),
        (
            "timer sessions / time entries",
            format!("{} / {}", report.timer_sessions, report.time_entries),
        ),
        (
            "contracts / invoices",
            format!("{} / {}", report.contracts, report.invoices),
        ),
        ("kb articles", report.kb_articles.to_string()),
        ("documents", report.documents.to_string()),
        ("projects", report.projects.to_string()),
        ("appointments", report.appointments.to_string()),
        (
            "alert sources / alerts / incidents",
            format!(
                "{} / {} / {}",
                report.alert_sources, report.alerts, report.alert_incidents
            ),
        ),
        ("report schedules", report.report_schedules.to_string()),
        ("webhooks", report.webhooks.to_string()),
        (
            "assets / vault entries / api keys",
            format!(
                "{} / {} / {}",
                report.assets, report.vault_entries, report.api_keys
            ),
        ),
        (
            "catalog items / quotes / pipeline deals",
            format!(
                "{} / {} / {}",
                report.catalog_items, report.quotes, report.pipeline_deals
            ),
        ),
        (
            "credit notes / tags / notifications",
            format!(
                "{} / {} / {}",
                report.credit_notes, report.tags, report.notifications
            ),
        ),
        (
            "pm schedules / automations / plugins",
            format!(
                "{} / {} / {}",
                report.pm_schedules, report.automation_rules, report.plugin_installs
            ),
        ),
        (
            "vendors / orders / client loans",
            format!(
                "{} / {} / {}",
                report.vendors, report.purchase_orders, report.client_loans
            ),
        ),
        (
            "receipts / bills / vendor contacts",
            format!(
                "{} / {} / {}",
                report.purchase_receipts, report.purchase_bills, report.vendors
            ),
        ),
        (
            "attachments (ticket / document)",
            format!(
                "{} / {} ({:.1} KiB stored)",
                report.attachments,
                report.document_attachments,
                report.attachment_store_bytes as f64 / 1024.0
            ),
        ),
        (
            "email (messages / outbound)",
            format!("{} / {}", report.email_messages, report.email_outbound),
        ),
        (
            "csat / secrets / change orders",
            format!(
                "{} / {} / {}",
                report.csat_surveys, report.secret_records, report.contract_change_orders
            ),
        ),
        ("time categories", report.time_categories.to_string()),
        (
            "dispatch depth (unassigned / allocations / up-next)",
            format!(
                "{} / {} / {}",
                report.depth.unassigned_tickets,
                report.depth.planning_allocations,
                report.depth.work_next_entries
            ),
        ),
        (
            "travel drafts / scheduling groups / skills",
            format!(
                "{} / {} / {}",
                report.depth.travel_drafts,
                report.depth.scheduling_groups,
                report.depth.user_skills
            ),
        ),
        (
            "knowledge records / config rows / email templates",
            format!(
                "{} / {} / {}",
                report.depth.knowledge_records,
                report.depth.config_rows,
                report.depth.email_templates
            ),
        ),
        (
            "runs / snippets / labels / fx rates",
            format!(
                "{} / {} / {} / {}",
                report.depth.workflow_runs,
                report.depth.reply_snippets,
                report.depth.label_templates,
                report.depth.fx_rates
            ),
        ),
        (
            "e-waste intakes / vendor rentals / ticket links",
            format!(
                "{} / {} / {}",
                report.depth.ewaste_intakes, report.depth.vendor_rentals, report.depth.ticket_links
            ),
        ),
    ];
    println!();
    println!("demo org seeded");
    println!("---------------");
    for (label, value) in rows {
        println!("{label:<34} {value}");
    }
    println!();
    println!("logins (password: {}):", report.password);
    for (email, role) in &report.logins {
        println!("  {email:<26} {role}");
    }
    // Portal seats are printed too: the portal is the half of the demo a
    // prospect's own staff touches, and an operator has to be able to hand
    // over a client login without digging through the database.
    println!();
    println!("portal logins (client view, same password):");
    for (email, client_name) in &report.portal_logins {
        println!("  {email:<26} {client_name}");
    }
    println!();
    println!(
        "alert HMAC secret (printed once): {}",
        report.alert_hmac_secret
    );
    println!(
        "webhook signing secret (printed once): {}",
        report.webhook_signing_secret
    );
    println!();
    println!(
        "sign in at http://localhost:3000 with owner@demo.local / {}",
        report.password
    );
}

/// Operator signing-key surface (the runbook's verbs over the global
/// trust store). Prints the resulting roster after each write so the
/// operator's terminal log IS the rotation trail.
async fn plugin_key(action: PluginKeyAction) -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string());
    let pool = core_db::connect(&url).await.context(
        "connecting to Postgres — set DATABASE_URL (settings live in the \
         database's plugin_signing_keys registry)",
    )?;
    let mut conn = pool
        .acquire()
        .await
        .context("acquiring a database connection")?;
    match action {
        PluginKeyAction::List => {
            let keys = core_db::plugin_signing_keys::list_keys(&mut conn).await?;
            if keys.is_empty() {
                println!("(no signing keys registered yet — see the rotation runbook)");
            }
            for key in keys {
                println!(
                    "{:<18} {:<7} {:<24} reason: {}",
                    key.key_id,
                    key.status.as_str(),
                    key.label,
                    key.revoked_reason.as_deref().unwrap_or("-")
                );
            }
        }
        PluginKeyAction::Add {
            key_id,
            public_key,
            label,
        } => {
            let key = core_db::plugin_signing_keys::add_key(
                &mut conn,
                key_id.as_deref(),
                &public_key,
                &label,
            )
            .await
            .context("registering the public key failed")?;
            println!(
                "registered key_id {} (active) — artifacts naming it verify from now on",
                key.key_id
            );
        }
        PluginKeyAction::Retire { key_id } => {
            let key = core_db::plugin_signing_keys::retire_key(&mut conn, &key_id)
                .await
                .map_err(|e| anyhow::anyhow!("key_id {key_id:?} not found or not active: {e}"))?;
            println!(
                "retired key_id {} — still verifies pre-rotation artifacts; \
                 no NEW publications reference it",
                key.key_id
            );
        }
        PluginKeyAction::Revoke { key_id, reason } => {
            let key = core_db::plugin_signing_keys::revoke_key(&mut conn, &key_id, &reason)
                .await
                .context("revoking the key failed")?;
            println!(
                "REVOKED key_id {} — it verifies nothing (retroactively poisons \
                 artifacts citing it; the key_id can never be re-registered)",
                key.key_id
            );
        }
    }
    Ok(())
}

async fn serve_worker() -> anyhow::Result<()> {
    worker::run(worker::config::WorkerConfig::from_env(), shutdown_watch())
        .await
        .map_err(|e| {
            e.context(
                "worker exited — check the DATABASE_URL / REDIS_URL hints in \
                 the error above; every loop the worker hosts reports to \
                 /healthz, so an orchestrator can also restart the container",
            )
        })
}

/// A watch channel that flips true on Ctrl-C; the worker uses it for
/// graceful shutdown.
fn shutdown_watch() -> watch::Receiver<bool> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    });
    shutdown_rx
}

/// Shared telemetry bootstrap (the private build tracker 2.18): none-mode unless
/// OTEL_EXPORTER_OTLP_ENDPOINT is set; the guard lives for `main`.
fn init_tracing() -> core_otel::TelemetryGuard {
    core_otel::init("marula-core-cli")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        Cli::try_parse_from(std::iter::once("marula").chain(args.iter().copied()))
            .map(|cli| cli.command)
    }

    #[test]
    fn the_signature_beside_the_document_is_the_default() {
        let dir = std::env::temp_dir().join(format!("marula-sig-default-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let manifest = dir.join("release.json");
        std::fs::write(&manifest, "{}").expect("a document");
        assert_eq!(
            signature_beside(&manifest),
            None,
            "a document with no signature beside it is read, not refused"
        );
        let signature = dir.join("release.json.sig");
        std::fs::write(&signature, "-----BEGIN SSH SIGNATURE-----\n").expect("a signature");
        assert_eq!(signature_beside(&manifest), Some(signature));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_each_subcommand() {
        assert!(matches!(parse(&["migrate"]), Ok(Command::Migrate)));
        assert!(matches!(parse(&["serve-worker"]), Ok(Command::ServeWorker)));
        // An update names the signed document and, for a registry install, the
        // unpacked release whose compose files and digests it applies.
        assert!(matches!(
            parse(&[
                "update",
                "--apply",
                "--manifest",
                "release.json",
                "--release",
                "marula-0.4.0-linux-x64",
                "--dir",
                "/srv/marula",
            ]),
            Ok(Command::Update {
                apply: true,
                release: Some(_),
                compose_file: None,
                ..
            })
        ));
        assert!(matches!(
            parse(&["update", "--check", "--manifest", "release.json"]),
            Ok(Command::Update {
                check: true,
                release: None,
                ..
            })
        ));
        // The channel is the other way to name a check: no file, just the name
        // and an optional mirror URL.
        match parse(&[
            "update",
            "--check",
            "--channel",
            "stable",
            "--channel-url",
            "https://mirror.test",
        ]) {
            Ok(Command::Update {
                channel,
                channel_url,
                manifest,
                ..
            }) => {
                assert_eq!(channel.as_deref(), Some("stable"));
                assert_eq!(channel_url.as_deref(), Some("https://mirror.test"));
                assert!(manifest.is_none());
            }
            other => panic!("expected a channel update, got {other:?}"),
        }
        assert!(matches!(
            parse(&["seed-demo"]),
            Ok(Command::SeedDemo { force: false })
        ));
        assert!(matches!(
            parse(&["seed-demo", "--force"]),
            Ok(Command::SeedDemo { force: true })
        ));
        // The deploy descriptor verbs parse (Wave 49 lane R7).
        assert!(matches!(
            parse(&["deploy", "describe", "--json"]),
            Ok(Command::Deploy {
                action: DeployAction::Describe { json: true, .. }
            })
        ));
        assert!(matches!(
            parse(&["deploy", "profiles"]),
            Ok(Command::Deploy {
                action: DeployAction::Profiles { .. }
            })
        ));
        // The rotation runbook verbs parse.
        assert!(matches!(
            parse(&["plugin-key", "list"]),
            Ok(Command::PluginKey {
                action: PluginKeyAction::List
            })
        ));
        assert!(matches!(
            parse(&["plugin-key", "add", "--public-key", &"a".repeat(64)]),
            Ok(Command::PluginKey {
                action: PluginKeyAction::Add { .. }
            })
        ));
        assert!(matches!(
            parse(&["plugin-key", "retire", "--key-id", "ops-1"]),
            Ok(Command::PluginKey {
                action: PluginKeyAction::Retire { .. }
            })
        ));
        assert!(matches!(
            parse(&[
                "plugin-key",
                "revoke",
                "--key-id",
                "ops-1",
                "--reason",
                "compromise"
            ]),
            Ok(Command::PluginKey {
                action: PluginKeyAction::Revoke { .. }
            })
        ));
        assert!(matches!(
            parse(&["repair", "--dir", "/srv/marula"]),
            Ok(Command::Repair {
                apply: false,
                restore_files: false,
                ..
            })
        ));
        assert!(matches!(
            parse(&[
                "repair",
                "--dir",
                "/srv/marula",
                "--apply",
                "--restore-files",
                "--from",
                "/srv/marula/backups/0.9.0-20261212T000000Z",
                "--yes"
            ]),
            Ok(Command::Repair {
                apply: true,
                restore_files: true,
                yes: true,
                ..
            })
        ));
        // The reconfigure verb: a plain plan, and a shape change with values.
        assert!(matches!(
            parse(&[
                "reconfigure",
                "--dir",
                "/srv/marula",
                "--set",
                "MARULA_HTTP_PORT=8090",
                "--set",
                "MARULA_SECRET_KEY=abc"
            ]),
            Ok(Command::Reconfigure {
                apply: false,
                set,
                profile: None,
                ..
            }) if set.len() == 2
        ));
        assert!(matches!(
            parse(&[
                "reconfigure",
                "--dir",
                "/srv/marula",
                "--profile",
                "all-in-one",
                "--apply"
            ]),
            Ok(Command::Reconfigure {
                apply: true,
                profile: Some(profile),
                ..
            }) if profile == "all-in-one"
        ));
    }

    #[test]
    fn parses_upgrade_check_with_args() {
        let cmd = parse(&[
            "upgrade",
            "--check",
            "--manifest",
            "m.json",
            "--database-url",
            "postgres://example/db",
        ])
        .expect("parses");
        match cmd {
            Command::Upgrade {
                check,
                manifest,
                database_url,
                ..
            } => {
                assert!(check);
                assert_eq!(manifest.as_deref(), Some(std::path::Path::new("m.json")));
                assert_eq!(database_url.as_deref(), Some("postgres://example/db"));
            }
            _ => panic!("expected upgrade"),
        }
    }

    #[test]
    fn upgrade_requires_check_flag() {
        assert!(
            parse(&["upgrade"]).is_err()
                || matches!(
                    parse(&["upgrade"]),
                    Ok(Command::Upgrade { check: false, .. })
                )
        );
    }

    #[test]
    fn check_flags_require_check() {
        // --manifest without --check must be rejected by clap.
        assert!(parse(&["upgrade", "--manifest", "m.json"]).is_err());
    }

    #[test]
    fn parses_fixture_manifest() {
        let cmd = parse(&[
            "fixture",
            "--manifest",
            "--org-id",
            "00000000-0000-4000-8000-000000000001",
            "--out",
            "m.json",
        ])
        .expect("parses");
        assert!(matches!(cmd, Command::Fixture { manifest: true, .. }));
    }

    /// The erasure verb has to be reachable and its flags have to mean what the
    /// doc says: a dry run needs no confirmation, and executing carries the
    /// tenant label and the operator identity.
    #[test]
    fn parses_data_purge_org() {
        let cmd = parse(&[
            "data",
            "purge-org",
            "--org-id",
            "00000000-0000-4000-8000-000000000001",
            "--dry-run",
        ])
        .expect("parses");
        match cmd {
            Command::Data {
                action:
                    DataAction::PurgeOrg {
                        org_id,
                        dry_run,
                        confirm,
                        requested_by,
                        ..
                    },
            } => {
                assert_eq!(org_id.to_string(), "00000000-0000-4000-8000-000000000001");
                assert!(dry_run);
                assert!(confirm.is_none());
                assert!(requested_by.is_none());
            }
            _ => panic!("expected data purge-org"),
        }

        let cmd = parse(&[
            "data",
            "purge-org",
            "--org-id",
            "00000000-0000-4000-8000-000000000001",
            "--confirm",
            "acme",
            "--requested-by",
            "ops@example.test",
            "--reason",
            "customer request 1234",
        ])
        .expect("parses");
        assert!(matches!(
            cmd,
            Command::Data {
                action: DataAction::PurgeOrg { dry_run: false, .. }
            }
        ));

        // The org id is not optional: without it the verb would have to guess
        // which tenant to erase.
        assert!(parse(&["data", "purge-org", "--dry-run"]).is_err());
    }

    /// The verdict backfill's flags have to mean what the doc says: a dry run
    /// needs no confirmation, the org filter is optional (absent walks all of
    /// them), and the batch default is the shared constant.
    #[test]
    fn parses_attachments_backfill_verdicts() {
        let cmd = parse(&["attachments", "backfill-verdicts", "--dry-run"]).expect("parses");
        match cmd {
            Command::Attachments {
                action:
                    AttachmentAction::BackfillVerdicts {
                        dry_run,
                        confirm,
                        org_id,
                        batch_size,
                        ..
                    },
            } => {
                assert!(dry_run);
                assert!(confirm.is_none(), "a dry run confirms nothing");
                assert!(org_id.is_none(), "absent means every org");
                assert_eq!(batch_size, core_api::scan_backfill::DEFAULT_BATCH);
            }
            _ => panic!("expected attachments backfill-verdicts"),
        }

        let cmd = parse(&[
            "attachments",
            "backfill-verdicts",
            "--confirm",
            "37",
            "--org-id",
            "00000000-0000-4000-8000-000000000001",
            "--batch-size",
            "50",
        ])
        .expect("parses");
        match cmd {
            Command::Attachments {
                action:
                    AttachmentAction::BackfillVerdicts {
                        dry_run,
                        confirm,
                        org_id,
                        batch_size,
                        ..
                    },
            } => {
                assert!(!dry_run);
                assert_eq!(confirm, Some(37));
                assert_eq!(
                    org_id.unwrap().to_string(),
                    "00000000-0000-4000-8000-000000000001"
                );
                assert_eq!(batch_size, 50);
            }
            _ => panic!("expected attachments backfill-verdicts"),
        }
    }

    /// The TLS verbs are reachable and `init` defaults to the directory the
    /// repository gitignores, so a bare run cannot commit the root key.
    #[test]
    fn parses_tls_verbs() {
        let cmd = parse(&["tls", "init"]).expect("parses");
        match cmd {
            Command::Tls {
                action:
                    TlsAction::Init {
                        dir,
                        force,
                        replace_root,
                    },
            } => {
                assert_eq!(dir, std::path::Path::new(core_tls::HOST_TLS_DIR));
                assert!(!force, "replacing a root is never the default");
                assert!(!replace_root);
            }
            _ => panic!("expected tls init"),
        }

        assert!(matches!(
            parse(&["tls", "rotate", "--dir", "somewhere"]),
            Ok(Command::Tls {
                action: TlsAction::Rotate { .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "probe", "postgres:5432", "--starttls", "postgres"]),
            Ok(Command::Tls {
                action: TlsAction::Probe { .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "probe", "--link", "postgres"]),
            Ok(Command::Tls {
                action: TlsAction::Probe { .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "probe", "--all", "--timeout-secs", "2"]),
            Ok(Command::Tls {
                action: TlsAction::Probe { all: true, .. }
            })
        ));
        assert!(parse(&["tls", "probe", "--all", "--link", "postgres"]).is_err());
        assert!(parse(&["tls", "probe", "postgres:5432", "--link", "postgres"]).is_err());
        assert!(matches!(
            parse(&["tls", "audit", "--json"]),
            Ok(Command::Tls {
                action: TlsAction::Audit { json: true, .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "status", "--json"]),
            Ok(Command::Tls {
                action: TlsAction::Status {
                    json: true,
                    write_snapshot: false,
                    ..
                }
            })
        ));
        assert!(matches!(
            parse(&["tls", "status", "--write-snapshot"]),
            Ok(Command::Tls {
                action: TlsAction::Status {
                    write_snapshot: true,
                    ..
                }
            })
        ));
        assert!(matches!(
            parse(&["tls", "renew", "--within", "14"]),
            Ok(Command::Tls {
                action: TlsAction::Renew { within: 14, .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "rotate", "--dry-run"]),
            Ok(Command::Tls {
                action: TlsAction::Rotate { dry_run: true, .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "ca", "rotate", "--stage"]),
            Ok(Command::Tls {
                action: TlsAction::Ca {
                    action: CaAction::Rotate { stage: true, .. }
                }
            })
        ));
        assert!(matches!(
            parse(&["tls", "backup", "--out", "ca.backup"]),
            Ok(Command::Tls {
                action: TlsAction::Backup { .. }
            })
        ));
        assert!(matches!(
            parse(&["tls", "restore", "--input", "ca.backup"]),
            Ok(Command::Tls {
                action: TlsAction::Restore { .. }
            })
        ));
    }

    #[test]
    fn parses_host_port_targets() {
        assert_eq!(
            parse_host_port("postgres:5432").expect("plain host"),
            ("postgres".to_owned(), 5432)
        );
        assert_eq!(
            parse_host_port("[::1]:443").expect("IPv6 literal"),
            ("::1".to_owned(), 443)
        );
        assert!(parse_host_port("postgres").is_err(), "a port is required");
        assert!(
            parse_host_port("postgres:not-a-port").is_err(),
            "the port must be numeric"
        );
    }

    #[test]
    fn rejects_unknown_subcommands() {
        assert!(parse(&["bogus"]).is_err());
        assert!(parse(&[]).is_err()); // a subcommand is required
    }

    /// Mechanical CI guard: the derive stays valid even if fields are
    /// added later.
    #[test]
    fn cli_definition_is_debug_valid() {
        Cli::command().debug_assert();
    }

    /// The DX hard rule: without MARULA_DEV_TOOLS=1 the seeder refuses
    /// with a message that names the variable (never a default-on surface).
    #[tokio::test]
    async fn seed_demo_refuses_without_dev_tools_gate() {
        // The test process must NOT carry the gate from the ambient env.
        unsafe { std::env::remove_var("MARULA_DEV_TOOLS") };
        let err = seed_demo(false).await.expect_err("must refuse");
        assert!(err.to_string().contains("MARULA_DEV_TOOLS"));
        // The same refusal applies to --force: the gate precedes everything.
        let err = seed_demo(true).await.expect_err("must refuse");
        assert!(err.to_string().contains("MARULA_DEV_TOOLS"));
    }

    #[test]
    fn tls_verbs_write_a_redacted_status_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        core_tls::cert::init(&dir, false).expect("init");
        // init writes the snapshot next to the CA, without secrets or the
        // host path, and with the safe permissions the read-only mount needs.
        tls_command(TlsAction::Init {
            dir: dir.clone(),
            force: true,
            replace_root: true,
        })
        .expect("init");
        let snapshot_path = core_tls::snapshot::snapshot_path(&dir);
        assert!(snapshot_path.is_file(), "init writes the status snapshot");
        let raw = std::fs::read_to_string(&snapshot_path).expect("snapshot text");
        assert!(!raw.contains("PRIVATE KEY"));
        assert!(!raw.contains(&dir.display().to_string()));
        let snapshot = core_tls::snapshot::read_status_snapshot(&snapshot_path).expect("snapshot");
        assert_eq!(snapshot.state, "healthy");

        // A no-op renewal still refreshes the snapshot.
        std::fs::remove_file(&snapshot_path).expect("remove snapshot");
        tls_command(TlsAction::Renew {
            dir: dir.clone(),
            within: 30,
            apply: false,
            dry_run: false,
            compose_file: "deploy/docker-compose.yml".into(),
            env_file: "marula.env".into(),
            project: "marula".into(),
        })
        .expect("no-op renew");
        assert!(
            snapshot_path.is_file(),
            "a no-op renew still writes the snapshot"
        );

        // A plain rotate and `status --write-snapshot` refresh it too.
        std::fs::remove_file(&snapshot_path).expect("remove snapshot");
        tls_command(TlsAction::Rotate {
            dir: dir.clone(),
            apply: false,
            dry_run: false,
            compose_file: "deploy/docker-compose.yml".into(),
            env_file: "marula.env".into(),
            project: "marula".into(),
        })
        .expect("rotate");
        assert!(snapshot_path.is_file(), "rotate writes the snapshot");

        std::fs::remove_file(&snapshot_path).expect("remove snapshot");
        tls_command(TlsAction::Status {
            dir: dir.clone(),
            json: true,
            write_snapshot: true,
            allow_unhealthy: false,
        })
        .expect("status --write-snapshot");
        assert!(
            snapshot_path.is_file(),
            "status --write-snapshot refreshes the snapshot"
        );
    }

    #[test]
    fn a_snapshot_failure_reports_the_completed_tls_mutation_and_recovery_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        std::fs::create_dir_all(&dir).expect("tls dir");
        // A regular file at the snapshot directory path makes publication fail
        // only after the TLS initialization itself has completed.
        std::fs::write(dir.join("status"), "not a directory").expect("obstacle");
        let error = tls_command(TlsAction::Init {
            dir: dir.clone(),
            force: true,
            replace_root: true,
        })
        .expect_err("snapshot publication fails");
        let message = error.to_string();
        assert!(
            message.contains("transport TLS initialization completed"),
            "{message}"
        );
        assert!(message.contains("tls status --write-snapshot"), "{message}");
        assert!(core_tls::ca_cert_path(&dir).is_file(), "CA was initialized");
    }

    #[test]
    fn a_failed_plain_rotation_still_refreshes_the_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        core_tls::cert::init(&dir, false).expect("init");
        write_tls_status_snapshot(&dir).expect("healthy snapshot");
        std::fs::remove_file(core_tls::ca_key_path(&dir)).expect("remove ca key");
        let error = tls_command(TlsAction::Rotate {
            dir: dir.clone(),
            apply: false,
            dry_run: false,
            compose_file: "deploy/docker-compose.yml".into(),
            env_file: "marula.env".into(),
            project: "marula".into(),
        })
        .expect_err("rotation cannot proceed without the CA key");
        assert!(!error.to_string().is_empty());
        let snapshot =
            core_tls::snapshot::read_status_snapshot(&core_tls::snapshot::snapshot_path(&dir))
                .expect("snapshot after failed rotation");
        assert_eq!(snapshot.state, "failure");
        assert!(!snapshot.ok);
    }

    #[test]
    fn tls_init_force_requires_replace_root_on_a_live_ca() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        core_tls::cert::init(&dir, false).expect("init");
        let before = std::fs::read(core_tls::ca_cert_path(&dir)).expect("ca");
        let error = tls_command(TlsAction::Init {
            dir: dir.clone(),
            force: true,
            replace_root: false,
        })
        .expect_err("a live CA is not replaced without --replace-root");
        assert!(error.to_string().contains("ca rotate --stage"), "{error}");
        assert_eq!(
            std::fs::read(core_tls::ca_cert_path(&dir)).expect("ca"),
            before
        );
        tls_command(TlsAction::Init {
            dir: dir.clone(),
            force: true,
            replace_root: true,
        })
        .expect("--replace-root replaces the root");
        assert_ne!(
            std::fs::read(core_tls::ca_cert_path(&dir)).expect("ca"),
            before
        );
    }

    #[test]
    fn tls_backup_and_restore_round_trip_without_writing_the_key_in_clear() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        core_tls::cert::init(&dir, false).expect("init");
        let passphrase = temp.path().join("passphrase");
        std::fs::write(&passphrase, "a long offline passphrase\n").expect("passphrase");
        let backup = temp.path().join("ca-backup.json");
        tls_command(TlsAction::Backup {
            dir: dir.clone(),
            out: backup.clone(),
            passphrase_file: Some(passphrase.clone()),
        })
        .expect("backup");
        let envelope = std::fs::read_to_string(&backup).expect("backup text");
        assert!(!envelope.contains("PRIVATE KEY"), "{envelope}");
        let restored = temp.path().join("restored");
        tls_command(TlsAction::Restore {
            dir: restored.clone(),
            input: backup.clone(),
            passphrase_file: Some(passphrase.clone()),
        })
        .expect("restore");
        assert!(core_tls::ca_cert_path(&restored).is_file());
        assert!(core_tls::ca_key_path(&restored).is_file());
        let status = core_tls::lifecycle::status(&restored);
        assert!(status.ca.present && status.ca.key_matches_cert);

        let wrong = temp.path().join("wrong");
        std::fs::write(&wrong, "not the passphrase\n").expect("wrong");
        let error = tls_command(TlsAction::Restore {
            dir: temp.path().join("wrong-restore"),
            input: backup,
            passphrase_file: Some(wrong),
        })
        .expect_err("wrong passphrase fails");
        assert!(
            error.to_string().contains("could not be decrypted"),
            "{error}"
        );
    }

    #[test]
    fn tls_probe_reads_its_link_inventory_from_an_env_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("marula.env");
        std::fs::write(
            &path,
            "# comment\nMARULA_POSTGRES_SSL=on # enabled\nMARULA_REDIS_SSL=off\nMARULA_HTTP_TLS=on # inline comment\nMARULA_S3_SSL=on\t# tab comment\nSMTP_TLS_MODE=none\nSMTP_HOST=\"relay #1\"#comment\nSMTP_PORT=2525\nMARULA_APP_DATABASE_URL='postgres://app:secret@pgbouncer:6432/marula'\n",
        )
        .expect("env file");
        let mut env = std::collections::BTreeMap::new();
        read_env_file_into(&path, &mut env).expect("env parses");
        assert_eq!(env.get("MARULA_HTTP_TLS").map(String::as_str), Some("on"));
        assert_eq!(env.get("MARULA_S3_SSL").map(String::as_str), Some("on"));
        assert_eq!(env.get("SMTP_HOST").map(String::as_str), Some("relay #1"));
        assert_eq!(env.get("SMTP_PORT").map(String::as_str), Some("2525"));
        let inventory = core_tls::links::link_inventory(&env).expect("inventory");
        let names: Vec<&str> = inventory.enabled.iter().map(|link| link.name).collect();
        assert_eq!(
            names,
            vec![
                "postgres",
                "pgbouncer",
                "garage",
                "core-api",
                "worker",
                "ollama",
                "otel-collector"
            ]
        );
        assert!(inventory.skipped.iter().any(|skip| skip.name == "smtp"));
        assert!(matches!(
            parse(&["tls", "probe", "--all", "--env-file", "marula.env"]),
            Ok(Command::Tls {
                action: TlsAction::Probe {
                    env_file: Some(_),
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn smtp_trust_bundle_is_resolved_without_the_internal_ca() {
        let temp = tempfile::tempdir().expect("tempdir");
        let relay_bundle = temp.path().join("relay.pem");
        std::fs::write(&relay_bundle, b"relay roots").expect("write relay bundle");
        let missing_internal = temp.path().join("missing-internal-ca.crt");
        let mut env = std::collections::BTreeMap::new();
        env.insert(
            "SMTP_TLS_CA".to_string(),
            relay_bundle.display().to_string(),
        );
        let (path, bytes) = resolve_smtp_trust_bundle(&env, Some(&missing_internal))
            .expect("the configured relay bundle is independent of the internal CA");
        assert_eq!(path, relay_bundle);
        assert_eq!(bytes, b"relay roots");

        env.insert(
            "SMTP_TLS_CA".to_string(),
            temp.path().join("missing-relay.pem").display().to_string(),
        );
        let error = resolve_smtp_trust_bundle(&env, Some(&missing_internal))
            .expect_err("a missing relay bundle is a per-link error");
        assert!(error.contains("reading SMTP trust bundle"), "{error}");

        env.remove("SMTP_TLS_CA");
        let internal_bundle = temp.path().join("internal-ca.crt");
        std::fs::write(&internal_bundle, b"internal root").expect("write internal bundle");
        let (path, bytes) = resolve_smtp_trust_bundle(&env, Some(&internal_bundle))
            .expect("unset SMTP_TLS_CA falls back to the provided internal bundle");
        assert_eq!(path, internal_bundle);
        assert_eq!(bytes, b"internal root");
    }

    #[test]
    fn tls_cli_rotate_records_audit_with_the_cli_source() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        tls_command(TlsAction::Init {
            dir: dir.clone(),
            force: false,
            replace_root: false,
        })
        .expect("init");
        tls_command(TlsAction::Rotate {
            dir: dir.clone(),
            apply: false,
            dry_run: false,
            compose_file: "deploy/docker-compose.yml".into(),
            env_file: "marula.env".into(),
            project: "marula".to_owned(),
        })
        .expect("rotate");
        let rows = core_tls::audit::read(&dir).expect("audit").records;
        let actions: Vec<&str> = rows.iter().map(|row| row.action.as_str()).collect();
        assert!(actions.contains(&"issue"), "{actions:?}");
        assert!(actions.contains(&"rotate"), "{actions:?}");
        assert!(
            rows.iter().all(|row| row.source == "cli"),
            "the CLI wrapper tags every row it records: {rows:?}"
        );
        let raw = std::fs::read_to_string(dir.join(core_tls::audit::AUDIT_FILE)).expect("raw");
        assert!(
            !raw.contains("PRIVATE KEY"),
            "audit must not carry key material"
        );
    }

    #[test]
    fn lifecycle_help_carries_examples_exit_codes_and_docs() {
        for verb in ["status", "update", "reconfigure", "repair", "uninstall"] {
            let command = Cli::command()
                .find_subcommand(verb)
                .unwrap_or_else(|| panic!("{verb} subcommand"))
                .clone()
                .render_long_help()
                .to_string();
            assert!(command.contains("Examples:"), "{verb} help: {command}");
            assert!(
                command.contains("Exit codes: 0 success"),
                "{verb} help: {command}"
            );
            assert!(command.contains("What this will"), "{verb} help: {command}");
            assert!(
                command.contains("Docs: https://getmarula.com/docs"),
                "{verb} help: {command}"
            );
        }
    }

    #[test]
    fn lifecycle_verbs_accept_the_shared_output_flags() {
        let cli = Cli::try_parse_from([
            "marula",
            "repair",
            "--dir",
            "/srv/marula",
            "--quiet",
            "--verbose",
            "--no-color",
            "--debug",
        ])
        .expect("shared flags parse after the verb");
        assert!(cli.quiet && cli.verbose && cli.no_color && cli.debug);
        assert!(matches!(cli.command, Command::Repair { .. }));
    }

    #[test]
    fn update_accepts_a_plan_preview_and_json() {
        assert!(matches!(
            parse(&[
                "update",
                "--dry-run",
                "--manifest",
                "release.json",
                "--dir",
                "/srv/marula"
            ]),
            Ok(Command::Update {
                dry_run: true,
                apply: false,
                json: false,
                ..
            })
        ));
        assert!(matches!(
            parse(&["update", "--plan", "--json", "--manifest", "release.json"]),
            Ok(Command::Update {
                plan: true,
                json: true,
                ..
            })
        ));
    }

    #[test]
    fn update_failure_json_reports_recovery_state() {
        let failure = UpdateFailure {
            message: "the update did not take".to_string(),
            kind: "needs-person",
            code: 3,
            applied: vec!["wrote VERSION".to_string()],
            rolled_back: true,
            restored: Vec::new(),
            restore_error: Some("could not restore marula.env".to_string()),
            manual: vec!["restore from backup".to_string()],
            backup: Some("/srv/marula/backups/0.9.0".to_string()),
        };
        let value = update_failure_json(
            std::path::Path::new("/srv/marula"),
            "0.9.0",
            failure.kind,
            failure.message.clone(),
            Some(&failure),
        );
        assert_eq!(value["schema"], "marula.update/1");
        assert_eq!(value["error"]["kind"], "needs-person");
        assert_eq!(value["error"]["rolled_back"], true);
        assert_eq!(value["error"]["needs_operator"], true);
        assert_eq!(
            value["error"]["restore_error"],
            "could not restore marula.env"
        );
        assert_eq!(value["error"]["backup"], "/srv/marula/backups/0.9.0");
        assert_eq!(value["manual"][0], "restore from backup");
    }

    #[test]
    fn update_suggestions_mask_credentials_but_keep_plain_overrides() {
        assert_eq!(
            mask_update_set_assignment("MARULA_APP_DATABASE_URL=postgres://user:secret@db/marula"),
            "MARULA_APP_DATABASE_URL=…"
        );
        assert_eq!(
            mask_update_set_assignment("EXTRA_DSN=postgres://user:secret@db/marula"),
            "EXTRA_DSN=postgres://…@db/marula"
        );
        assert_eq!(
            mask_update_set_assignment("MARULA_HTTP_PORT=8090"),
            "MARULA_HTTP_PORT=8090"
        );
    }

    #[test]
    fn artifact_signing_subcommands_parse() {
        assert!(matches!(
            parse(&["artifact", "keygen", "--out", "mldsa.secret"]),
            Ok(Command::Artifact {
                action: ArtifactAction::Keygen { .. }
            })
        ));
        assert!(matches!(
            parse(&[
                "artifact",
                "sign",
                "--key",
                "mldsa.secret",
                "--input",
                "SHA256SUMS"
            ]),
            Ok(Command::Artifact {
                action: ArtifactAction::Sign { .. }
            })
        ));
        assert!(matches!(
            parse(&[
                "artifact",
                "verify-mldsa",
                "--key",
                "mldsa65.pub",
                "--input",
                "SHA256SUMS",
                "--signature",
                "SHA256SUMS.mldsa"
            ]),
            Ok(Command::Artifact {
                action: ArtifactAction::VerifyMldsa { .. }
            })
        ));
        assert!(matches!(
            parse(&[
                "artifact",
                "verify",
                "--sums",
                "SHA256SUMS",
                "--signature",
                "SHA256SUMS.sig",
                "--key",
                "allowed_signers",
                "--mldsa-key",
                "mldsa65.pub"
            ]),
            Ok(Command::Artifact {
                action: ArtifactAction::Verify {
                    mldsa_signature: None,
                    ..
                }
            })
        ));
    }

    #[test]
    fn a_configured_mldsa_key_requires_a_sidecar_and_verifies_it() {
        let dir =
            std::env::temp_dir().join(format!("marula-mldsa-verify-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("scratch directory");
        let manifest = dir.join("release.json");
        let text = "{\"version\":\"0.4.0\"}";
        std::fs::write(&manifest, text).expect("manifest");
        let secret = marula_core_cli::artifact_signing::parse_secret_key(&format!(
            "mldsa65-seed:{}",
            hex::encode([7u8; 32])
        ))
        .expect("test key");
        let anchor = dir.join("mldsa65.pub");
        std::fs::write(&anchor, format!("{}\n", secret.public_key_anchor())).expect("anchor");

        // A key without a sidecar refuses instead of silently passing.
        let missing = verify_manifest_file(
            &manifest,
            text,
            None,
            &[],
            std::slice::from_ref(&anchor),
            None,
            "releases@getmarula.com",
            Output::default(),
            true,
        )
        .expect_err("a configured key needs a signature");
        assert!(
            missing
                .to_string()
                .contains("ML-DSA-65 signature is required"),
            "{missing}"
        );

        // With the sidecar the same check verifies the exact manifest bytes.
        let signature = marula_core_cli::artifact_signing::sign_message(&secret, text.as_bytes())
            .expect("sign");
        std::fs::write(dir.join("release.json.mldsa"), format!("{signature}\n")).expect("sidecar");
        let verified = verify_manifest_file(
            &manifest,
            text,
            None,
            &[],
            std::slice::from_ref(&anchor),
            None,
            "releases@getmarula.com",
            Output::default(),
            true,
        )
        .expect("the sidecar verifies");
        assert!(verified);

        // A tampered manifest refuses.
        let tampered = verify_manifest_file(
            &manifest,
            "{\"version\":\"0.5.0\"}",
            None,
            &[],
            std::slice::from_ref(&anchor),
            None,
            "releases@getmarula.com",
            Output::default(),
            true,
        )
        .expect_err("a changed manifest refuses");
        assert!(
            matches!(
                tampered.downcast_ref::<update::UpdateError>(),
                Some(update::UpdateError::Mldsa(_))
            ),
            "{tampered}"
        );

        // A sidecar present with no key is never counted as verified.
        let unverified = verify_manifest_file(
            &manifest,
            text,
            None,
            &[],
            &[],
            None,
            "releases@getmarula.com",
            Output::default(),
            true,
        )
        .expect("reading without a key is allowed");
        assert!(!unverified);

        // An explicit ML-DSA signature without a key refuses.
        let explicit_bad = verify_manifest_file(
            &manifest,
            text,
            None,
            &[],
            &[],
            Some(&dir.join("release.json.mldsa")),
            "releases@getmarula.com",
            Output::default(),
            true,
        )
        .expect_err("an unverifiable signature refuses");
        assert!(
            explicit_bad.to_string().contains("no --mldsa-key"),
            "{explicit_bad}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
