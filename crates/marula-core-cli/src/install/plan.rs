//! The plan: data, not prose (Wave 60 lane W60-2).
//!
//! A plan is a list of file writes and command steps. Each one carries the
//! reason it exists and the descriptor field that justifies it, so `--dry-run`
//! and `--apply` read the same object (ADR 0026). The recommendation is
//! separate because it answers a different question: not "what will happen" but
//! "which shape fits this machine, and what would it take to fit the next one".

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::deploy::{DeployDescriptor, Param, ParamKind, Profile};

use super::host::HostFacts;

/// Which shape to install and what the operator changed.
#[derive(Debug, Clone)]
pub struct Selection {
    pub profile: String,
    /// Parameter overrides, as `NAME=value`. A name the descriptor does not
    /// publish is refused rather than passed through.
    pub overrides: BTreeMap<String, String>,
    /// Where the deployment's files live.
    pub dir: PathBuf,
    /// Where the application images come from: this checkout, or a registry.
    pub images: ImageSource,
    /// The registry prefix, when `images` is [`ImageSource::Registry`].
    pub image_base: Option<String>,
    /// One digest per application service, as `sha256:<hex>`. A registry
    /// install refuses to plan without one for every service it starts.
    pub image_digests: BTreeMap<String, String>,
    /// What the long-running services do after a crash or a daemon restart.
    pub restart: RestartPolicy,
    /// Whether the plan may ask this host about its docker state.
    ///
    /// Off by default so a plan stays a pure function of the descriptor and the
    /// selection: a test that builds a plan must not depend on which volumes the
    /// machine running it happens to hold. The `install` command turns it on,
    /// because that is where a real volume matters.
    pub probe_volumes: bool,
    /// Whether this plan may run on a host that misses the profile's floors.
    ///
    /// Off by default, because the floors are the installer's answer to "will
    /// this box still be serving a team next month", and a shape that starts on
    /// a box too small for it fails later, somewhere the operator cannot connect
    /// back to this decision. A developer install turns it on to plan a shape
    /// this machine cannot carry; the plan says what it is short of rather than
    /// pretending the floors were met.
    pub allow_unfit: bool,
    /// Values the install already holds, carried into this plan.
    ///
    /// Applied after the profile's presets and before the operator's overrides.
    /// A carried name is not validated against the catalogue: a lever this
    /// build's catalogue no longer describes is kept and named in
    /// [`Plan::notes`], because dropping it silently rewrites an install the
    /// operator did not ask to change.
    pub carried: BTreeMap<String, String>,
    /// The profile the install already runs, when the directory holds one. A
    /// selection naming a different profile is a deliberate shape change; the
    /// old shape's tuned values are rebuilt rather than carried.
    pub installed_profile: Option<String>,
}

/// Where the application images come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSource {
    /// Build from this checkout. The shape a developer install uses, and the
    /// only shape that works before a registry has published anything.
    #[default]
    Build,
    /// Pull the release's images by digest. An install that needs no source and
    /// no Rust toolchain on the target, which is what a release bundle is for.
    Registry,
}

impl ImageSource {
    /// Parses the value an operator types.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "build" => Some(Self::Build),
            "registry" => Some(Self::Registry),
            _ => None,
        }
    }
}

/// What Docker does with a service that exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    /// Restarts after a crash and after a daemon restart, but a deliberate
    /// `docker compose stop` stays stopped.
    #[default]
    UnlessStopped,
    /// Restarts even after a deliberate stop.
    Always,
    /// Never restarts: a developer install that wants the failure in front of
    /// it rather than hidden behind a loop.
    No,
}

impl RestartPolicy {
    /// The value Docker understands.
    #[must_use]
    pub fn as_compose(self) -> &'static str {
        match self {
            RestartPolicy::UnlessStopped => "unless-stopped",
            RestartPolicy::Always => "always",
            RestartPolicy::No => "no",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "unless-stopped" => Some(Self::UnlessStopped),
            "always" => Some(Self::Always),
            "no" => Some(Self::No),
            _ => None,
        }
    }

    /// The sentence a wizard prints under the choice. The last clause is the
    /// part operators are surprised by, so it is not left implicit.
    #[must_use]
    pub fn consequence(self) -> &'static str {
        match self {
            RestartPolicy::UnlessStopped => {
                "Comes back after a crash and after the Docker daemon restarts. A deliberate stop stays stopped. It only starts at boot if Docker itself does."
            }
            RestartPolicy::Always => {
                "Comes back even after a deliberate stop, which surprises people who ran `compose stop`. It only starts at boot if Docker itself does."
            }
            RestartPolicy::No => {
                "Stays down when it exits. Right for a box you are working on, wrong for one that serves a team."
            }
        }
    }
}

/// Splits a `NAME=value` assignment, trimmed the way planning reads it.
///
/// Planning and the rerun suggestion parse one assignment with this function, so
/// a name with a space before the `=` is the same name in both places.
#[must_use]
pub fn split_assignment(assignment: &str) -> Option<(&str, &str)> {
    assignment
        .split_once('=')
        .map(|(name, value)| (name.trim(), value.trim()))
}

impl Selection {
    #[must_use]
    pub fn new(profile: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            profile: profile.into(),
            overrides: BTreeMap::new(),
            images: ImageSource::Build,
            image_base: None,
            image_digests: BTreeMap::new(),
            restart: RestartPolicy::UnlessStopped,
            probe_volumes: false,
            allow_unfit: false,
            dir: dir.into(),
            carried: BTreeMap::new(),
            installed_profile: None,
        }
    }

    /// Adds one `NAME=value` override. The shape is parsed here so an operator's
    /// typo is an argument error, not a silently ignored setting.
    pub fn set(&mut self, assignment: &str) -> Result<(), PlanError> {
        let (name, value) = split_assignment(assignment)
            .ok_or_else(|| PlanError::BadOverride(assignment.to_string()))?;
        if name.is_empty() {
            return Err(PlanError::BadOverride(assignment.to_string()));
        }
        // Both of these are substituted into `postgres://…:PASSWORD@host` without
        // percent-encoding, so a delimiter would truncate the authority.
        if matches!(name, "POSTGRES_PASSWORD" | "MARULA_APP_PASSWORD")
            && !value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
        {
            return Err(PlanError::PasswordNotUrlSafe {
                name: name.to_string(),
            });
        }
        self.overrides.insert(name.to_string(), value.to_string());
        Ok(())
    }
}

/// The one profile the installer will never choose for you.
pub const DEMO_PROFILE: &str = "demo";

/// Why a selection cannot become a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    UnknownProfile {
        asked: String,
        known: Vec<String>,
    },
    UnknownLever {
        name: String,
        suggestion: Option<String>,
    },
    /// A published lever whose value is outside the set the process accepts.
    ///
    /// The catalogue publishes a closed vocabulary for the levers whose parser
    /// refuses anything else. Writing a value outside it would report a change
    /// the process ignores or falls back from.
    ValueNotAllowed {
        name: String,
        value: String,
        allowed: Vec<&'static str>,
    },
    /// A published lever whose value is not the kind the descriptor names.
    ///
    /// The kind is what the process parses: an integer lever written as
    /// `notaport` reaches Compose as a string, and a port outside the TCP range
    /// fails the container step after the file was already written. Refusing at
    /// plan time keeps the cost on the review instead of on a failed start.
    ValueNotOfKind {
        name: String,
        expected: &'static str,
    },
    BadOverride(String),
    /// A password is spliced into a connection URL without encoding, so a value
    /// holding a URL delimiter would end the authority and point the client at a
    /// host that is not there. The compose file's own header asks for hex for the
    /// same reason; this refuses an override that would break it.
    PasswordNotUrlSafe {
        name: String,
    },
    /// The host does not meet the profile's floors.
    FloorsNotMet {
        profile: String,
        missing: Vec<String>,
    },
    /// A selected shape's Compose overlay hard-codes this lever.
    ///
    /// The service's own `environment` map wins over `marula.env`, so writing
    /// the value would report a change the container never reads.
    OverlayPinned {
        profile: String,
        name: String,
    },
    /// A selected shape's Compose overlay replaces this URL instead of reading
    /// it, so the override would sit in `marula.env` while the service kept
    /// dialling the bundled database.
    OverlayIgnoresUrl {
        profile: String,
        name: String,
    },
    /// A registry install with no digest for a service it would start. A tag is
    /// mutable; a digest is what the release signed.
    ImageDigestMissing {
        service: String,
    },
    /// A registry install with no registry to pull from.
    ImageBaseMissing,
    /// The demo shape builds its seeder from this checkout, and a release archive
    /// carries no sources. Refused at plan time rather than left to a build that
    /// cannot work.
    DemoNeedsSources,
    /// The detected target cannot do what the selection asks for.
    TargetUnavailable {
        target: &'static str,
        reason: String,
    },
    /// A volume from an earlier install already holds the owner role's password,
    /// and this plan generated a new one.
    ///
    /// Postgres sets `POSTGRES_PASSWORD` when it initialises a volume and never
    /// again, so the stack starts, the API's health check passes, and the migrate
    /// one-shot dies on authentication. Failing here says which volume and which
    /// way out; failing there said "pool timed out" for a day (W60-6).
    VolumeHoldsAnotherPassword {
        volume: String,
    },
    /// A generated value the compose env file cannot carry unchanged. `$`
    /// begins an interpolation, whitespace before `#` begins a comment, and
    /// the ends are trimmed, so a path holding one of them would reach the
    /// container as a different path from the one the plan used.
    UnrepresentableEnvValue {
        name: String,
        value: String,
    },
    /// The install record could not be rendered, so the plan cannot say what
    /// the install owns.
    Record(String),
    /// A target that cannot remove has to say so, and a directory whose install
    /// record cannot be read is not a directory to guess over.
    InstallRefused(String),
    /// The descriptor itself is unusable, which should be impossible in a
    /// released binary but is checked rather than assumed.
    Descriptor(String),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProfile { asked, known } => {
                write!(f, "unknown profile {asked:?} — known: {}", known.join(", "))
            }
            Self::UnknownLever { name, suggestion } => match suggestion {
                Some(suggestion) => {
                    write!(f, "unknown lever {name} — did you mean {suggestion}?")
                }
                None => write!(f, "{name} is not a lever this build publishes"),
            },
            // The value is deliberately not printed: a lever with a closed
            // vocabulary is not a secret today, and an error message is the
            // wrong place for a future one to start leaking.
            Self::ValueNotAllowed { name, allowed, .. } => write!(
                f,
                "{name} takes one of: {}; the value given is not one of them",
                allowed.join(", ")
            ),
            Self::ValueNotOfKind { name, expected } => {
                write!(f, "{name} takes {expected}; the value given is not one")
            }
            Self::BadOverride(raw) => write!(f, "expected NAME=value, got {raw:?}"),
            Self::PasswordNotUrlSafe { name } => write!(
                f,
                "{name} is pasted into a connection URL and may only contain letters, digits, \
                 '-', '.', '_' or '~'. Generate one with `openssl rand -hex 32`"
            ),
            Self::UnrepresentableEnvValue { name, value } => write!(
                f,
                "{name} is {value:?}, and the compose env file cannot carry a value containing \
                 '$', '#', or surrounding whitespace. Choose a directory without them, or pass \
                 --set {name}=<such a path>"
            ),
            Self::FloorsNotMet { profile, missing } => write!(
                f,
                "profile {profile} needs more machine than this host has: {}",
                missing.join("; ")
            ),
            Self::OverlayPinned { profile, name } => write!(
                f,
                "{name} is hard-coded in the {profile} shape's Compose overlay, so writing it \
                 would report a change the running service never reads. Edit the overlay \
                 deliberately if the shape should change, or leave the value alone"
            ),
            Self::OverlayIgnoresUrl { profile, name } => write!(
                f,
                "the {profile} shape's Compose overlay writes the service's connection URL \
                 itself, so it never reads {name}: the value would sit in marula.env while the \
                 container kept dialling the bundled Postgres. Set it on the split shape, or \
                 edit the overlay deliberately if the shape should change"
            ),
            Self::ImageDigestMissing { service } => write!(
                f,
                "a registry install needs a digest for {service}: a tag can be moved, and the \
                 release signs a digest. The release's release.json carries one per service"
            ),
            Self::DemoNeedsSources => write!(
                f,
                "the demo shape builds its seeder from a source checkout, and a release archive \
                 carries no sources. Run it from a clone with --images build, or pick another shape"
            ),
            Self::ImageBaseMissing => {
                write!(
                    f,
                    "a registry install needs the registry prefix the release published to, \
                     as in ghcr.io/marulahq/marula. Type it under Application images in \
                     settings, or pass --image-base on a terminal. A release bundle's \
                     release.json already names it"
                )
            }
            Self::TargetUnavailable { target, reason } => {
                write!(f, "the {target} target cannot run here: {reason}")
            }
            Self::VolumeHoldsAnotherPassword { volume } => write!(
                f,
                "the docker volume {volume} already holds an owner password from an \
                 earlier install, and this plan would generate a new one. Postgres sets \
                 that password once, when it initialises a volume, so the stack would \
                 come up with the API healthy and the migrate step failing on \
                 authentication. Either remove the volume if its data is disposable \
                 (`docker volume rm {volume}`), or pass the password it holds with \
                 `--set POSTGRES_PASSWORD=<that value>`"
            ),
            Self::Record(reason) => write!(f, "the install record could not be written: {reason}"),
            Self::InstallRefused(reason) => {
                write!(
                    f,
                    "this directory holds an install this build cannot read: {reason}"
                )
            }
            Self::Descriptor(reason) => write!(f, "the deploy descriptor is unusable: {reason}"),
        }
    }
}

impl std::error::Error for PlanError {}

/// What the installer recommends, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recommendation {
    /// The profile this host can run. `None` means no shipped profile fits.
    pub profile: Option<String>,
    /// Why, one line per fact that decided it.
    pub why: Vec<String>,
    /// What the next profile up would need, in numbers. `None` when this host
    /// already fits the largest shipped shape.
    pub shortfall: Option<Shortfall>,
    /// Whether the embedding model the chosen profile presets fits this host.
    /// When it does not, the plan says so and names the cloud path (R14).
    pub embedding_fits: bool,
}

/// What one profile would need beyond this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortfall {
    pub profile: String,
    pub needs: Vec<String>,
}

/// Scores a host against every profile the descriptor publishes.
///
/// The rule (ADR 0026 §3): a profile fits when cores, memory and free disk each
/// meet its floors. Among the fitting profiles, `split` wins because it is the
/// shipped topology; otherwise the one with the fewest services wins, which is
/// `all-in-one`. Below every floor the answer is `None`, and the caller offers
/// the cloud embedding path rather than a shape the box cannot carry.
#[must_use]
pub fn recommend(desc: &DeployDescriptor, facts: &HostFacts) -> Recommendation {
    let mut why = Vec::new();
    let mut fitting: Vec<&Profile> = Vec::new();
    let mut shortfalls: Vec<Shortfall> = Vec::new();
    for profile in &desc.profiles {
        // A demo has a published password and seeded data. Fitting the machine
        // is not a reason to hand somebody one, so it never wins a score — it is
        // chosen by name, and only by name.
        if profile.name == DEMO_PROFILE {
            continue;
        }
        let needs = missing_for(profile, facts);
        if needs.is_empty() {
            why.push(format!(
                "{} fits: {} cores, {} MB, {} GB free",
                profile.name, profile.floors.cores, profile.floors.ram_mb, profile.floors.disk_gb
            ));
            fitting.push(profile);
        } else {
            shortfalls.push(Shortfall {
                profile: profile.name.to_string(),
                needs,
            });
        }
    }
    let chosen = fitting
        .iter()
        .find(|profile| profile.name == "split")
        .or_else(|| fitting.iter().min_by_key(|profile| profile.services.len()))
        .copied();
    // The shortfall is the next shape up when this host fits one, and the
    // closest shape when it fits none: "what would it take" is the question an
    // operator with a small box is actually asking.
    let shortfall = match chosen {
        Some(chosen) => shortfalls
            .into_iter()
            .find(|candidate| candidate.profile != chosen.name),
        None => shortfalls
            .into_iter()
            .min_by_key(|candidate| candidate.needs.len()),
    };
    // False when nothing fits: the model question cannot be better than the
    // profile question, so "no" is the answer that does not overpromise.
    let embedding_fits = chosen.is_some_and(|profile| embedding_fits(profile, facts));
    if chosen.is_none() {
        why.push("no shipped profile fits this host".to_string());
    }
    Recommendation {
        profile: chosen.map(|profile| profile.name.to_string()),
        why,
        shortfall,
        embedding_fits,
    }
}

/// What a host lacks for one profile, in the operator's units.
#[must_use]
pub fn missing_for(profile: &Profile, facts: &HostFacts) -> Vec<String> {
    let mut needs = Vec::new();
    if facts.cores < profile.floors.cores {
        needs.push(format!(
            "{} cores (has {})",
            profile.floors.cores, facts.cores
        ));
    }
    match facts.ram_mb {
        Some(have) if have >= profile.floors.ram_mb => {}
        // A host that publishes no memory reading cannot prove it fits. Saying
        // so is the honest answer; treating unknown as enough is how a box runs
        // out of memory during the first re-index.
        Some(have) => needs.push(format!(
            "{} MB memory (has {})",
            profile.floors.ram_mb, have
        )),
        None => needs.push(format!(
            "{} MB memory (this platform publishes no reading)",
            profile.floors.ram_mb
        )),
    }
    match facts.free_disk_gb {
        Some(have) if have >= profile.floors.disk_gb => {}
        Some(have) => needs.push(format!(
            "{} GB free disk (has {})",
            profile.floors.disk_gb, have
        )),
        None => needs.push(format!(
            "{} GB free disk (unreadable)",
            profile.floors.disk_gb
        )),
    }
    needs
}

/// Whether the embedding model a profile presets fits the host's measured
/// capacity. A cloud model carries no local floor and always fits.
#[must_use]
pub fn embedding_fits(profile: &Profile, facts: &HostFacts) -> bool {
    use core_domain::embedding::{Catalogue, EmbeddingTier, MODEL_ENV, PROVIDER_ENV, TIER_ENV};

    let tier = profile
        .sets
        .get(TIER_ENV)
        .and_then(|value| EmbeddingTier::parse(value))
        .unwrap_or(EmbeddingTier::Standard);
    let provider = profile.sets.get(PROVIDER_ENV).copied().unwrap_or("ollama");
    let catalogue = Catalogue::builtin();
    let entry = match profile.sets.get(MODEL_ENV) {
        Some(id) => catalogue.find(id),
        None => catalogue.for_tier(tier, provider),
    };
    let Some(entry) = entry else { return true };
    if !entry.floor.is_local() {
        return true;
    }
    entry.floor.cores <= facts.cores && facts.ram_mb.is_none_or(|have| entry.floor.ram_mb <= have)
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub kind: StepKind,
    /// Why this step exists, in one sentence.
    pub reason: String,
    /// The descriptor field that justifies it (`profiles[split].floors`,
    /// `params.DATABASE_URL`, …), so a reader can check the claim.
    pub source: String,
}

/// What a step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepKind {
    WriteFile {
        path: PathBuf,
        contents: String,
    },
    Run {
        program: String,
        args: Vec<String>,
    },
    /// Create a directory the plan needs before a start.
    ///
    /// Compose creates a missing bind-mount source as root, which a later
    /// certificate write by a non-root operator cannot use. Creating it as the
    /// operator, private, is the one thing that has to happen before `up`.
    /// `mode` is the directory permission the step applies on creation: `0700`
    /// for private TLS material, `0755` for the redacted status mount source
    /// the API container must search.
    CreateDir {
        path: PathBuf,
        mode: u32,
    },
}

impl Step {
    /// The step in one line, for `--dry-run`.
    #[must_use]
    pub fn headline(&self) -> String {
        match &self.kind {
            StepKind::WriteFile { path, .. } => format!("write {}", path.display()),
            StepKind::Run { program, args } => format!("run {program} {}", args.join(" ")),
            StepKind::CreateDir { path, .. } => format!("create {}", path.display()),
        }
    }
}

/// What a secret reads as in every rendering: the terminal's dry run, the
/// wizard's config panel, a copied plan. One mask, so an operator cannot mistake
/// the UI's mark for a value the CLI would print.
pub const MASK: &str = "****";

/// The secret values an env text contains, longest first.
///
/// Purpose: a credential can appear somewhere other than its own assignment —
/// `DATABASE_URL` carries the application password inside the URL — so masking
/// only the line named `MARULA_APP_PASSWORD` leaves the password on screen. Both
/// renderings (the plan's text and the wizard's table) mask by value.
///
/// Short values are skipped: a password of one or two characters would otherwise
/// replace every matching character in the document.
#[must_use]
pub fn secret_values(secret_names: &[String], contents: &str) -> Vec<String> {
    let mut values: Vec<String> = contents
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, value)| {
            !value.trim().is_empty() && secret_names.iter().any(|secret| secret == name.trim())
        })
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| value.len() >= 8)
        .collect();
    // A database URL carries its own password in the userinfo. It may not equal
    // the separate password line (a hand-set URL can use another role), and a
    // short password would fail the length filter above, so it is read from the
    // URL itself and masked at any length.
    for line in contents.lines() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if !matches!(
            name.trim(),
            "MARULA_APP_DATABASE_URL"
                | "MARULA_WORKER_APP_DATABASE_URL"
                | "MARULA_LISTEN_DATABASE_URL"
                | "DATABASE_URL"
        ) {
            continue;
        }
        let value = value.trim();
        let Some((start, end)) = url_password_bounds(value) else {
            continue;
        };
        let encoded = &value[start..end];
        if !encoded.is_empty() {
            values.push(encoded.to_string());
        }
        if let Some(decoded) = percent_decode(encoded) {
            if !decoded.is_empty() {
                values.push(decoded);
            }
        }
    }
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();
    values
}

/// Replaces every known secret value inside `text` with [`MASK`].
#[must_use]
pub fn mask_secrets(text: &str, secrets: &[String]) -> String {
    let mut masked = text.to_string();
    for secret in secrets {
        masked = masked.replace(secret, MASK);
    }
    masked
}

/// A complete plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub target: &'static str,
    pub profile: String,
    pub facts: HostFacts,
    pub steps: Vec<Step>,
    /// What stays manual, named rather than implied: an install that silently
    /// leaves the backup target unset is the install nobody finishes.
    pub manual: Vec<String>,
    /// What this plan noticed and did not decide for the operator: a lever the
    /// build dropped, a shape change rebuilding tuned values, a pooled URL with
    /// no pooler. A note is not a failure; it is the sentence the operator
    /// needs before saying yes.
    pub notes: Vec<String>,
    /// Values the plan writes but must not print: a generated key in a
    /// scrollback or a CI log is a leaked key.
    pub secret_names: Vec<String>,
    /// Shape-tuned names this plan rebuilt from the new profile. A review screen
    /// that judged "kept" by byte equality would call a rebuilt value kept when
    /// the new profile happens to set the same number; this is the planner's own
    /// answer.
    pub dropped: Vec<String>,
}

impl Plan {
    /// The plan as an operator reads it before applying it.
    #[must_use]
    pub fn render(&self) -> String {
        self.render_titled("install plan")
    }

    /// The same rendering under another verb's name, so repair prints a repair
    /// plan without pretending it is an install.
    #[must_use]
    pub fn render_titled(&self, title: &str) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{title} — profile {}, target {}\n\n",
            self.profile, self.target
        ));
        out.push_str("this host:\n");
        for line in self.facts.describe() {
            out.push_str(&format!("  {line}\n"));
        }
        out.push_str(&format!(
            "\nthis plan writes {} file(s) and runs {} command(s):\n",
            self.writes().len(),
            self.steps
                .iter()
                .filter(|step| matches!(step.kind, StepKind::Run { .. }))
                .count()
        ));
        out.push_str("\nsteps:\n");
        for (i, step) in self.steps.iter().enumerate() {
            out.push_str(&format!("  {}. {}\n", i + 1, step.headline()));
            out.push_str(&format!("     why: {}\n", step.reason));
            out.push_str(&format!("     field: {}\n", step.source));
            if let StepKind::WriteFile { contents, .. } = &step.kind {
                out.push_str("     contents:\n");
                for line in self.redact(contents).lines() {
                    out.push_str(&format!("       {line}\n"));
                }
            }
        }
        if !self.manual.is_empty() {
            out.push_str("\nstays manual (the installer will not invent these):\n");
            for item in &self.manual {
                out.push_str(&format!("  - {item}\n"));
            }
        }
        if !self.notes.is_empty() {
            out.push_str("\nnotes:\n");
            for note in &self.notes {
                out.push_str(&format!("  - {note}\n"));
            }
        }
        out
    }

    /// The file contents with every secret masked, for `--dry-run`.
    ///
    /// Masked by VALUE, not only by line: a generated password also appears
    /// inside `DATABASE_URL`, and a dry run that hides the line while printing
    /// the URL has not hidden anything.
    #[must_use]
    pub fn redact(&self, contents: &str) -> String {
        let secrets = secret_values(&self.secret_names, contents);
        contents
            .lines()
            .map(|line| {
                if let Some((name, _)) = line.split_once('=') {
                    if self.secret_names.iter().any(|secret| secret == name.trim()) {
                        return format!("{name}={MASK}");
                    }
                }
                mask_secrets(line, &secrets)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every file the plan writes, in order.
    #[must_use]
    pub fn writes(&self) -> Vec<(&Path, &str)> {
        self.steps
            .iter()
            .filter_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } => Some((path.as_path(), contents.as_str())),
                StepKind::Run { .. } | StepKind::CreateDir { .. } => None,
            })
            .collect()
    }
}

/// The effective environment a profile produces: catalogue defaults, the
/// profile's presets over them, then the operator's overrides.
#[must_use]
pub fn effective_env(
    desc: &DeployDescriptor,
    profile: &Profile,
    selection: &Selection,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for param in &desc.params {
        if let Some(default) = param.default {
            env.insert(param.name.to_string(), default.to_string());
        }
    }
    for (name, value) in &profile.sets {
        env.insert((*name).to_string(), (*value).to_string());
    }
    // Values the install already holds sit between the shape's presets and the
    // operator's word. A same-shape re-apply carries values identical to the
    // presets; an upgrade keeps a value the operator changed by hand. An
    // explicit `--set` still wins.
    for (name, value) in &selection.carried {
        env.insert(name.clone(), value.clone());
    }
    for (name, value) in &selection.overrides {
        env.insert(name.clone(), value.clone());
    }
    env
}

/// The connection parameters every Postgres client in the stack appends when
/// the install serves TLS.
///
/// A URL query rather than three rewritten URLs: the shipped compose defaults
/// stay one expression each, an operator's whole-URL override keeps winning
/// without a suffix glued onto a string the plan did not build, and an install
/// with no CA has an empty value instead of a path to a file that is not there.
///
/// The path is the container's, not the host's: `postgres-tls` mounts the CA at
/// this location in every client service.
pub const POSTGRES_TLS_PARAMS: &str = "?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt";

/// The env name that carries [`POSTGRES_TLS_PARAMS`].
pub const POSTGRES_TLS_PARAMS_NAME: &str = "MARULA_POSTGRES_TLS_PARAMS";

/// The env name that arms the boot-time transport check.
pub const REQUIRE_TRANSPORT_TLS_NAME: &str = "MARULA_REQUIRE_TRANSPORT_TLS";

/// The shipped Valkey URL when the stack serves transport TLS on the cache
/// link. Valkey listens for TLS on 6380 and `port 0` closes plaintext 6379.
pub const REDIS_TLS_URL: &str = "rediss://redis:6380/0";

/// The env name that carries [`REDIS_TLS_URL`] to the compose defaults.
pub const REDIS_TLS_URL_NAME: &str = "MARULA_REDIS_TLS_URL";

/// The GlitchTip cache URL when Valkey serves TLS. GlitchTip keeps its own
/// database number (1) so the tracker cache sits beside, not inside, the
/// application's event stream.
pub const GLITCHTIP_REDIS_TLS_URL: &str = "rediss://redis:6380/1";

/// The env name that carries [`GLITCHTIP_REDIS_TLS_URL`] to the compose
/// default for the optional observability profile.
pub const GLITCHTIP_REDIS_TLS_URL_NAME: &str = "MARULA_GLITCHTIP_REDIS_URL";

/// The env name that tells the published host port which container port to
/// target: 6380 with Valkey TLS on, the compose default 6379 otherwise.
pub const REDIS_PUBLISH_PORT_NAME: &str = "MARULA_REDIS_PUBLISH_PORT";

/// The env name that turns Valkey TLS on.
pub const REDIS_SSL_NAME: &str = "MARULA_REDIS_SSL";

/// The shipped S3 endpoint when the stack serves S3 TLS: the terminator in
/// front of Garage, reached by the shipped S3 hostname the garage leaf names.
pub const S3_TLS_URL: &str = "https://garage:3900";

/// The env name that carries [`S3_TLS_URL`] to the compose defaults.
pub const S3_TLS_URL_NAME: &str = "MARULA_S3_TLS_URL";

/// The env name that turns S3 TLS on.
pub const S3_SSL_NAME: &str = "MARULA_S3_SSL";

/// The switch that turns TLS on for the internal HTTP seams.
pub const HTTP_TLS_SWITCH_NAME: &str = "MARULA_HTTP_TLS";

/// The in-container read-only mount where the core-api reads the redacted
/// certificate status snapshot (host `<MARULA_TLS_DIR>/status/status.json`).
pub const DEFAULT_TLS_STATUS_DIR: &str = "/etc/marula/tls-status";

/// The env name carrying that in-container snapshot directory to core-api.
pub const TLS_STATUS_DIR_NAME: &str = "MARULA_TLS_STATUS_DIR";

/// The CA path the internal HTTP clients read when the seam switch is on.
pub const HTTP_TLS_CA_NAME: &str = "MARULA_HTTP_TLS_CA";

/// The shipped in-container CA path for the internal HTTP seams.
pub const DEFAULT_HTTP_TLS_CA: &str = core_tls::trust::DEFAULT_HTTP_TLS_CA;

/// The shipped HTTPS URLs the compose defaults interpolate when the HTTP seam
/// switch is on. The proxy presents one leaf per seam under these aliases.
pub const CORE_API_TLS_URL: &str = "https://core-api-tls:8443";
pub const WORKER_TLS_URL: &str = "https://worker-tls:8443";
pub const WORKER_ALL_IN_ONE_TLS_URL: &str = "https://core-api-tls:8444";
pub const OLLAMA_TLS_URL: &str = "https://ollama-tls:8443";
pub const OTEL_TLS_ENDPOINT: &str = "https://otel-collector-tls:8443";

/// The env names carrying those derived URLs to the compose defaults.
pub const CORE_API_TLS_URL_NAME: &str = "MARULA_CORE_API_TLS_URL";
pub const WORKER_TLS_URL_NAME: &str = "MARULA_WORKER_INTERNAL_TLS_URL";
pub const OLLAMA_TLS_URL_NAME: &str = "MARULA_OLLAMA_TLS_URL";
pub const OTEL_TLS_ENDPOINT_NAME: &str = "MARULA_OTEL_TLS_ENDPOINT";

/// The switch that chooses the Valkey transport, and the values derived from
/// it. Kept beside the Postgres ones so both links resolve the same way.
fn shipped_redis_url(url: &str) -> bool {
    matches!(url, "redis://redis:6379/0" | REDIS_TLS_URL)
}

/// The shipped S3 endpoints: the plaintext default and the TLS terminator.
fn shipped_s3_url(url: &str) -> bool {
    matches!(url, "http://garage:3900" | S3_TLS_URL)
}

/// The values the compose file interpolates for Postgres transport TLS.
///
/// Install state, not application configuration: the descriptor does not
/// describe these names, so they belong beside the compose contract rather than
/// in the parameter catalogue. Two are derived for the compose file;
/// `MARULA_REQUIRE_TRANSPORT_TLS` is also read by core-api and the worker at
/// boot, which is why the plan writes it beside the switch instead of letting a
/// process infer the posture from a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeState {
    /// Where the internal CA and the service leaves live on the host.
    pub tls_dir: PathBuf,
    /// Whether the server command offers TLS.
    pub postgres_tls: bool,
    /// Whether Valkey offers TLS on 6380 and the stack's clients dial it.
    pub redis_tls: bool,
    /// Whether the S3 terminator serves TLS on 3900 and the stack's clients
    /// dial it.
    pub s3_tls: bool,
    /// Whether the HTTP terminator serves the internal seams and the stack's
    /// internal URLs use https.
    pub http_tls: bool,
    /// The lines written into `marula.env`.
    pub values: BTreeMap<&'static str, String>,
}

impl ComposeState {
    /// Resolves the values against what this plan already holds.
    ///
    /// Precedence is the operator's `--set`, then the previous install, then
    /// the default: TLS on for a new install, and the CA in `<dir>/tls` rather
    /// than inside the unpacked release, so an update that replaces the
    /// release cannot replace the trust anchor with it. The client parameters
    /// and the boot-time posture are derived from the switch, never carried
    /// independently: a plaintext install must not keep either.
    #[must_use]
    pub fn resolve(
        profile_name: &str,
        dir: &Path,
        overrides: &BTreeMap<String, String>,
        carried: &BTreeMap<String, String>,
    ) -> Self {
        let pick = |name: &str| {
            overrides
                .get(name)
                .or_else(|| carried.get(name))
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        // A relative `--set` is read against the install directory, not the
        // process's working directory: the two differ for a bundle install, and
        // Compose resolves the volume's own relative path against the compose
        // file instead, so only an absolute value means one place to everything.
        let tls_dir = match pick("MARULA_TLS_DIR") {
            Some(value) if Path::new(&value).is_absolute() => PathBuf::from(value),
            Some(value) => super::record::absolute_dir(dir).join(value),
            None => super::record::absolute_dir(dir).join("tls"),
        };
        let postgres_tls = pick("MARULA_POSTGRES_SSL")
            .map(|value| !is_off(&value))
            .unwrap_or(true);
        let redis_tls = pick(REDIS_SSL_NAME)
            .map(|value| !is_off(&value))
            .unwrap_or(true);
        let s3_tls = pick(S3_SSL_NAME)
            .map(|value| !is_off(&value))
            .unwrap_or(true);
        let http_tls = pick(HTTP_TLS_SWITCH_NAME)
            .map(|value| !is_off(&value))
            .unwrap_or(true);
        let mut values = BTreeMap::new();
        values.insert("MARULA_TLS_DIR", compose_path(&tls_dir));
        values.insert(
            TLS_STATUS_DIR_NAME,
            pick(TLS_STATUS_DIR_NAME).unwrap_or_else(|| DEFAULT_TLS_STATUS_DIR.to_string()),
        );
        values.insert(
            "MARULA_POSTGRES_SSL",
            if postgres_tls { "on" } else { "off" }.to_string(),
        );
        values.insert(
            REDIS_SSL_NAME,
            if redis_tls { "on" } else { "off" }.to_string(),
        );
        values.insert(S3_SSL_NAME, if s3_tls { "on" } else { "off" }.to_string());
        values.insert(
            HTTP_TLS_SWITCH_NAME,
            if http_tls { "on" } else { "off" }.to_string(),
        );
        // The clients read the same switch the server does. Empty is a real
        // value here: the compose defaults interpolate it into a URL, and an
        // install with no CA must produce an unmodified plaintext URL rather
        // than one that names a certificate file nobody wrote.
        if postgres_tls {
            values.insert(POSTGRES_TLS_PARAMS_NAME, POSTGRES_TLS_PARAMS.to_string());
        }
        // The Valkey URL has a scheme instead of a query string. A shipped or
        // absent URL follows the switch; any other URL is the operator's and
        // stays whole. The published host port follows the switch too, so a
        // host-side client reaches the listener that is actually serving.
        let redis_url = pick("REDIS_URL");
        let custom_redis_url = redis_url.as_deref().filter(|url| !shipped_redis_url(url));
        if redis_tls {
            values.insert(REDIS_PUBLISH_PORT_NAME, "6380".to_string());
        }
        if redis_tls {
            if let Some(custom) = custom_redis_url {
                values.insert("REDIS_URL", custom.to_string());
            } else {
                values.insert(REDIS_TLS_URL_NAME, REDIS_TLS_URL.to_string());
            }
            values.insert(
                GLITCHTIP_REDIS_TLS_URL_NAME,
                GLITCHTIP_REDIS_TLS_URL.to_string(),
            );
        } else if let Some(custom) = custom_redis_url {
            values.insert("REDIS_URL", custom.to_string());
        }
        // The S3 endpoint follows the switch the same way: a shipped or absent
        // URL becomes the terminator's https://garage:3900, while any other
        // URL is the operator's and stays whole.
        let s3_endpoint = pick("S3_ENDPOINT");
        let custom_s3_endpoint = s3_endpoint.as_deref().filter(|url| !shipped_s3_url(url));
        if s3_tls {
            if let Some(custom) = custom_s3_endpoint {
                values.insert("S3_ENDPOINT", custom.to_string());
            } else {
                values.insert(S3_TLS_URL_NAME, S3_TLS_URL.to_string());
            }
        } else if let Some(custom) = custom_s3_endpoint {
            values.insert("S3_ENDPOINT", custom.to_string());
        }
        // The internal HTTP seams. The URL values follow the switch; an
        // operator's hand-set URL always wins whole in Compose.
        if http_tls {
            values.insert(CORE_API_TLS_URL_NAME, CORE_API_TLS_URL.to_string());
            values.insert(
                WORKER_TLS_URL_NAME,
                if profile_name == "all-in-one" {
                    WORKER_ALL_IN_ONE_TLS_URL.to_string()
                } else {
                    WORKER_TLS_URL.to_string()
                },
            );
            values.insert(OLLAMA_TLS_URL_NAME, OLLAMA_TLS_URL.to_string());
            values.insert(OTEL_TLS_ENDPOINT_NAME, OTEL_TLS_ENDPOINT.to_string());
        }
        // The CA path follows the HTTP seam switch like the S3 endpoint does:
        // the shipped container path is derived when on, dropped when off, and
        // any other path the operator chose is kept whole. A public HTTPS
        // collector with the switch off must not inherit a private CA path the
        // plaintext stack never wrote.
        let http_ca = pick(HTTP_TLS_CA_NAME);
        let custom_http_ca = http_ca
            .as_deref()
            .filter(|path| *path != DEFAULT_HTTP_TLS_CA);
        if http_tls {
            values.insert(
                HTTP_TLS_CA_NAME,
                custom_http_ca.unwrap_or(DEFAULT_HTTP_TLS_CA).to_string(),
            );
        } else if let Some(custom) = custom_http_ca {
            values.insert(HTTP_TLS_CA_NAME, custom.to_string());
        }
        // The posture follows the switches, so an install that turns a link
        // off does not keep a check that would refuse that link's own plaintext
        // URL. A new install starts with Postgres already refusing `host`
        // connections, Valkey's clients on rediss, S3 clients on the HTTPS
        // terminator and the HTTP seams on https; the clients had a release to
        // migrate, and a hand-set URL is the operator's step.
        if postgres_tls && redis_tls && s3_tls && http_tls {
            values.insert(REQUIRE_TRANSPORT_TLS_NAME, "1".to_string());
        }
        // No entry when a switch is false. `render_env_for` writes a new file
        // and skips every `is_regenerated` name in the carried map, so a line
        // an earlier apply wrote cannot survive; the
        // `turning_the_switch_off_drops_the_client_parameters_and_boot_check_an_earlier_apply_wrote`
        // test asserts that for both derived values.
        Self {
            tls_dir,
            postgres_tls,
            redis_tls,
            s3_tls,
            http_tls,
            values,
        }
    }

    /// Whether a name is regenerated by [`Self::resolve`] on every plan.
    ///
    /// The env file a previous apply wrote carries these, so an upgrade reads
    /// them back as if they were configuration. They are not: the plan derives
    /// them again, and naming them as values this release's catalogue stopped
    /// describing would read as a lost lever.
    #[must_use]
    pub fn is_regenerated(name: &str) -> bool {
        matches!(
            name,
            "MARULA_TLS_DIR"
                | TLS_STATUS_DIR_NAME
                | "MARULA_POSTGRES_SSL"
                | REDIS_SSL_NAME
                | S3_SSL_NAME
                | HTTP_TLS_SWITCH_NAME
                | POSTGRES_TLS_PARAMS_NAME
                | REDIS_TLS_URL_NAME
                | GLITCHTIP_REDIS_TLS_URL_NAME
                | REDIS_PUBLISH_PORT_NAME
                | S3_TLS_URL_NAME
                | CORE_API_TLS_URL_NAME
                | WORKER_TLS_URL_NAME
                | OLLAMA_TLS_URL_NAME
                | OTEL_TLS_ENDPOINT_NAME
                | HTTP_TLS_CA_NAME
                | "REDIS_URL"
                | "S3_ENDPOINT"
                | REQUIRE_TRANSPORT_TLS_NAME
        )
    }
}

/// Parses the two spellings every transport-TLS switch accepts.
fn is_off(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "off" | "0" | "false" | "no"
    )
}

/// The direct Postgres URL the `split` and `demo` presets write, with the app
/// password expanded.
///
/// The preset name is also the compose interpolation value for the LISTEN
/// connection, so a value equal to this one is the shape's own default rather
/// than a URL the operator chose.
fn preset_direct_url(env: &BTreeMap<String, String>) -> Option<String> {
    env.get("MARULA_APP_PASSWORD")
        .map(|password| format!("postgres://marula_app:{password}@postgres:5432/marula"))
}

/// The path the compose env file carries.
///
/// Windows separators become forward slashes because the value is used as a
/// `host:container` bind source, where a backslash is ambiguous with the drive
/// colon. On Unix a backslash is an ordinary filename character and stays one.
fn compose_path(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    }
}

/// Whether a value survives the compose env file unchanged.
///
/// Compose reads an unquoted `KEY=value` as a dotenv value: `$` begins an
/// interpolation, whitespace before `#` begins an inline comment, and both
/// ends are trimmed. Generated secrets are hex and the other values are URLs,
/// so this guards the one operator-supplied path the installer writes.
#[must_use]
pub fn env_value_is_literal(value: &str) -> bool {
    !value.is_empty()
        && value == value.trim()
        && !value.contains('$')
        && !value.contains('#')
        && !value.contains(['\n', '\r'])
}

/// The reason written above a [`ComposeState`] line.
fn compose_state_reason(name: &str) -> &'static str {
    match name {
        "MARULA_TLS_DIR" => {
            "the internal CA and the service leaves. Outside the unpacked release on purpose: an update replaces that directory, and the trust anchor must outlive it."
        }
        TLS_STATUS_DIR_NAME => {
            "the in-container read-only directory holding the redacted certificate status snapshot (status.json) the admin certificate view reads. The host TLS directory with ca.key is never mounted into a workload."
        }
        "MARULA_POSTGRES_SSL" => {
            "makes Postgres serve TLS on 5432 and requires it from every TCP client. Every client in this stack verifies the server against the internal CA when it is on; set it to off to keep the link unencrypted."
        }
        REDIS_SSL_NAME => {
            "makes Valkey serve TLS only on 6380, with plaintext 6379 closed, and switches the stack's clients to rediss:// with the internal CA. Set it to off to keep the cache link unencrypted."
        }
        POSTGRES_TLS_PARAMS_NAME => {
            "appended to each Postgres URL: verify the server's certificate against the internal CA and refuse a plaintext connection. Derived from MARULA_POSTGRES_SSL and the in-container CA path."
        }
        REDIS_TLS_URL_NAME => {
            "the shipped Valkey URL when MARULA_REDIS_SSL is on: TLS on 6380. Derived from the switch; an operator's REDIS_URL wins whole."
        }
        GLITCHTIP_REDIS_TLS_URL_NAME => {
            "the optional observability GlitchTip cache URL when MARULA_REDIS_SSL is on: TLS on 6380, database 1. Derived from the switch; an operator's GLITCHTIP_REDIS_URL wins whole."
        }
        REDIS_PUBLISH_PORT_NAME => {
            "the container port the published 127.0.0.1:16379 host port targets: 6380 when Valkey serves TLS and the compose default 6379 otherwise. Derived from MARULA_REDIS_SSL."
        }
        "REDIS_URL" => {
            "the Valkey URL the services dial. A value other than the shipped plaintext or TLS URL is kept whole and must use rediss:// when transport TLS is required."
        }
        S3_SSL_NAME => {
            "makes the Caddy terminator in front of Garage serve HTTPS on 3900 with the internal CA leaf and switches the stack's S3 clients to https://garage:3900. Garage itself listens in plaintext only on the private proxy network. Set it to off to keep the S3 link unencrypted."
        }
        S3_TLS_URL_NAME => {
            "the shipped S3 endpoint when MARULA_S3_SSL is on: the HTTPS terminator on 3900. Derived from the switch; an operator's S3_ENDPOINT wins whole."
        }
        "S3_ENDPOINT" => {
            "the S3 endpoint the services dial. A value other than the shipped plaintext or TLS URL is kept whole and must use https:// when transport TLS is required."
        }
        HTTP_TLS_SWITCH_NAME => {
            "makes the HTTP terminator serve the internal seams over TLS 1.3 and switches the stack's internal URLs to https with the internal CA. Set it to off to keep a checkout or test stack on plaintext."
        }
        CORE_API_TLS_URL_NAME => {
            "the shipped HTTPS URL for core-api's internal seam (worker loops and the embedded all-in-one worker): https://core-api-tls:8443. Derived from MARULA_HTTP_TLS; an operator's URL wins whole."
        }
        WORKER_TLS_URL_NAME => {
            "the shipped HTTPS URL for the worker's health seam: https://worker-tls:8443 split, https://core-api-tls:8444 in all-in-one. Derived from MARULA_HTTP_TLS; an operator's URL wins whole."
        }
        OLLAMA_TLS_URL_NAME => {
            "the shipped HTTPS URL for Ollama's internal seam: https://ollama-tls:8443. Derived from MARULA_HTTP_TLS; an operator's OLLAMA_BASE_URL wins whole."
        }
        OTEL_TLS_ENDPOINT_NAME => {
            "the shipped HTTPS OTLP/HTTP endpoint for the collector: https://otel-collector-tls:8443. Derived from MARULA_HTTP_TLS; an operator's OTEL_EXPORTER_OTLP_ENDPOINT wins whole."
        }
        HTTP_TLS_CA_NAME => {
            "the CA the internal HTTP clients trust when MARULA_HTTP_TLS is on: the shipped in-container CA path, omitted when the switch is off. An operator's CA path wins whole."
        }
        REQUIRE_TRANSPORT_TLS_NAME => {
            "refuses to start core-api or the worker when one of its Postgres, Valkey, S3 or internal HTTP links would connect without TLS. Derived from the three transport switches and the HTTP seam switch; an install with any link plaintext does not carry it."
        }
        _ => "read by the compose file.",
    }
}

/// The env file the compose target writes, with the descriptor's own words
/// above each line it sets.
///
/// Only what the profile presets, what the operator overrides and what the
/// process refuses to boot without are written. Everything else is the
/// catalogue default, and copying 170 defaults into a file would turn a
/// deployment into a transcript of one release.
#[must_use]
pub fn render_env(
    desc: &DeployDescriptor,
    profile: &Profile,
    selection: &Selection,
    resolved: &BTreeMap<String, String>,
    state: &ComposeState,
) -> String {
    render_env_for(desc, profile, selection, resolved, state, "install --apply")
}

/// The same file, with the verb that wrote it named in the header.
///
/// A reconfigure rewrites the file an install generated, and the header has to
/// say so: a file claiming `marula install --apply` that a reconfigure wrote is
/// a false statement about its own provenance. Everything else is one
/// implementation, so the two verbs cannot produce two dialects of the file.
#[must_use]
pub fn render_env_for(
    desc: &DeployDescriptor,
    profile: &Profile,
    selection: &Selection,
    resolved: &BTreeMap<String, String>,
    state: &ComposeState,
    verb: &str,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# marula {} — generated by `marula {verb}` for profile {}\n",
        desc.core_version, profile.name
    ));
    out.push_str("# Do not edit by hand without reading docs/deploy-descriptor.md:\n");
    out.push_str("# every unset value here is the descriptor's default.\n\n");

    let mut env = effective_env(desc, profile, selection);
    for (name, value) in resolved {
        env.insert(name.clone(), value.clone());
    }
    // One expansion pass, after every value is known: the compose stack reads
    // these values as data and does not expand them, so a `${NAME}` left in the
    // file would reach Postgres as a literal password.
    expand(&mut env);

    // The split and demo shapes write the direct URL themselves, and the LISTEN
    // name is also the value Compose interpolates, so the preset reaches the
    // container whole: the compose default's TLS suffix never runs. Rewrite the
    // preset, and only the preset, to the form the switch asks for. A URL that
    // names another host is the operator's and stays untouched.
    if let Some(direct) = preset_direct_url(&env) {
        for name in ["DATABASE_URL", "MARULA_LISTEN_DATABASE_URL"] {
            if let Some(value) = env.get_mut(name) {
                let base = value
                    .strip_suffix(POSTGRES_TLS_PARAMS)
                    .unwrap_or(value.as_str());
                if base == direct {
                    *value = if state.postgres_tls {
                        format!("{direct}{POSTGRES_TLS_PARAMS}")
                    } else {
                        direct.clone()
                    };
                }
            }
        }
    }

    let mut written: Vec<&str> = Vec::new();
    for (name, value) in &profile.sets {
        let Some(param) = find_param(desc, name) else {
            continue;
        };
        out.push_str(&format!("# {}\n", param.consequence));
        let value = env.get(*name).map_or(*value, String::as_str);
        out.push_str(&format!("{name}={value}\n\n"));
        written.push(name);
    }
    for (name, value) in &selection.overrides {
        // The two compose-state values are written below from `state`, which
        // resolved a relative path against the install directory. Writing the
        // raw override here would leave Compose to resolve it against the
        // compose file instead, and the server would read a different path
        // from the one `tls init` wrote. A regenerated switch or endpoint that
        // `state` omitted (a shipped URL when the switch decides it) is not
        // written back raw either: that would put a plaintext URL back beside
        // the derived TLS one.
        if written.contains(&name.as_str())
            || state.values.contains_key(name.as_str())
            || ComposeState::is_regenerated(name)
        {
            continue;
        }
        if let Some(param) = find_param(desc, name) {
            out.push_str(&format!("# {}\n", param.consequence));
        } else {
            out.push_str("# set by the operator\n");
        }
        out.push_str(&format!("{name}={value}\n\n"));
        written.push(name);
    }
    // The compose contract's own two values, before what the install already
    // held: `state` resolved them against that carried copy, so the line here is
    // the one the start will read and the carried loop has nothing left to say.
    for (name, value) in &state.values {
        if written.contains(name) {
            continue;
        }
        out.push_str(&format!("# {}\n", compose_state_reason(name)));
        out.push_str(&format!("{name}={value}\n\n"));
        written.push(name);
    }
    // What the install already held. Written after the profile's presets so a
    // carried value the operator changed by hand is the value that survives,
    // and named when this build's catalogue no longer describes the lever
    // instead of dropping it.
    for (name, value) in &selection.carried {
        // A name the plan resolves itself keeps its resolved value and its
        // infrastructure comment. Writing the carried copy here would replace a
        // freshly generated password with a blank one and drop the reason the
        // four infrastructure values carry.
        // A derived value is absent on purpose when its switch is off, so the
        // carried copy must not put it back: an install turned plaintext would
        // otherwise keep verifying a server that no longer serves TLS.
        if written.contains(&name.as_str())
            || selection.overrides.contains_key(name)
            || resolved.contains_key(name)
            || ComposeState::is_regenerated(name)
        {
            continue;
        }
        match find_param(desc, name) {
            Some(param) => out.push_str(&format!("# {}\n", param.consequence)),
            None => out.push_str(
                "# kept from the previous install; this build's catalogue does not describe this lever\n",
            ),
        }
        out.push_str(&format!("{name}={value}\n\n"));
        written.push(name);
    }
    for (name, reason, _) in infra_requirements() {
        if written.contains(name) {
            continue;
        }
        let Some(value) = env.get(*name) else {
            continue;
        };
        out.push_str(&format!("# {reason}\n"));
        out.push_str(&format!("{name}={value}\n\n"));
        written.push(name);
    }
    for param in &desc.params {
        if !param.required || written.contains(&param.name) {
            continue;
        }
        let value = env.get(param.name).map_or("", String::as_str);
        out.push_str(&format!("# REQUIRED. {}\n", param.consequence));
        out.push_str(&format!("{}={value}\n\n", param.name));
    }
    out
}

/// Values the compose file requires that the descriptor does not describe as
/// parameters, because they are infrastructure rather than application
/// settings. The table, the effect of changing each one and the reason it is
/// required live in [`crate::deploy::infra_requirements`], beside the rest of
/// the published surface; this re-export keeps the installer's call sites on
/// one import.
pub use crate::deploy::infra_requirements;

/// Third-party images an operator may replace with a mirror.
///
/// The digest stays in `deploy/docker-compose.yml`; the variable names the
/// repository and tag, and the mirror must carry the same digest. A mirror that
/// re-pushes cannot preserve it, so that case is a deliberate edit of the
/// compose file, not a variable.
#[must_use]
pub fn optional_image_vars() -> &'static [(&'static str, &'static str)] {
    &[
        (
            "MARULA_IMAGE_PGVECTOR",
            "Postgres-compatible image shared by Postgres, the pooler auth renderer, the dev posture check and the app-role password one-shot.",
        ),
        ("MARULA_IMAGE_VALKEY", "The Valkey image."),
        ("MARULA_IMAGE_PGBOUNCER", "The PgBouncer image."),
        ("MARULA_IMAGE_GARAGE", "The object-store image."),
        (
            "MARULA_IMAGE_CADDY",
            "The S3 TLS terminator image in front of Garage.",
        ),
        ("MARULA_IMAGE_MAILPIT", "The development mail catcher."),
        ("MARULA_IMAGE_OTEL_COLLECTOR", "The OpenTelemetry collector."),
        ("MARULA_IMAGE_PROMETHEUS", "The Prometheus image."),
        ("MARULA_IMAGE_TEMPO", "The Tempo image."),
        ("MARULA_IMAGE_LOKI", "The Loki image."),
        ("MARULA_IMAGE_GRAFANA", "The Grafana image."),
        ("MARULA_IMAGE_GLITCHTIP", "The error tracker image."),
        ("MARULA_IMAGE_UPTIME_KUMA", "The uptime monitor image."),
        ("MARULA_IMAGE_OLLAMA", "The local embedding runtime, shared by the model pull and the server."),
        ("MARULA_IMAGE_CLAMAV", "The attachment scanner image."),
        ("MARULA_IMAGE_CADDY", "The internal HTTP TLS terminator image."),
    ]
}

/// Whether the descriptor or the compose contract publishes this name.
///
/// A carried value is never refused for being unknown — an upgrade must not
/// drop it — but a name outside this set is named in the plan's notes, because
/// a lever the catalogue stopped describing is the kind of change an operator
/// has to hear about. The mirror variables are an exact list from
/// [`optional_image_vars`], not a `MARULA_IMAGE_` prefix: a name like
/// `MARULA_IMAGE_TOKEN` is a token, and treating it as published would leave it
/// out of the unknown-value masking that protects it.
#[must_use]
pub fn is_published(desc: &DeployDescriptor, name: &str) -> bool {
    desc.params.iter().any(|param| param.name == name)
        || infra_requirements()
            .iter()
            .any(|(infra, _, _)| *infra == name)
        || optional_image_vars()
            .iter()
            .any(|(variable, _)| *variable == name)
        || matches!(
            name,
            "MARULA_DEMO_MODE"
                | "MARULA_APP_DATABASE_URL"
                | "MARULA_WORKER_APP_DATABASE_URL"
                | "MARULA_TLS_DIR"
                | TLS_STATUS_DIR_NAME
                | "MARULA_POSTGRES_SSL"
                | REDIS_SSL_NAME
                | S3_SSL_NAME
                | HTTP_TLS_SWITCH_NAME
                | HTTP_TLS_CA_NAME
                | "MARULA_REDIS_TLS_CA"
                | "MARULA_S3_TLS_CA"
        )
}

/// The closest published lever when an operator's `--set` names something this
/// build does not publish. A name missing the `MARULA_` prefix, or one edit
/// away, is a suggestion; anything less related returns `None` so the refusal
/// does not guess.
#[must_use]
pub fn suggest_lever(desc: &DeployDescriptor, name: &str) -> Option<String> {
    if name == S3_TLS_URL_NAME {
        return Some("S3_ENDPOINT".to_string());
    }
    let mut candidates: Vec<&str> = desc.params.iter().map(|param| param.name).collect();
    candidates.extend(infra_requirements().iter().map(|(name, _, _)| *name));
    candidates.extend(optional_image_vars().iter().map(|(name, _)| *name));
    candidates.extend([
        "MARULA_DEMO_MODE",
        "MARULA_APP_DATABASE_URL",
        "MARULA_WORKER_APP_DATABASE_URL",
        "MARULA_TLS_DIR",
        "MARULA_POSTGRES_SSL",
        REDIS_SSL_NAME,
        "MARULA_REDIS_TLS_CA",
    ]);
    let upper = name.to_ascii_uppercase();
    let normalized = upper.strip_prefix("MARULA_").unwrap_or(&upper);
    if let Some(exact) = candidates
        .iter()
        .find(|candidate| candidate.strip_prefix("MARULA_").unwrap_or(candidate) == normalized)
    {
        return Some((*exact).to_string());
    }
    candidates
        .into_iter()
        .map(|candidate| (levenshtein(&upper, candidate), candidate))
        .filter(|(distance, _)| *distance <= 3)
        .min_by_key(|(distance, candidate)| (*distance, *candidate))
        .map(|(_, candidate)| candidate.to_string())
}

fn levenshtein(left: &str, right: &str) -> usize {
    let right_chars: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right_chars.len()).collect();
    for (left_index, left_char) in left.chars().enumerate() {
        let mut current = vec![left_index + 1; right_chars.len() + 1];
        for (right_index, right_char) in right_chars.iter().enumerate() {
            let cost = usize::from(left_char != *right_char);
            current[right_index + 1] = (previous[right_index + 1] + 1)
                .min(current[right_index] + 1)
                .min(previous[right_index] + cost);
        }
        previous = current;
    }
    previous[right_chars.len()]
}

/// Checks an explicit `--set` value against the descriptor's closed vocabulary.
///
/// A lever with an empty `values` list is free text, and anything is accepted.
/// A carried value is never checked here: an upgrade must not reject a value the
/// install already holds, even when the catalogue no longer describes it.
pub fn check_closed_value(
    desc: &DeployDescriptor,
    name: &str,
    value: &str,
) -> Result<(), PlanError> {
    let Some(param) = desc.params.iter().find(|param| param.name == name) else {
        return Ok(());
    };
    if param.values.is_empty() || value_is_allowed(name, param.values, value) {
        return Ok(());
    }
    Err(PlanError::ValueNotAllowed {
        name: name.to_string(),
        value: value.to_string(),
        allowed: param.values.to_vec(),
    })
}

/// Whether a closed lever accepts a value, following the parser that reads it.
///
/// `EMAIL_TRANSPORT` and `SMTP_TLS_MODE` are the levers whose runtime parsers
/// trim and lowercase before they match (`core_mail::TransportKind::parse` and
/// `core_mail::SmtpTlsMode::parse`), so `SES` selects `ses` and `STARTTLS`
/// selects `starttls`. `MARULA_EMBEDDING_TIER` goes through
/// `EmbeddingTier::parse`, the same case-insensitive parser the fit calculation
/// and the boot path use, so `MINIMAL` is the tier the process selects. Every
/// other closed lever compares exactly, because its parser does.
#[must_use]
pub fn value_is_allowed(name: &str, allowed: &[&str], value: &str) -> bool {
    match name {
        "EMAIL_TRANSPORT" | "SMTP_TLS_MODE" => {
            let value = value.trim();
            allowed
                .iter()
                .any(|choice| choice.eq_ignore_ascii_case(value))
        }
        "MARULA_EMBEDDING_TIER" => core_domain::embedding::EmbeddingTier::parse(value)
            .is_some_and(|tier| allowed.contains(&tier.as_str())),
        _ => allowed.contains(&value),
    }
}

/// Checks an explicit `--set` value against the descriptor's kind.
///
/// The closed vocabulary is checked first ([`check_closed_value`]); this is the
/// other half, for the levers whose value is free text but whose process parses
/// one shape. A carried value is never checked: an upgrade must not reject a
/// value the install already holds. A value that is not the kind is refused
/// before the plan exists, so nothing is written and no container step pays for
/// a value the file could not use.
///
/// - Integer levers parse as a whole number. One whose name marks a TCP port is
///   bounded `1..=65535`, which is the range Compose accepts for a published
///   port; the descriptor decides which levers those are
///   ([`crate::deploy::Param::is_tcp_port`]), not a second list here.
/// - Boolean levers take the two spellings the product writes: `1`/`0` and
///   `true`/`false`, case-insensitive.
/// - URL levers parse as a URL. A value that still carries a `${…}` template is
///   left alone: it is expanded after every override is known, and the expanded
///   value is what the service reads.
/// - String and secret levers are free text.
pub fn check_value_kind(desc: &DeployDescriptor, name: &str, value: &str) -> Result<(), PlanError> {
    let Some(param) = desc.params.iter().find(|param| param.name == name) else {
        return Ok(());
    };
    let value = value.trim();
    let not_of_kind = |expected: &'static str| PlanError::ValueNotOfKind {
        name: name.to_string(),
        expected,
    };
    match param.kind {
        ParamKind::Integer => {
            let parsed: i64 = value.parse().map_err(|_| not_of_kind("a whole number"))?;
            if param.is_tcp_port() && !(1..=65535).contains(&parsed) {
                return Err(not_of_kind("a TCP port between 1 and 65535"));
            }
        }
        ParamKind::Boolean => {
            if !matches!(
                value.to_ascii_lowercase().as_str(),
                "1" | "0" | "true" | "false"
            ) {
                return Err(not_of_kind("1, 0, true or false"));
            }
        }
        ParamKind::Url => {
            if !value.contains("${") {
                url::Url::parse(value).map_err(|_| {
                    not_of_kind("a URL with a scheme, as in https://marula.example")
                })?;
            }
        }
        ParamKind::String | ParamKind::Secret => {}
    }
    Ok(())
}

/// Whether a shape's Compose overlay replaces this URL override instead of
/// reading it.
///
/// The base file passes `MARULA_APP_DATABASE_URL` into the API's `DATABASE_URL`
/// and `MARULA_WORKER_APP_DATABASE_URL` into the worker's, so both are real
/// levers on the split shape. The all-in-one overlay writes the API's
/// `DATABASE_URL` itself (and runs the worker loops inside the API), and the
/// demo overlay writes both services' URLs, so on those shapes the override sits
/// in `marula.env` while the container keeps dialling the bundled Postgres.
/// Writing one would report a change the running stack never reads.
#[must_use]
pub fn overlay_ignores_url(profile: &str, name: &str) -> bool {
    match name {
        "MARULA_APP_DATABASE_URL" => profile == "all-in-one" || profile == DEMO_PROFILE,
        "MARULA_WORKER_APP_DATABASE_URL" => profile == DEMO_PROFILE,
        _ => false,
    }
}

/// Refuses an override the selected shape's overlay does not read.
pub fn check_overlay_reads_url(profile: &str, name: &str) -> Result<(), PlanError> {
    if overlay_ignores_url(profile, name) {
        return Err(PlanError::OverlayIgnoresUrl {
            profile: profile.to_string(),
            name: name.to_string(),
        });
    }
    Ok(())
}

/// The levers a shape's Compose overlay hard-codes in a service environment.
///
/// A value in `marula.env` only reaches a container when the Compose file names
/// it there. These names are written as literals by the shape's overlay, so an
/// override would sit in the file while the service kept the overlay's value.
#[must_use]
pub fn overlay_pinned(profile: &str) -> &'static [&'static str] {
    match profile {
        "all-in-one" => &[
            // The small-install cadence block.
            "EMAIL_POLL_SECS",
            "QUEUE_IDLE_MS",
            "EVAL_INTERVAL_SECS",
            "TIME_AUDIT_POLL_SECS",
            "DELIVERY_POLL_SECS",
            "USAGE_REFRESH_SECS",
            "DIGEST_POLL_SECS",
            "RETENTION_SWEEP_SECS",
            // The overlay builds these from the two passwords it is given.
            "DATABASE_URL",
            "MARULA_LISTEN_DATABASE_URL",
            "MARULA_WORKER_DATABASE_URL",
        ],
        DEMO_PROFILE => &[
            "CORS_ORIGIN",
            "MARULA_EMBEDDING_TIER",
            "DATABASE_URL",
            "MARULA_LISTEN_DATABASE_URL",
        ],
        _ => &[],
    }
}

/// Whether a name is tuned by a shape rather than by the operator.
///
/// A deliberate shape change rebuilds these from the new profile. Carrying
/// `MARULA_ALL_IN_ONE=1` into a split plan starts the merged services and the
/// single-box cadence together, which is neither shape.
#[must_use]
pub fn is_shape_preset(desc: &DeployDescriptor, name: &str) -> bool {
    name == "MARULA_DEMO_MODE"
        || desc
            .profiles
            .iter()
            .any(|profile| profile.sets.contains_key(name))
}

/// Values an existing env file keeps, and what the plan has to say about them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Carried {
    pub values: BTreeMap<String, String>,
    /// Shape-tuned names rebuilt from the new profile because the shape changed.
    pub dropped: Vec<String>,
    /// Names kept that this build's catalogue does not describe.
    pub unknown: Vec<String>,
    /// A pooled split install carried no cache setting from the release
    /// whose built-in default was 0. `MARULA_DB_STATEMENT_CACHE=0` was added
    /// to `values` so the new unpooled 64 default cannot reach a pooler.
    pub pooler_cache_defaulted: bool,
}

/// Chooses what an existing install keeps.
#[must_use]
pub fn carry_existing(
    desc: &DeployDescriptor,
    selected: &Profile,
    installed: Option<&str>,
    overrides: &BTreeMap<String, String>,
    existing: &BTreeMap<String, String>,
) -> Carried {
    let shape_changes = installed.is_some_and(|name| name != selected.name);
    let mut carried = Carried::default();
    for (name, value) in existing {
        if overrides.contains_key(name) {
            continue;
        }
        // A preset that splices a value this run changes has to be rebuilt from
        // the new value, but only when the value on disk is that preset's own
        // expansion. A hand-set URL that happens to share the name is the
        // operator's, and dropping it would rewrite a host they chose.
        if let Some(template) = selected.sets.get(name.as_str()) {
            if references_any(template, overrides)
                && existing.get(name) == Some(&expand_with(template, existing))
            {
                continue;
            }
        }
        if shape_changes && is_shape_preset(desc, name) {
            carried.dropped.push(name.clone());
            continue;
        }
        if !is_published(desc, name) && !ComposeState::is_regenerated(name) {
            carried.unknown.push(name.clone());
        }
        // A hand-set URL is not a preset, so the preset rule above cannot
        // rebuild it. Replace the old password inside it, or a rotation leaves
        // the connection string pointing at the previous password.
        carried
            .values
            .insert(name.clone(), rebased(existing, overrides, value));
    }
    // Before the unpooled default moved to 64, a hand-managed split install
    // behind the bundled transaction pooler could rely on the implicit 0 and
    // carry the two URL overrides without a cache line. Keep that install
    // pooler-safe when an update or reconfigure rewrites the env file. An
    // explicit cache value (existing or --set) always wins.
    if selected.name == "split"
        && !overrides.contains_key("MARULA_DB_STATEMENT_CACHE")
        && !existing.contains_key("MARULA_DB_STATEMENT_CACHE")
    {
        let mut expanded = existing.clone();
        expand(&mut expanded);
        if crate::install::compose::env_dials_bundled_pooler(&expanded) {
            carried
                .values
                .insert("MARULA_DB_STATEMENT_CACHE".to_string(), "0".to_string());
            carried.pooler_cache_defaulted = true;
        }
        drop(expanded);
    }
    carried
}

/// A carried URL with the password of the role it connects as substituted.
///
/// Only that role's password. A URL whose password happens to equal another
/// secret (`JWT_SECRET`, say) must not take that secret's new value: the
/// database would reject the connection. A value that is not a URL, or whose
/// user is not one of the two shipped roles, is left unchanged.
fn rebased(
    existing: &BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
    value: &str,
) -> String {
    let Some(role_password) = url_user(value)
        .and_then(percent_decode)
        .and_then(|user| match user.as_str() {
            "marula_app" => Some("MARULA_APP_PASSWORD"),
            "marula" => Some("POSTGRES_PASSWORD"),
            _ => None,
        })
    else {
        return value.to_string();
    };
    let (Some(old), Some(new)) = (existing.get(role_password), overrides.get(role_password)) else {
        return value.to_string();
    };
    if old.is_empty() || old == new {
        return value.to_string();
    }
    rebase_url_password(value, old, new).unwrap_or_else(|| value.to_string())
}

/// Replaces a URL's password component, and nothing else.
///
/// A hand-set `MARULA_APP_DATABASE_URL` carries the expanded password as a
/// literal. Replacing the string everywhere would rewrite a host, a username or
/// a path that happens to equal the old password. Only the bytes between the
/// userinfo's `:` and its `@` are the password, and they are percent-decoded for
/// the comparison so `p%40ss` matches `p@ss`, then the new password is encoded.
///
/// `None` means the value is not a URL with that password, so it is left alone.
fn rebase_url_password(value: &str, old: &str, new: &str) -> Option<String> {
    let (start, end) = url_password_bounds(value)?;
    if percent_decode(&value[start..end]).as_deref() != Some(old) {
        return None;
    }
    Some(format!(
        "{}{}{}",
        &value[..start],
        percent_encode_password(new),
        &value[end..]
    ))
}

/// The byte range of a URL's password component, when it has one.
fn url_password_bounds(value: &str) -> Option<(usize, usize)> {
    let scheme_end = value.find("://")? + 3;
    let authority_end = value[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(value.len(), |offset| scheme_end + offset);
    let authority = &value[scheme_end..authority_end];
    let at = authority.rfind('@')?;
    let userinfo = &authority[..at];
    let colon = userinfo.rfind(':')?;
    let start = scheme_end + colon + 1;
    Some((start, scheme_end + userinfo.len()))
}

/// The user a URL connects as, when it names one.
fn url_user(value: &str) -> Option<&str> {
    let scheme_end = value.find("://")? + 3;
    let authority_end = value[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(value.len(), |offset| scheme_end + offset);
    let authority = &value[scheme_end..authority_end];
    let at = authority.rfind('@')?;
    let userinfo = &authority[..at];
    Some(userinfo.rsplit_once(':').map_or(userinfo, |(user, _)| user))
}

/// Decodes `%XX` escapes in a URL component, byte by byte.
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Encodes a password for the userinfo of a URL.
///
/// Keeps the unreserved characters and the sub-delimiters a password may carry,
/// and escapes everything that would end the userinfo or the authority.
fn percent_encode_password(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let character = byte as char;
        if character.is_ascii_alphanumeric()
            || matches!(
                character,
                '-' | '.'
                    | '_'
                    | '~'
                    | '!'
                    | '$'
                    | '&'
                    | '\''
                    | '('
                    | ')'
                    | '*'
                    | '+'
                    | ','
                    | ';'
                    | '='
            )
        {
            out.push(character);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Whether an update's overrides change the owner password a data volume
/// already holds.
///
/// Postgres applies `POSTGRES_PASSWORD` once, when it initialises the volume,
/// and never again. A changed value reaches the owner clients but not the
/// database, so the migrate step fails authentication after the stack starts.
#[must_use]
pub fn owner_password_change(
    overrides: &BTreeMap<String, String>,
    existing: &BTreeMap<String, String>,
) -> bool {
    secret_changed("POSTGRES_PASSWORD", overrides, existing)
}

/// Whether an override changes a named secret the install already holds.
///
/// A blank existing value is not a rotation: an install whose env never carried
/// the value has nothing to contradict. A blank new value is a change, and the
/// callers refuse it.
#[must_use]
pub fn secret_changed(
    name: &str,
    overrides: &BTreeMap<String, String>,
    existing: &BTreeMap<String, String>,
) -> bool {
    overrides
        .get(name)
        .zip(existing.get(name))
        .is_some_and(|(new, old)| !old.trim().is_empty() && new.trim() != old.trim())
}

/// Whether a template contains a `${NAME}` reference to one of `names`.
fn references_any(template: &str, names: &BTreeMap<String, String>) -> bool {
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return false;
        };
        if names.contains_key(&after[..end]) {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

/// The compose project the shipped file declares.
///
/// `name:` in `deploy/docker-compose.yml` namespaces every container and volume
/// the stack creates, so the installer has to know it to recognise a volume an
/// earlier install left behind. A test reads that file and fails when the two
/// drift, because a copied constant is exactly the kind of thing that drifts.
pub const COMPOSE_PROJECT: &str = "marula";

/// The volume Postgres keeps its data in, under the project's namespace.
#[must_use]
pub fn postgres_volume() -> String {
    postgres_volume_for(COMPOSE_PROJECT)
}

/// The same volume under another Compose project.
///
/// Compose namespaces a volume by project, so a record that names a project
/// other than the shipped one has its data under that project's prefix. Repair
/// derives the volume from `install.json` rather than the constant, so the
/// volume it protects is the one the install actually wrote.
#[must_use]
pub fn postgres_volume_for(project: &str) -> String {
    format!("{project}_pgdata")
}

/// Whether a plan should refuse because it would generate an owner password the
/// existing volume cannot know.
///
/// Two conditions, and both matter: a volume with no generated password is an
/// ordinary re-apply, which is how an update and a repair work.
#[must_use]
pub fn volume_conflicts(generates_password: bool, volume_present: bool) -> bool {
    generates_password && volume_present
}

/// What Docker says about a volume: a fact, a confirmed absence, or silence.
///
/// [`volume_present`] collapses the third case into `false`, which is right for
/// an install that only refuses when it can see a volume. A verb that *promises*
/// a change did not happen needs the third case: a probe that could not answer is
/// not evidence that the volume is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeState {
    Present,
    Absent,
    /// Docker did not answer, so nothing can be said either way.
    Unknown,
}

/// Whether Docker reports this volume, distinguishing silence from absence.
///
/// The volume is inspected directly rather than behind a separate `docker info`:
/// one command answers both questions, and its own words are the only evidence
/// of absence. A probe that fails for any other reason — a daemon that is down,
/// a socket this process may not open — is [`VolumeState::Unknown`], because
/// treating it as `Absent` is how a new owner password gets written over a
/// volume that exists.
#[must_use]
pub fn volume_state(name: &str) -> VolumeState {
    let output = std::process::Command::new("docker")
        .args(["volume", "inspect", name])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output();
    match output {
        Ok(output) => classify_volume_inspect(
            output.status.success(),
            &String::from_utf8_lossy(&output.stderr),
        ),
        Err(_) => VolumeState::Unknown,
    }
}

/// Reads one `docker volume inspect` result.
///
/// Docker's CLI names a missing volume with "no such volume" on stderr. Every
/// other failure is silence about whether the volume exists, never a claim that
/// it does not.
fn classify_volume_inspect(success: bool, stderr: &str) -> VolumeState {
    if success {
        VolumeState::Present
    } else if stderr.to_lowercase().contains("no such volume") {
        VolumeState::Absent
    } else {
        VolumeState::Unknown
    }
}

/// Whether docker reports this volume.
///
/// A probe that cannot answer — no docker on the path, a daemon that is down —
/// is not evidence of a volume, so it answers `false` and the install proceeds.
/// The alternative is refusing every install on a host whose docker socket is
/// slow to answer, which is a worse failure than the one this check exists for.
/// A verb that must not confuse silence with absence reads [`volume_state`].
#[must_use]
pub fn volume_present(name: &str) -> bool {
    volume_state(name) == VolumeState::Present
}

/// Every required value, with a generated default for any the caller did not
/// supply.
///
/// A value already in `existing` is kept: re-running `--apply` must not rotate a
/// signing key (which signs everyone out) or a database password (which the
/// running volume no longer matches).
#[must_use]
pub fn resolve_required(
    desc: &DeployDescriptor,
    selection: &Selection,
    existing: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut resolved = BTreeMap::new();
    let names = desc
        .params
        .iter()
        .filter(|param| param.required)
        .map(|param| param.name)
        .chain(infra_requirements().iter().map(|(name, _, _)| *name));
    for name in names {
        if let Some(from_operator) = selection.overrides.get(name) {
            resolved.insert(name.to_string(), from_operator.clone());
            continue;
        }
        if let Some(kept) = existing.get(name).filter(|value| !value.trim().is_empty()) {
            resolved.insert(name.to_string(), kept.clone());
            continue;
        }
        resolved.insert(name.to_string(), generate_secret());
    }
    resolved
}

/// A 32-byte secret, hex. Hex on purpose: every one of these values is
/// interpolated into a URL or a DSN somewhere, and hex needs no escaping.
#[must_use]
pub fn generate_secret() -> String {
    let bytes: [u8; 32] = rand::random();
    hex::encode(bytes)
}

/// Resolves `${NAME}` references against the map, once, so the written file
/// carries values rather than templates.
pub fn expand(env: &mut BTreeMap<String, String>) {
    let snapshot = env.clone();
    for value in env.values_mut() {
        *value = expand_with(value, &snapshot);
    }
}

fn expand_with(template: &str, values: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        let (before, after) = rest.split_at(start);
        out.push_str(before);
        let Some(end) = after.find('}') else {
            out.push_str(after);
            rest = "";
            break;
        };
        let name = &after[2..end];
        match values.get(name) {
            Some(replacement) => out.push_str(replacement),
            // An unknown reference stays as written: better a visible
            // template than a silently empty value in a URL.
            None => out.push_str(&after[..=end]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn find_param<'a>(desc: &'a DeployDescriptor, name: &str) -> Option<&'a Param> {
    desc.params.iter().find(|param| param.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy;

    fn facts(cores: u16, ram_mb: Option<u32>, disk_gb: Option<u32>) -> HostFacts {
        HostFacts {
            cores,
            ram_mb,
            free_disk_gb: disk_gb,
            docker: Some("27.0.0".to_string()),
            gpu: None,
        }
    }

    fn profile(name: &str) -> Profile {
        deploy::descriptor()
            .profiles
            .into_iter()
            .find(|profile| profile.name == name)
            .expect("a shipped profile")
    }

    fn state() -> ComposeState {
        ComposeState::resolve(
            "split",
            Path::new("/tmp"),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
    }

    #[test]
    fn a_relative_tls_override_is_written_as_the_resolved_path() {
        let desc = deploy::descriptor();
        let mut selection = Selection::new("split", "/tmp");
        selection
            .set("MARULA_TLS_DIR=certs")
            .expect("a relative path");
        let resolved = resolve_required(&desc, &selection, &BTreeMap::new());
        let state = ComposeState::resolve(
            "split",
            Path::new("/tmp"),
            &selection.overrides,
            &selection.carried,
        );

        let text = render_env(&desc, &profile("split"), &selection, &resolved, &state);
        let line = text
            .lines()
            .find(|line| line.starts_with("MARULA_TLS_DIR="))
            .expect("the tls dir line");
        let written = line.trim_start_matches("MARULA_TLS_DIR=");
        assert!(
            Path::new(written).is_absolute(),
            "the file carries the path tls init used, not the raw override: {written}"
        );
    }

    #[test]
    fn a_custom_tls_status_dir_override_is_preserved_in_state_and_env() {
        let desc = deploy::descriptor();
        let mut selection = Selection::new("split", "/tmp");
        selection
            .set("MARULA_TLS_STATUS_DIR=/etc/marula/custom-status")
            .expect("a custom status dir");
        let resolved = resolve_required(&desc, &selection, &BTreeMap::new());
        let state = ComposeState::resolve(
            "split",
            Path::new("/tmp"),
            &selection.overrides,
            &selection.carried,
        );
        assert_eq!(
            state
                .values
                .get("MARULA_TLS_STATUS_DIR")
                .map(String::as_str),
            Some("/etc/marula/custom-status")
        );
        let text = render_env(&desc, &profile("split"), &selection, &resolved, &state);
        assert!(
            text.contains("MARULA_TLS_STATUS_DIR=/etc/marula/custom-status\n"),
            "{text}"
        );
    }

    #[test]
    fn a_relative_tls_dir_resolves_against_the_install() {
        let dir = std::env::temp_dir().join(format!("marula-state-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut overrides = BTreeMap::new();
        overrides.insert("MARULA_TLS_DIR".to_string(), "certs".to_string());

        let state = ComposeState::resolve("split", &dir, &overrides, &BTreeMap::new());
        assert!(state.tls_dir.is_absolute(), "{:?}", state.tls_dir);
        assert!(state.tls_dir.ends_with("certs"), "{:?}", state.tls_dir);
        assert!(
            state
                .values
                .get("MARULA_TLS_DIR")
                .is_some_and(|value| Path::new(value).is_absolute()),
            "the env line is absolute too: {:?}",
            state.values
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_env_file_carries_the_profiles_presets_and_the_required_blanks() {
        let desc = deploy::descriptor();
        let selection = Selection::new("all-in-one", "/tmp");
        let text = render_env(
            &desc,
            &profile("all-in-one"),
            &selection,
            &resolve_required(&desc, &selection, &BTreeMap::new()),
            &state(),
        );

        assert!(text.contains("MARULA_ALL_IN_ONE=1"));
        // Read the sentence from the descriptor instead of repeating it here: a
        // copy edit should not turn into a test failure, and a test that pins
        // prose it also ships cannot tell the two apart.
        let consequence = desc
            .params
            .iter()
            .find(|param| param.name == "MARULA_ALL_IN_ONE")
            .map(|param| param.consequence)
            .expect("the all-in-one lever publishes a consequence");
        assert!(
            text.contains(consequence),
            "the profile's preset carries the descriptor's consequence: {text}"
        );
        for required in [
            "JWT_SECRET=",
            "MARULA_SECRET_KEY=",
            "MARULA_INTERNAL_TOKEN=",
        ] {
            assert!(
                text.contains(required),
                "{required} is missing from the env file"
            );
        }
        assert!(
            text.contains("# REQUIRED."),
            "a required value is marked as such, not silently blank"
        );
    }

    #[test]
    fn an_override_wins_over_the_profile_preset() {
        let desc = deploy::descriptor();
        let mut selection = Selection::new("all-in-one", "/tmp");
        selection.set("QUEUE_IDLE_MS=250").expect("parsed");
        let env = effective_env(&desc, &profile("all-in-one"), &selection);
        assert_eq!(env.get("QUEUE_IDLE_MS").map(String::as_str), Some("250"));
        // A preset the operator did not touch keeps the profile's value.
        assert_eq!(env.get("MARULA_ALL_IN_ONE").map(String::as_str), Some("1"));
        // A lever nobody sets keeps the catalogue default.
        assert_eq!(
            env.get("MARULA_DB_POOL_MAX").map(String::as_str),
            Some("20")
        );
    }

    #[test]
    fn a_host_that_publishes_no_memory_cannot_prove_it_fits() {
        let needs = missing_for(&profile("all-in-one"), &facts(8, None, Some(100)));
        assert!(
            needs.iter().any(|need| need.contains("no reading")),
            "unknown memory is a refusal, not a pass: {needs:?}"
        );
    }

    #[test]
    fn a_profile_below_its_floors_is_never_recommended() {
        let rec = recommend(&deploy::descriptor(), &facts(1, Some(256), Some(2)));
        assert_eq!(rec.profile, None);
        assert!(
            !rec.embedding_fits,
            "a one-core box does not host the local model"
        );
        let shortfall = rec.shortfall.expect("the next shape's shortfall");
        assert!(shortfall.needs.len() >= 2, "{shortfall:?}");
    }

    #[test]
    fn required_values_are_generated_once_and_a_replan_keeps_them() {
        let desc = deploy::descriptor();
        let selection = Selection::new("all-in-one", "/tmp");

        let first = resolve_required(&desc, &selection, &BTreeMap::new());
        assert_eq!(
            first.len(),
            8,
            "four parameters and four infrastructure values"
        );
        for (name, value) in &first {
            assert_eq!(value.len(), 64, "{name} is not 32 bytes of hex");
        }

        // A second plan against the same directory must reuse them: rotating a
        // signing key signs everyone out, and rotating a database password
        // leaves the running volume unable to authenticate.
        let second = resolve_required(&desc, &selection, &first);
        assert_eq!(first, second, "a re-plan must not rotate any value");

        // An override still wins over both.
        let mut overridden = Selection::new("all-in-one", "/tmp");
        overridden
            .set("JWT_SECRET=operator-chosen")
            .expect("parsed");
        let third = resolve_required(&desc, &overridden, &first);
        assert_eq!(
            third.get("JWT_SECRET").map(String::as_str),
            Some("operator-chosen")
        );
    }

    #[test]
    fn a_url_delimiter_in_a_password_is_refused() {
        let mut selection = Selection::new("split", "/tmp");
        let refused = selection
            .set("POSTGRES_PASSWORD=p#q")
            .expect_err("a delimiter would truncate the URL's authority");
        assert!(matches!(refused, PlanError::PasswordNotUrlSafe { .. }));

        // The value volume-conflict guidance sends operators to pass.
        let mut legacy = Selection::new("split", "/tmp");
        legacy
            .set("POSTGRES_PASSWORD=marula")
            .expect("the legacy value is url-safe");
    }

    #[test]
    fn a_template_in_a_preset_is_expanded_before_it_reaches_the_file() {
        let desc = deploy::descriptor();
        let selection = Selection::new("split", "/tmp");
        let resolved = resolve_required(&desc, &selection, &BTreeMap::new());
        let text = render_env(&desc, &profile("split"), &selection, &resolved, &state());

        assert!(
            !text.contains("${"),
            "the compose file does not expand env-file values, so no template may survive: {text}"
        );
        let app_password = resolved.get("MARULA_APP_PASSWORD").expect("generated");
        assert!(
            text.contains(&format!(
                "postgres://marula_app:{app_password}@postgres:5432/marula"
            )),
            "the profile's URL carries the generated password"
        );
        for (name, reason, _) in infra_requirements() {
            assert!(text.contains(name), "{name} is missing");
            assert!(text.contains(reason), "the reason for {name} is missing");
        }
    }

    #[test]
    fn a_dry_run_masks_every_secret_it_would_write() {
        let desc = deploy::descriptor();
        let selection = Selection::new("all-in-one", "/tmp");
        let resolved = resolve_required(&desc, &selection, &BTreeMap::new());
        let plan = Plan {
            target: "compose",
            profile: "all-in-one".to_string(),
            facts: facts(8, Some(16384), Some(100)),
            steps: vec![Step {
                kind: StepKind::WriteFile {
                    path: "/tmp/marula.env".into(),
                    contents: render_env(
                        &desc,
                        &profile("all-in-one"),
                        &selection,
                        &resolved,
                        &state(),
                    ),
                },
                reason: "the environment".to_string(),
                source: "profiles.all-in-one.sets".to_string(),
            }],
            manual: Vec::new(),
            notes: Vec::new(),
            secret_names: resolved.keys().cloned().collect(),
            dropped: Vec::new(),
        };
        let rendered = plan.render();
        for value in resolved.values() {
            assert!(
                !rendered.contains(value),
                "a dry run printed a generated secret"
            );
        }
        assert!(rendered.contains("JWT_SECRET=****"), "{rendered}");
        assert!(rendered.contains("POSTGRES_PASSWORD=****"), "{rendered}");
    }

    #[test]
    fn a_small_box_is_not_offered_a_profile_its_stack_cannot_carry() {
        // The floors describe the stack, not the model: a 2-core box is below
        // both shipped shapes even with cloud embeddings, and the honest answer
        // is to say so (the shortfall names what it needs). The cloud path
        // belongs to the model, and the caller names it separately.
        let rec = recommend(&deploy::descriptor(), &facts(2, Some(4096), Some(30)));
        assert_eq!(rec.profile, None);
        assert!(rec.shortfall.is_some());
    }

    /// The volume is namespaced by the compose project, so the constant and the
    /// shipped compose file have to agree. A copy that drifts would make the
    /// check look at a volume no stack uses, and pass while the install fails.
    #[test]
    fn the_project_name_matches_the_shipped_compose_file() {
        let compose = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/docker-compose.yml"
        ))
        .expect("the base compose file is part of the release");
        let declared = compose
            .lines()
            .find_map(|line| line.strip_prefix("name:"))
            .map(str::trim)
            .expect("the base compose file declares a project name");
        assert_eq!(declared, COMPOSE_PROJECT);
        assert_eq!(postgres_volume(), "marula_pgdata");
    }

    /// Only a plan that would *write* a new password conflicts. Re-applying over
    /// an existing env, or an update, keeps the value the volume already has.
    #[test]
    fn only_a_generated_password_conflicts_with_an_existing_volume() {
        assert!(volume_conflicts(true, true));
        assert!(!volume_conflicts(true, false));
        assert!(!volume_conflicts(false, true));
        assert!(!volume_conflicts(false, false));
    }

    /// Silence is not an absence: only Docker's own "no such volume" may be
    /// read as the volume not existing. A daemon that is down, or a socket this
    /// process cannot open, leaves the question unanswered.
    #[test]
    fn the_volume_probe_distinguishes_absence_from_silence() {
        assert_eq!(
            classify_volume_inspect(true, ""),
            VolumeState::Present,
            "a successful inspect is the volume"
        );
        assert_eq!(
            classify_volume_inspect(
                false,
                "Error response from daemon: get marula_pgdata: no such volume"
            ),
            VolumeState::Absent,
            "Docker's own words are the only evidence of absence"
        );
        assert_eq!(
            classify_volume_inspect(false, "Cannot connect to the Docker daemon"),
            VolumeState::Unknown,
            "a daemon that did not answer is not an absence"
        );
        assert_eq!(
            classify_volume_inspect(false, ""),
            VolumeState::Unknown,
            "an empty failure says nothing either way"
        );
    }

    #[test]
    fn an_explicit_value_outside_the_closed_set_is_refused() {
        let desc = deploy::descriptor();
        check_closed_value(&desc, "OBJECT_STORE", "s3").expect("a published choice");
        check_closed_value(&desc, "PUBLIC_BASE_URL", "https://anything.example")
            .expect("free text accepts any value");
        let error = check_closed_value(&desc, "OBJECT_STORE", "bogus")
            .expect_err("an unpublished choice is refused");
        assert!(
            matches!(error, PlanError::ValueNotAllowed { .. }),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("OBJECT_STORE"), "{message}");
        assert!(message.contains("local"), "{message}");
        assert!(message.contains("s3"), "{message}");
        assert!(
            !message.contains("bogus"),
            "the refused value is not echoed: {message}"
        );
        // The worker trims and lowercases the transport before it matches, so
        // the check follows that parser rather than rejecting a spelling it
        // accepts.
        check_closed_value(&desc, "EMAIL_TRANSPORT", "SES").expect("the runtime lowercases it");
        check_closed_value(&desc, "EMAIL_TRANSPORT", " ses ").expect("and trims it");
        check_closed_value(&desc, "EMAIL_TRANSPORT", "bogus")
            .expect_err("an unknown transport is still refused");
        // Another closed lever keeps its exact comparison.
        check_closed_value(&desc, "OBJECT_STORE", "S3")
            .expect_err("the store's parser is case-sensitive");
    }

    #[test]
    fn the_embedding_tier_accepts_the_spellings_its_parser_accepts() {
        let desc = deploy::descriptor();
        // The fit calculation and the boot path both call `EmbeddingTier::parse`,
        // which trims and compares case-insensitively.
        for value in ["minimal", "MINIMAL", " Minimal ", "advanced"] {
            check_closed_value(&desc, "MARULA_EMBEDDING_TIER", value)
                .unwrap_or_else(|error| panic!("{value:?} is a tier the parser accepts: {error}"));
        }
        check_closed_value(&desc, "MARULA_EMBEDDING_TIER", "bogus")
            .expect_err("an unknown tier is still refused");
        // The tier is normalised; a lever whose parser compares exactly keeps
        // rejecting another case.
        check_closed_value(&desc, "OBJECT_STORE", "S3")
            .expect_err("the store's parser is case-sensitive");
    }

    #[test]
    fn a_typed_lever_refuses_a_value_its_process_cannot_parse() {
        let desc = deploy::descriptor();
        // Integer levers.
        check_value_kind(&desc, "MARULA_HTTP_PORT", "8090").expect("a port");
        for value in ["notaport", "80.5", ""] {
            let error =
                check_value_kind(&desc, "MARULA_HTTP_PORT", value).expect_err("not a whole number");
            assert!(
                matches!(error, PlanError::ValueNotOfKind { .. }),
                "{error:?}"
            );
            assert!(error.to_string().contains("MARULA_HTTP_PORT"), "{error}");
            assert!(error.to_string().contains("whole number"), "{error}");
        }
        // A port outside the range Compose accepts is refused with the bound.
        for value in ["0", "65536", "-1"] {
            let error =
                check_value_kind(&desc, "MARULA_HTTP_PORT", value).expect_err("not a TCP port");
            assert!(
                matches!(error, PlanError::ValueNotOfKind { .. }),
                "{error:?}"
            );
            assert!(error.to_string().contains("1 and 65535"), "{error}");
        }
        check_value_kind(&desc, "MARULA_HTTP_PORT", "65535").expect("the top of the range");
        check_value_kind(&desc, "SMTP_PORT", "1").expect("the bottom of the range");
        // An integer lever that is not a port keeps the unbounded number check.
        check_value_kind(&desc, "MARULA_DB_POOL_MAX", "0").expect("zero is a number");
        check_value_kind(&desc, "MARULA_DB_POOL_MAX", "lots").expect_err("not a number");
        // Boolean, URL and free-text kinds.
        for value in ["1", "0", "true", "FALSE"] {
            check_value_kind(&desc, "RUN_MIGRATIONS", value).expect("a boolean spelling");
        }
        check_value_kind(&desc, "RUN_MIGRATIONS", "yes")
            .expect_err("not a spelling the product writes");
        check_value_kind(&desc, "PUBLIC_BASE_URL", "https://marula.example").expect("a URL");
        check_value_kind(&desc, "PUBLIC_BASE_URL", "marula.example").expect_err("no scheme");
        check_value_kind(
            &desc,
            "DATABASE_URL",
            "postgres://marula_app:${MARULA_APP_PASSWORD}@postgres:5432/marula",
        )
        .expect("a template is expanded after every override is known");
        // Secret and string levers stay free text.
        check_value_kind(&desc, "JWT_SECRET", "not-a-hex-key").expect("secret");
        check_value_kind(&desc, "CORS_ORIGIN", "not a url either").expect("string");
    }

    #[test]
    fn the_port_levers_are_the_descriptor_entries_whose_name_says_so() {
        let ports: Vec<&str> = deploy::descriptor()
            .params
            .iter()
            .filter(|param| param.is_tcp_port())
            .map(|param| param.name)
            .collect();
        assert!(ports.contains(&"MARULA_HTTP_PORT"), "{ports:?}");
        assert!(ports.contains(&"MARULA_WEB_PORT"), "{ports:?}");
        assert!(ports.contains(&"SMTP_PORT"), "{ports:?}");
        assert!(
            !ports.contains(&"MARULA_DB_POOL_MAX"),
            "a pool ceiling is an integer but not a TCP port: {ports:?}"
        );
    }

    #[test]
    fn an_overlay_that_replaces_a_url_does_not_read_its_override() {
        // The split overlay passes the base file's URL levers through.
        for name in ["MARULA_APP_DATABASE_URL", "MARULA_WORKER_APP_DATABASE_URL"] {
            check_overlay_reads_url("split", name)
                .unwrap_or_else(|error| panic!("split reads {name}: {error}"));
        }
        // All-in-one writes the API's DATABASE_URL itself and runs the worker
        // loops inside it, so the app URL never reaches a container.
        check_overlay_reads_url("all-in-one", "MARULA_APP_DATABASE_URL")
            .expect_err("all-in-one replaces the API URL");
        // The demo overlay writes the worker's URL too.
        check_overlay_reads_url("demo", "MARULA_APP_DATABASE_URL")
            .expect_err("demo replaces the API URL");
        check_overlay_reads_url("demo", "MARULA_WORKER_APP_DATABASE_URL")
            .expect_err("demo replaces the worker URL");
        // Every other lever is not a URL override.
        check_overlay_reads_url("demo", "MARULA_HTTP_PORT").expect("not a URL override");
    }

    #[test]
    fn a_same_shape_plan_carries_every_value_the_env_holds() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("PUBLIC_BASE_URL", "https://marula.example"),
            ("MARULA_EMBEDDING_PROVIDER", "openai"),
            ("FUTURE_LEVER", "on"),
        ]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &BTreeMap::new(),
            &existing
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
        );

        assert_eq!(carried.values.len(), 3);
        assert_eq!(
            carried.values.get("PUBLIC_BASE_URL").map(String::as_str),
            Some("https://marula.example")
        );
        assert!(carried.dropped.is_empty());
        assert_eq!(carried.unknown, vec!["FUTURE_LEVER".to_string()]);
    }

    #[test]
    fn an_explicit_override_wins_over_the_existing_value() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([(
            "PUBLIC_BASE_URL".to_string(),
            "https://old.example".to_string(),
        )]);
        let overrides = BTreeMap::from([(
            "PUBLIC_BASE_URL".to_string(),
            "https://new.example".to_string(),
        )]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &overrides,
            &existing,
        );
        assert!(carried.values.is_empty());
    }

    #[test]
    fn a_shape_change_rebuilds_the_old_shapes_tuned_values() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("MARULA_ALL_IN_ONE".to_string(), "1".to_string()),
            ("QUEUE_IDLE_MS".to_string(), "60000".to_string()),
            (
                "PUBLIC_BASE_URL".to_string(),
                "https://marula.example".to_string(),
            ),
        ]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("all-in-one"),
            &BTreeMap::new(),
            &existing,
        );

        // A shape change drops the old shape's presets and keeps the operator's
        // own value. Dropping `QUEUE_IDLE_MS` is the point: 60 s is tuned for one
        // box, and carrying it into split hides the worker's retry window.
        assert!(!carried.values.contains_key("MARULA_ALL_IN_ONE"));
        assert!(!carried.values.contains_key("QUEUE_IDLE_MS"));
        assert_eq!(
            carried.values.get("PUBLIC_BASE_URL").map(String::as_str),
            Some("https://marula.example")
        );
        assert_eq!(
            carried.dropped,
            vec!["MARULA_ALL_IN_ONE".to_string(), "QUEUE_IDLE_MS".to_string()]
        );
    }

    #[test]
    fn a_rotation_rebuilds_a_preset_that_references_the_changed_value() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("MARULA_APP_PASSWORD".to_string(), "old".to_string()),
            (
                "DATABASE_URL".to_string(),
                "postgres://marula_app:old@postgres:5432/marula".to_string(),
            ),
        ]);
        let overrides = BTreeMap::from([("MARULA_APP_PASSWORD".to_string(), "new".to_string())]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &overrides,
            &existing,
        );

        // The preset is rebuilt with the new password; carrying the expanded URL
        // would leave the old one in the connection string.
        assert!(!carried.values.contains_key("DATABASE_URL"));
        assert!(!carried.values.contains_key("MARULA_APP_PASSWORD"));
    }

    #[test]
    fn a_hand_set_url_is_rebased_when_the_password_rotates() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("MARULA_APP_PASSWORD".to_string(), "oldpassword".to_string()),
            (
                "MARULA_APP_DATABASE_URL".to_string(),
                "postgres://marula_app:oldpassword@pgbouncer:6432/marula".to_string(),
            ),
        ]);
        let overrides =
            BTreeMap::from([("MARULA_APP_PASSWORD".to_string(), "newpassword".to_string())]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &overrides,
            &existing,
        );

        // The URL is not a preset, so it is carried — with the new password, or
        // the services keep dialing the pooler with the old one.
        assert_eq!(
            carried
                .values
                .get("MARULA_APP_DATABASE_URL")
                .map(String::as_str),
            Some("postgres://marula_app:newpassword@pgbouncer:6432/marula")
        );
    }

    #[test]
    fn a_rebase_rewrites_only_the_password_component() {
        // A host or user equal to the old password must survive: replacing the
        // string everywhere would rewrite the host and break the pooled-URL
        // check.
        let rewritten = rebase_url_password(
            "postgres://marula_app:oldpw@oldpw:6432/marula?sslmode=disable",
            "oldpw",
            "newpw",
        )
        .expect("the URL carries the old password");
        assert_eq!(
            rewritten,
            "postgres://marula_app:newpw@oldpw:6432/marula?sslmode=disable"
        );

        // A short password is still a password; the URL component is unambiguous
        // where a whole-string replace was not.
        assert_eq!(
            rebase_url_password("postgres://u:ab@h/db", "ab", "cd").as_deref(),
            Some("postgres://u:cd@h/db")
        );
        // A value that is not a URL is left alone rather than rewritten.
        assert!(rebase_url_password("TOKEN=oldpw", "oldpw", "newpw").is_none());
    }

    #[test]
    fn an_image_name_is_published_only_from_the_mirror_list() {
        let desc = deploy::descriptor();
        assert!(
            is_published(&desc, "MARULA_IMAGE_PGVECTOR"),
            "the mirror list publishes this image variable"
        );
        assert!(
            !is_published(&desc, "MARULA_IMAGE_TOKEN"),
            "an unknown MARULA_IMAGE_* name is not an image reference and must stay maskable"
        );
        assert!(
            is_published(&desc, "MARULA_APP_DATABASE_URL"),
            "the application URL is a lever the plan understands"
        );
        assert!(
            !is_published(&desc, S3_TLS_URL_NAME),
            "the derived S3 TLS URL is not an operator --set lever"
        );
        assert_eq!(
            suggest_lever(&desc, S3_TLS_URL_NAME),
            Some("S3_ENDPOINT".to_string()),
            "a rejected S3 TLS URL redirects to the endpoint lever"
        );
    }

    #[test]
    fn a_hand_set_url_survives_a_rotation_and_is_rebased() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("MARULA_APP_PASSWORD".to_string(), "oldpassword".to_string()),
            (
                "MARULA_LISTEN_DATABASE_URL".to_string(),
                "postgres://marula_app:oldpassword@db.internal:6432/marula".to_string(),
            ),
        ]);
        let overrides =
            BTreeMap::from([("MARULA_APP_PASSWORD".to_string(), "newpassword".to_string())]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &overrides,
            &existing,
        );

        // The preset expands to the shipped host; this value names another one,
        // so it is the operator's and must not be replaced with the preset.
        assert_eq!(
            carried
                .values
                .get("MARULA_LISTEN_DATABASE_URL")
                .map(String::as_str),
            Some("postgres://marula_app:newpassword@db.internal:6432/marula")
        );
    }

    #[test]
    fn a_percent_encoded_role_name_still_selects_the_password() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("MARULA_APP_PASSWORD".to_string(), "oldpassword".to_string()),
            (
                "MARULA_LISTEN_DATABASE_URL".to_string(),
                "postgres://marula%5Fapp:oldpassword@db.internal:5432/marula".to_string(),
            ),
        ]);
        let overrides =
            BTreeMap::from([("MARULA_APP_PASSWORD".to_string(), "newpassword".to_string())]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &overrides,
            &existing,
        );

        // SQLx decodes the username, so `marula%5Fapp` is the app role. The
        // password must be rebased or the listener keeps retrying with the old
        // one.
        assert_eq!(
            carried
                .values
                .get("MARULA_LISTEN_DATABASE_URL")
                .map(String::as_str),
            Some("postgres://marula%5Fapp:newpassword@db.internal:5432/marula")
        );
    }

    #[test]
    fn another_secrets_new_value_is_not_a_database_password() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            ("MARULA_APP_PASSWORD".to_string(), "oldpassword".to_string()),
            ("JWT_SECRET".to_string(), "oldjwt".to_string()),
            (
                "MARULA_LISTEN_DATABASE_URL".to_string(),
                "postgres://marula_app:oldjwt@db.internal:5432/marula".to_string(),
            ),
        ]);
        let overrides = BTreeMap::from([("JWT_SECRET".to_string(), "newjwt".to_string())]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &overrides,
            &existing,
        );

        // The URL's password happens to equal the old JWT, but the role it
        // connects as is `marula_app`. Rewriting it with the JWT's new value
        // would break the LISTEN connection.
        assert_eq!(
            carried
                .values
                .get("MARULA_LISTEN_DATABASE_URL")
                .map(String::as_str),
            Some("postgres://marula_app:oldjwt@db.internal:5432/marula")
        );
    }

    #[test]
    fn a_listen_url_password_absent_from_every_secret_line_is_masked() {
        let contents = "MARULA_LISTEN_DATABASE_URL=postgres://marula_app:listensecret@db.internal:5432/marula\n";
        let values = secret_values(&[], contents);
        assert!(
            values.iter().any(|value| value == "listensecret"),
            "the LISTEN URL's own password is a secret: {values:?}"
        );

        let plan = Plan {
            target: "compose",
            profile: "split".to_string(),
            facts: facts(8, Some(16384), Some(100)),
            steps: vec![Step {
                kind: StepKind::WriteFile {
                    path: "/tmp/marula.env".into(),
                    contents: contents.to_string(),
                },
                reason: "the environment".to_string(),
                source: "profiles.split.sets".to_string(),
            }],
            manual: Vec::new(),
            notes: Vec::new(),
            secret_names: Vec::new(),
            dropped: Vec::new(),
        };
        let redacted = plan.redact(contents);
        assert!(
            !redacted.contains("listensecret"),
            "the dry run hides a LISTEN URL password even when no secret line carries it: {redacted}"
        );
    }

    #[test]
    fn a_percent_encoded_password_is_compared_decoded_and_encoded_on_write() {
        // `p@ss` in a URL is `p%40ss`. Comparing the encoded text with the raw
        // password would leave the old password in place after a rotation.
        let rewritten = rebase_url_password("postgres://u:p%40ss@h/db", "p@ss", "n@w")
            .expect("the encoded password matches the old one");
        assert_eq!(rewritten, "postgres://u:n%40w@h/db");
    }

    #[test]
    fn a_url_password_shorter_than_the_mask_floor_is_still_a_secret() {
        let values = secret_values(&[], "MARULA_APP_DATABASE_URL=postgres://u:ab@h/db\n");
        assert!(values.iter().any(|value| value == "ab"), "{values:?}");
    }

    #[test]
    fn a_changed_owner_password_is_recognised() {
        let existing = BTreeMap::from([("POSTGRES_PASSWORD".to_string(), "old".to_string())]);
        let changed = BTreeMap::from([("POSTGRES_PASSWORD".to_string(), "new".to_string())]);
        let same = BTreeMap::from([("POSTGRES_PASSWORD".to_string(), "old".to_string())]);
        assert!(owner_password_change(&changed, &existing));
        assert!(!owner_password_change(&same, &existing));
        assert!(!owner_password_change(&BTreeMap::new(), &existing));
    }

    #[test]
    fn a_carried_blank_secret_keeps_the_resolved_value_and_its_reason() {
        let desc = deploy::descriptor();
        let mut selection = Selection::new("split", "/tmp");
        selection
            .carried
            .insert("POSTGRES_PASSWORD".to_string(), String::new());
        let resolved = resolve_required(&desc, &selection, &BTreeMap::new());
        let text = render_env(&desc, &profile("split"), &selection, &resolved, &state());

        let value = text
            .lines()
            .find_map(|line| line.strip_prefix("POSTGRES_PASSWORD="))
            .expect("the owner password line");
        assert_eq!(value.len(), 64, "the generated value survives: {text}");
        assert!(
            text.contains("the owner role's password"),
            "the infrastructure reason survives: {text}"
        );
    }

    #[test]
    fn a_pooled_split_install_without_a_cache_line_keeps_the_pooler_safe_zero() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([
            (
                "MARULA_APP_DATABASE_URL".to_string(),
                "postgres://marula_app:secret@pgbouncer:6432/marula".to_string(),
            ),
            (
                "MARULA_WORKER_APP_DATABASE_URL".to_string(),
                "postgres://marula:secret@pgbouncer:6432/marula".to_string(),
            ),
        ]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &BTreeMap::new(),
            &existing,
        );
        assert_eq!(
            carried
                .values
                .get("MARULA_DB_STATEMENT_CACHE")
                .map(String::as_str),
            Some("0")
        );
        assert!(carried.pooler_cache_defaulted);

        let explicit = existing
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(std::iter::once((
                "MARULA_DB_STATEMENT_CACHE".to_string(),
                "64".to_string(),
            )))
            .collect::<BTreeMap<_, _>>();
        let kept = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &BTreeMap::new(),
            &explicit,
        );
        assert_eq!(
            kept.values
                .get("MARULA_DB_STATEMENT_CACHE")
                .map(String::as_str),
            Some("64")
        );
        assert!(!kept.pooler_cache_defaulted);

        let unpooled = BTreeMap::from([(
            "MARULA_APP_DATABASE_URL".to_string(),
            "postgres://marula_app:secret@postgres:5432/marula".to_string(),
        )]);
        let direct = carry_existing(
            &desc,
            &profile("split"),
            Some("split"),
            &BTreeMap::new(),
            &unpooled,
        );
        assert!(!direct.values.contains_key("MARULA_DB_STATEMENT_CACHE"));
        assert!(!direct.pooler_cache_defaulted);
    }

    #[test]
    fn a_demo_marker_is_never_carried_into_another_shape() {
        let desc = deploy::descriptor();
        let existing = BTreeMap::from([("MARULA_DEMO_MODE".to_string(), "1".to_string())]);
        let carried = carry_existing(
            &desc,
            &profile("split"),
            Some("demo"),
            &BTreeMap::new(),
            &existing,
        );
        assert!(carried.values.is_empty());
        assert_eq!(carried.dropped, vec!["MARULA_DEMO_MODE".to_string()]);
    }

    /// A mirror variable that the compose file names but the plan does not
    /// publish is a value the installer would refuse. Keep the two lists one
    /// list: the compose file is the source, and this test is the join.
    #[test]
    fn every_mirror_variable_in_the_compose_files_is_published() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for file in [
            "deploy/docker-compose.yml",
            "deploy/docker-compose.demo.yml",
        ] {
            let path = root.join(file);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            for line in text.lines() {
                let line = line.trim_start();
                if !line.starts_with("image:") {
                    continue;
                }
                let Some(start) = line.find("${MARULA_IMAGE_") else {
                    continue;
                };
                let name = line[start + 2..]
                    .split(":-")
                    .next()
                    .expect("a variable name");
                assert!(
                    optional_image_vars()
                        .iter()
                        .any(|(variable, _)| *variable == name),
                    "{file} names {name}, which optional_image_vars does not publish"
                );
            }
        }
    }

    #[test]
    fn an_unknown_lever_suggests_the_closest_published_name() {
        let descriptor = crate::deploy::descriptor();
        assert_eq!(
            suggest_lever(&descriptor, "HTTP_PORT"),
            Some("MARULA_HTTP_PORT".to_string()),
            "a name missing the MARULA_ prefix is suggested"
        );
        assert_eq!(
            suggest_lever(&descriptor, "MARULA_HTTP_PROT"),
            Some("MARULA_HTTP_PORT".to_string()),
            "one edit away is suggested"
        );
        assert_eq!(
            suggest_lever(&descriptor, "NOT_A_REAL_LEVER_ANYWHERE"),
            None
        );
        let error = PlanError::UnknownLever {
            name: "HTTP_PORT".to_string(),
            suggestion: suggest_lever(&descriptor, "HTTP_PORT"),
        }
        .to_string();
        assert_eq!(
            error,
            "unknown lever HTTP_PORT — did you mean MARULA_HTTP_PORT?"
        );
    }
}
