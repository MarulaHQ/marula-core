//! Environment-driven configuration. Defaults suit `docker compose up`.
//!
//! Stage-2 auth hardening additions: the at-rest secret-encryption key,
//! MFA pending-token TTL, and WebAuthn relying-party identity. The
//! encryption keyring is the active `MARULA_SECRET_KEY` plus optional
//! previous keys in `MARULA_SECRET_KEY_PREVIOUS` for rotation reads;
//! `crypto` wraps a fresh per-object data key under the active key.

/// AES-256 key material for encrypting provider secrets at rest.
///
/// The active key seals every new object. Previous keys exist only so a
/// rotation can keep reading ciphertexts that are still wrapped by the old
/// master key; the CLI rewrap pass migrates those objects off the previous
/// key before it is removed from the environment.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey {
    active: [u8; 32],
    previous: Vec<[u8; 32]>,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretKey")
            .field("active", &"<redacted>")
            .field(
                "previous",
                &format_args!("<{} redacted>", self.previous.len()),
            )
            .finish()
    }
}

impl SecretKey {
    /// A keyring with one active key and no previous keys.
    #[must_use]
    pub const fn new(active: [u8; 32]) -> Self {
        Self {
            active,
            previous: Vec::new(),
        }
    }

    /// A keyring with an active key and fallback keys for rotation reads.
    #[must_use]
    pub fn with_previous(active: [u8; 32], previous: Vec<[u8; 32]>) -> Self {
        Self { active, previous }
    }

    /// The key used for every new seal.
    #[must_use]
    pub fn active_key(&self) -> &[u8; 32] {
        &self.active
    }

    /// The active key followed by every previous key, in read order.
    pub fn key_candidates(&self) -> impl Iterator<Item = &[u8; 32]> {
        std::iter::once(&self.active).chain(self.previous.iter())
    }

    /// The previous keys in configured order.
    #[must_use]
    pub fn previous_keys(&self) -> &[[u8; 32]] {
        &self.previous
    }

    /// Parses the explicit active key and the optional comma-separated
    /// previous-key list. Used by the operator rewrap command so it applies
    /// the same validation as boot.
    pub fn from_hex(active_hex: &str, previous_hex: Option<&str>) -> Result<Self, String> {
        let active = decode_secret_key(active_hex, "MARULA_SECRET_KEY")?;
        let previous = parse_previous_secret_keys(previous_hex)?;
        Ok(Self::with_previous(active, previous))
    }
}

fn decode_secret_key(hex_key: &str, var: &str) -> Result<[u8; 32], String> {
    if !is_64_hex(hex_key) {
        return Err(format!("{var} must be exactly 64 hex characters"));
    }
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(hex_key, &mut bytes)
        .map_err(|_| format!("{var} is not valid hex (64 hex chars expected)"))?;
    Ok(bytes)
}

/// `MARULA_SECRET_KEY_PREVIOUS` is a comma-separated list of 64-hex keys
/// accepted for reads during a rotation. Unset or blank means no previous
/// key. A present value with any malformed entry refuses boot.
fn parse_previous_secret_keys(raw: Option<&str>) -> Result<Vec<[u8; 32]>, String> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    for entry in raw.split(',') {
        let token = entry.trim();
        if token.is_empty() {
            return Err(
                "MARULA_SECRET_KEY_PREVIOUS contains an empty entry (expected comma-separated 64 hex characters)"
                    .into(),
            );
        }
        keys.push(decode_secret_key(token, "MARULA_SECRET_KEY_PREVIOUS")?);
    }
    Ok(keys)
}

/// Who owns this deployment's transport certificate issuer. `Local` means the
/// deployment owns the core-tls CA on the host and the API accepts lifecycle
/// action requests for host execution; `External` means a management plane or
/// KMS owns issuance, so the lifecycle seam is read-only and refuses requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsIssuerMode {
    Local,
    External,
}

impl TlsIssuerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::External => "external",
        }
    }

    /// Parses `MARULA_TLS_ISSUER`. Unset defaults to `local` when a status
    /// snapshot file is configured and `external` otherwise.
    fn parse(raw: Option<&str>, has_status_file: bool) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some("local") => Ok(Self::Local),
            Some("external" | "kms" | "acm" | "issuer") => Ok(Self::External),
            Some(other) => Err(format!(
                "MARULA_TLS_ISSUER must be local or external (got {other:?})"
            )),
            None if has_status_file => Ok(Self::Local),
            None => Ok(Self::External),
        }
    }
}

/// Asymmetric access-token signing material (Wave 34 lane 6, threat-model
/// §A4 upgrade path). When present, every token this process issues is
/// signed with EdDSA (Ed25519) and stamped with `kid`; verification
/// prefers EdDSA and keeps accepting HS256 while `jwt_secret` is deployed
/// (rolling-migration posture — see `auth::jwt`).
#[derive(Clone)]
pub struct JwtSigningKey {
    /// PKCS#8 PEM of the Ed25519 private key (never logged).
    pub private_pem: String,
    /// PUBLIC key PEM for verification (SPKI).
    pub public_pem: String,
    /// `kid` stamped on every token header this process issues.
    pub kid: String,
}

impl std::fmt::Debug for JwtSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtSigningKey")
            .field("kid", &self.kid)
            .field("private_pem", &"<redacted>")
            .field("public_pem", &"<redacted>")
            .finish()
    }
}

use core_mail::{SmtpCredentials, SmtpTlsConfig, SmtpTlsMode, TransportCredentials, TransportKind};

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    /// Direct Postgres URL for the process's ONE `LISTEN` connection (Wave 52
    /// lane P9). Env `MARULA_LISTEN_DATABASE_URL`; unset ⇒ `database_url`.
    ///
    /// A `LISTEN` is session state, and a transaction pooler returns the
    /// server connection to its pool after every transaction, so a listener
    /// pointed at the pooler subscribes on a connection nobody keeps. Live
    /// delivery would fail silently: no error, no notifications. Set this to
    /// a direct URL whenever `DATABASE_URL` names a pooler
    /// (`docs/reference/connection-pooling.md`).
    pub listen_database_url: Option<String>,
    /// Postgres URL for the reporting pool (`MARULA_REPORTING_DATABASE_URL`).
    /// Unset reuses `database_url` (the primary). When set, reports run
    /// against this replica on the app role under RLS; the replica is read
    /// only and replication lag is visible in aggregates
    /// (`docs/reference/connection-pooling.md`). Issue #322.
    pub reporting_database_url: Option<String>,
    pub redis_url: String,
    pub bind_addr: String,
    pub jwt_secret: String,
    /// Asymmetric signing upgrade (threat-model §A4, Wave 34 lane 6):
    /// `MARULA_JWT_EDDSA_PRIVATE_KEY` (inline PEM) or
    /// `MARULA_JWT_EDDSA_PRIVATE_KEY_FILE` (path) turns on EdDSA
    /// signing; `MARULA_JWT_EDDSA_PUBLIC_KEY` / `..._FILE` supplies the
    /// verification key (required with the private key); `MARULA_JWT_KID`
    /// names the key (default `m1`). Both PEMs are parsed at boot — a
    /// malformed key refuses to boot. Unset ⇒ HS256 on `jwt_secret`,
    /// exactly as before.
    pub jwt_signing: Option<JwtSigningKey>,
    /// Access token TTL in seconds (default 15 min).
    pub access_ttl_secs: i64,
    /// Refresh token TTL in seconds (default 30 days).
    pub refresh_ttl_secs: i64,
    pub cors_origin: Option<String>,
    /// Key for AES-256-GCM at-rest encryption of integration secrets
    /// (OIDC client secrets, TOTP secrets). Env `MARULA_SECRET_KEY`
    /// (64 hex chars). Falls back to a value derived from `jwt_secret`
    /// for dev only — loudly logged; rotate to a real key before prod.
    pub secret_key: SecretKey,
    /// TTL of the short-lived `mfa_pending` JWT bridging password
    /// success and second-factor completion (default 5 minutes).
    pub mfa_pending_ttl_secs: i64,
    /// WebAuthn relying-party id (effective domain of the browser origin).
    pub webauthn_rp_id: String,
    /// WebAuthn relying-party origin — must match the browser origin exactly.
    pub webauthn_rp_origin: String,
    /// Public base URL of this API, used to build OIDC redirect URIs.
    pub public_base_url: String,
    /// Web app base URL — SSO callback lands the browser here.
    pub web_base_url: String,
    /// HMAC shared secret for the inbound email webhook. Unset ⇒ the
    /// webhook endpoint is DISABLED (the documented none mode — never an
    /// open relay into ticketing).
    pub email_inbound_hmac_secret: Option<String>,
    /// Shared secret the worker must present on internal send-pipeline
    /// endpoints (`X-Internal-Token`). Unset or blank ⇒ those endpoints answer
    /// `404`, and a profile that serves the seam refuses boot instead — see
    /// [`Config::validate_machine_seam`].
    pub email_internal_token: Option<String>,
    /// Whether this process SERVES the worker machine seam (`/api/internal/*`).
    ///
    /// The env-driven profiles do, so their token is required. core-api is the
    /// only database writer, and the worker posts every effect it computes to
    /// this surface; without a token those calls answer `404` while the
    /// deployment looks healthy, mail stays queued and no nudge or escalation
    /// ever lands. [`Config::validate_machine_seam`] therefore refuses boot.
    ///
    /// The desktop local profile (`from_local`) does not serve it: it is the
    /// double-clickable demo, it turns every integration off and runs no worker
    /// loop to call the seam. It is exempt rather than forced to carry a secret
    /// nothing presents.
    pub serves_machine_seam: bool,
    /// Outbound transport selection (none | smtp | postmark).
    pub email_transport: TransportKind,
    /// Malware scanner selection (none | clamd TCP).
    pub email_scan_clamd_addr: Option<String>,
    /// From-identity for Marula-generated outbound mail.
    pub email_from_address: String,
    pub email_from_name: Option<String>,
    /// Bearer token guarding the machine endpoints the worker calls for SLA
    /// verdicts, automation and workflow effects, webhook fan-out and dedupe
    /// runs (`Authorization: Bearer …`, §4.1 single-writer). The second half
    /// of the same seam `email_internal_token` guards: unset or blank ⇒ those
    /// endpoints answer `404` while the deployment looks healthy, so a profile
    /// that serves the seam refuses boot instead — see
    /// [`Config::validate_machine_seam`].
    pub internal_token: Option<String>,
    /// Object store selection for attachments (the private build tracker 2.14).
    pub object_store: core_store::StoreChoice,
    /// Per-file upload cap in bytes (default 25 MB; env can lower it).
    pub max_upload_bytes: i64,
    /// Migration connector (the private build tracker D3): per-principal request budget per
    /// minute on the /api/migration surface. Env
    /// `MARULA_MIGRATION_RATE_LIMIT_PER_MIN` (default 600).
    pub migration_rate_limit_per_min: u32,
    /// Dispatch connector (the private build tracker Phase 3, Wave 9 lane 9): per-principal
    /// request budget per minute on the /api/dispatch-connector surface.
    /// Env `MARULA_DISPATCH_RATE_LIMIT_PER_MIN` (default 600).
    pub dispatch_rate_limit_per_min: u32,
    /// Scheduling links (Wave 11 lane 4): per-token request budget per
    /// minute on the UNAUTHENTICATED public booking surface. Env
    /// `MARULA_SCHEDULING_LINKS_RATE_LIMIT_PER_MIN` (default 60; 0
    /// disables limiting).
    pub scheduling_links_rate_limit_per_min: u32,
    /// Native secrets vault (ADR 0006, Wave 16 lane 9 straggler sweep):
    /// per-ORG write-admission budget per fixed 60-second window across
    /// every secret-record/folder/grant mutation on `/api/secrets/*` and
    /// the chunked bulk-ingestion path. This is the noisy-neighbor floor:
    /// a runaway bulk importer consumes its own org's budget only.
    /// Env `MARULA_VAULT_WRITE_BUDGET_PER_MIN` (default 600; 0
    /// disables limiting). Per-process counters — one API instance, one
    /// budget (the same posture as the migration dispatch budgets).
    pub vault_write_budget_per_min: u32,
    /// Plugin/skill artifact signing keys (B1, Wave 16 lane 9 → Wave 19
    /// lane 2 rotation full semantics, ADR 0009): the operator's trusted
    /// ed25519 PUBLIC keys (64 hex chars each) as a TRUST SET. Env
    /// `MARULA_PLUGIN_SIGNING_KEYS` (comma-separated `key_id=hex`
    /// entries) joins the legacy single-key `MARULA_PLUGIN_SIGNING_KEY`
    /// (merged as an implicit derived key-id). When the trust set is
    /// non-empty, every registry/GitHub distribution artifact is
    /// cryptographically signature-verified against it (typed refusals:
    /// `distribution_signature_invalid`, `distribution_signature_key_unknown`);
    /// an EMPTY trust set degrades to structural verification only (dev
    /// posture — loudly logged at boot). The DB registry
    /// (`plugin_signing_keys`) overrides this static set at request time.
    /// Env `MARULA_PLUGIN_SIGNING_KEYS`, `MARULA_PLUGIN_SIGNING_KEY`.
    pub plugin_signing_key: Option<String>,
    /// Wave 19 lane 2 (ADR 0009 rotation full semantics): ADDITIONAL
    /// trusted keys in the rotation trust set, comma-separated
    /// `key_id=public_key_hex` entries (key_id optional — `=…` entries
    /// derive the default first-16-hex id). Merged with the legacy
    /// `plugin_signing_key` into the static bootstrap trust set; the DB
    /// registry wins at request time. Env `MARULA_PLUGIN_SIGNING_KEYS`.
    pub plugin_signing_keys: Option<String>,
    /// Chunked bulk-secret ingestion (A2, Wave 16 lane 9): the rows/second
    /// pacing ceiling between per-row commits on the
    /// `POST /api/secrets/records/bulk` worker path. Env
    /// `MARULA_VAULT_BULK_ROWS_PER_SEC` (default 50).
    pub vault_bulk_rows_per_sec: u32,
    /// Dev-tools gate (the private build tracker DX2): when `MARULA_DEV_TOOLS=1` the
    /// `/api/dev/*` router mounts; otherwise those routes DO NOT EXIST (no
    /// registration at all, not a 403). Unset in production — never
    /// default-on.
    ///
    /// The desktop local profile ([`Config::from_local`]) derives this from the
    /// build profile instead of setting it: a release build mounts no dev
    /// route and seeds no demo account (ADR 0005, amendment 2026-10-25), while
    /// `cargo run`, `cargo test` and the debug profile keep the whole local
    /// test app. See [`Config::local_dev_tools`].
    pub dev_tools: bool,
    /// The resolved snapshot file the certificate lifecycle view reads.
    /// Env `MARULA_TLS_STATUS_FILE` names the file directly, otherwise
    /// `MARULA_TLS_STATUS_DIR` resolves to `<dir>/status.json`. Neither falls
    /// back to `MARULA_TLS_DIR`: the API must never open the raw TLS directory
    /// (which holds `ca.key` and leaf private keys). `None` makes the read
    /// surface report `not_configured` and refuses action requests.
    pub tls_status_file: Option<std::path::PathBuf>,
    /// Whether this deployment owns the transport certificate issuer
    /// (`MARULA_TLS_ISSUER=local|external`). Local accepts host-action requests
    /// (recorded, idempotent and audited; the host runs them). External/KMS
    /// keeps the seam read-only and refuses requests with a clear
    /// issuer-not-owned conflict so the management plane keeps key custody.
    pub tls_issuer_mode: TlsIssuerMode,
    /// Routing provider selection (Wave 32 lane 7, ADR 0014): operator
    /// infrastructure config, env-parsed like the email transport because
    /// credentials are operator secrets — never org settings.
    /// `ROUTING_PROVIDER` = `none` (default; built-in heuristic) | `osrm`
    /// | `ors` | `mapbox` | `contract`.
    pub routing: RoutingChoice,
    /// Trusted-proxy posture for real-client-IP resolution (Wave 47 lane
    /// A10): which direct peers may speak for another address, which
    /// peers are Cloudflare edges, and how much authority
    /// `CF-Connecting-IP` carries. Env:
    /// * `TRUSTED_PROXIES` — comma-separated CIDRs. UNSET ⇒ the narrow
    ///   default set (loopback + RFC1918 + IPv6 ULA), which keeps same-host
    ///   and in-VPC proxies working; an explicit list REPLACES it, which is
    ///   what an edge deployment does.
    /// * `CF_CONNECTING_IP` — `auto` (default: believe the header only
    ///   from a trusted Cloudflare range) | `true` (believe it from any
    ///   trusted peer) | `false` (ignore it).
    /// * `CF_IP_RANGES` — comma-separated CIDRs that EXTEND the versioned
    ///   Cloudflare range constant in `crate::client_ip` (Cloudflare
    ///   publishes new ranges between releases).
    ///
    /// Malformed entries are dropped loudly at boot and never fail it.
    /// See [`crate::client_ip`] for the resolution algorithm.
    pub trusted_proxies: crate::client_ip::TrustedProxies,
    /// Concurrent argon2id hashes this process will run (Wave 56 lane
    /// `p56-auth-bounds`). Env `MARULA_AUTH_HASH_MAX_CONCURRENCY`, default
    /// `0` = auto, resolved at boot to
    /// [`crate::auth::hash_gate::default_slots`] (cores ×
    /// [`crate::auth::hash_gate::DEFAULT_SLOTS_PER_CORE`], floor 2).
    ///
    /// This is the bound on unauthenticated password work: login and
    /// register take a slot before hashing and release it after, and a
    /// caller that cannot get one inside
    /// [`Self::auth_hash_queue_wait`] gets a 503 with `Retry-After`. Raise it
    /// only if the host has the memory (each in-flight slot is ~19 MiB of
    /// scratch) — a value that outruns the cores does not add throughput, it
    /// only widens the tail. See [`crate::auth::hash_gate`].
    pub auth_hash_max_concurrency: usize,
    /// How long a password request waits for a hash slot before the 503
    /// (Wave 56 lane `p56-auth-bounds`). Env
    /// `MARULA_AUTH_HASH_QUEUE_WAIT_MS`, default
    /// [`crate::auth::hash_gate::DEFAULT_QUEUE_WAIT_MS`] (250). Roughly one
    /// argon2 verify: a caller that has already waited longer than a hash is
    /// better served by retrying than by queueing further.
    pub auth_hash_queue_wait_ms: u64,
    /// App-pool ceiling (Wave 49 lane R1). Env `MARULA_DB_POOL_MAX`
    /// (default 20). A present-but-invalid value refuses boot; see
    /// [`parse_pool_max`].
    pub db_pool_max: u32,
    /// Reporting-pool ceiling (Wave 49 lane R1, resized by Wave 52 lane P9).
    /// Env `MARULA_REPORTING_POOL_MAX` (default
    /// [`crate::state::DEFAULT_REPORTING_POOL_MAX`]). The reporting pool runs
    /// the app role under RLS, a different privilege profile from the app
    /// pool, so it carries its own ceiling.
    pub reporting_pool_max: u32,
    /// sqlx's per-connection prepared-statement cache capacity. Env
    /// `MARULA_DB_STATEMENT_CACHE`; default
    /// [`core_db::DEFAULT_STATEMENT_CACHE_CAPACITY`] (64), the bounded cache
    /// for an unpooled single-node install. A deployment behind a
    /// transaction pooler sets 0 explicitly. Applies to the app pool, the
    /// reporting pool, and the worker's pools.
    pub statement_cache_capacity: u32,
    /// All-in-one hosting (Wave 49 lane R4): env `MARULA_ALL_IN_ONE=1` runs
    /// the worker loops inside THIS process, so a demo/tiny install needs
    /// one container instead of two. Unset keeps the split topology the
    /// compose stack ships.
    pub all_in_one: bool,
    /// OWNER-role Postgres URL for the embedded worker loops
    /// (`MARULA_WORKER_DATABASE_URL`). Required when `all_in_one` is on:
    /// `database_url` is the RLS-scoped app role, and the worker loops read
    /// across orgs on the owner role — reusing the app role makes the
    /// outbox relay publish nothing, silently (RLS filters every row with
    /// no error; see `crates/worker` config notes).
    pub worker_database_url: Option<String>,
    /// Worker health-endpoint listen address in all-in-one mode
    /// (`MARULA_WORKER_BIND_ADDR`, default `0.0.0.0:8082`).
    pub worker_bind_addr: String,
    /// Reference-cache TTL (Wave 52 lane P3). Env
    /// `MARULA_REF_CACHE_TTL_SECS` (default 30). The backstop for a missed
    /// invalidation, never the mechanism: `crate::cache_invalidation` drops an
    /// entry the moment its event arrives. A shorter TTL trades hit rate for a
    /// shorter worst-case staleness window.
    pub ref_cache_ttl_secs: u64,
    /// Ceiling on entries per cache namespace (`MARULA_REF_CACHE_MAX_ENTRIES`,
    /// default 4096). Eviction is least-recently-used, so a busy replica with
    /// more live principals than this thrashes rather than growing.
    pub ref_cache_max_entries: u32,
    /// The retry preset (`MARULA_ROBUSTNESS`) and its per-subsystem
    /// overrides (`MARULA_RETRY_<SUBSYSTEM>_*`). core-api resolves it for two
    /// reasons: it sends outbound mail (whose backoff is an email policy
    /// decision) and, in all-in-one mode, it hosts every worker loop.
    pub retry: core_domain::retry::RetryResolution,
    /// The instance's embedding model (Wave 52 lane R14). Resolved once at
    /// boot from `MARULA_EMBEDDING_TIER` / `_MODEL` / `_PROVIDER` against the
    /// catalogue, and refused HERE when the host cannot host it: a floor
    /// refusal at boot is the fail-fast, and the wording is the same one the
    /// CLI prints for `marula-core config describe`.
    ///
    /// One instance, one model. It is not an org setting, and no org can
    /// substitute another: two models in one table produce two incomparable
    /// spaces, and the ranking that follows is plausible and meaningless.
    pub embedding: core_domain::embedding::InstanceEmbedding,
    /// What this host offered when the floor was checked. Kept for the boot
    /// log and the descriptor, so an operator can see the headroom without
    /// re-deriving it.
    pub embedding_host: core_domain::embedding::HostCapacity,
    /// Instance-level credential for a cloud embeddings override
    /// (`MARULA_EMBEDDING_API_KEY`). Consulted before an org's BYOK key, and
    /// only for the provider this instance selected. Never logged.
    pub embedding_api_key: Option<String>,
    /// How the search vector leg answers (Wave 52 lane R15). Resolved here so
    /// an unknown token refuses boot; whether the selected mode can RUN is
    /// probed against the database immediately after the pool opens, because
    /// pgvector's version and an extension's preload are not environment facts.
    ///
    /// `exact` is the default and the only always-satisfiable mode. A mode that
    /// cannot run refuses at boot rather than falling back to the exact scan:
    /// the fallback would be invisible and would read as search working badly.
    pub retrieval: core_domain::retrieval::RetrievalMode,
}

/// Which distance/duration provider the process registers.
/// `None` = NONE-mode: the built-in per-mile heuristic answers and
/// suggestion-grade features stay silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingChoice {
    None,
    /// Self-hosted OSRM table/route server.
    Osrm {
        base_url: String,
    },
    /// Self-hosted or hosted OpenRouteService.
    Ors {
        base_url: String,
        api_key: Option<String>,
    },
    /// Mapbox (first-party in-core provider).
    Mapbox {
        access_token: String,
        profile: String,
    },
    /// An out-of-tree pack speaking the Marula Routing Contract
    /// (`docs/routing-providers.md`).
    Contract {
        id: String,
        base_url: String,
        token: Option<String>,
    },
}

/// Resolves the instance's embedding model and proves the host can host it
/// (Wave 52 lane R14).
///
/// The refusal is boot's, not the first search's: a model that cannot fit is a
/// silent vector leg otherwise, and the message an operator needs at that point
/// is the floor's — model, tier, required cores and megabytes, offered cores and
/// megabytes, and the two levers that fix it. Refused records from
/// `MARULA_EMBEDDING_CUSTOM_MODELS` are logged one per line and never stop a boot
/// that would otherwise run on the shipped table.
fn embedding_from_env() -> Result<
    (
        core_domain::embedding::InstanceEmbedding,
        core_domain::embedding::HostCapacity,
    ),
    String,
> {
    let lookup = |key: &str| std::env::var(key).ok();
    let (catalogue, selection, host) =
        core_domain::embedding::resolve_instance_with_catalogue(&lookup)
            .map_err(|error| error.to_string())?;
    for warning in catalogue.warnings() {
        tracing::warn!(%warning, "embedding catalogue record refused");
    }
    tracing::info!(
        model = %selection.entry.id,
        tier = %selection.entry.tier,
        provider = %selection.provider,
        space = %selection.space_id(),
        local = selection.is_local(),
        cores = host.cores,
        ram_mb = ?host.ram_mb,
        "embedding model resolved"
    );
    Ok((selection, host))
}

/// The shipped selection, measured against this host, for the two constructors
/// that must not refuse: `from_local` (the desktop profile cannot hand the user
/// a boot error for a model choice they never made) and the unit-test profile
/// (no env reads, no host floor). The real boot path refuses instead.
pub(crate) fn shipped_embedding() -> (
    core_domain::embedding::InstanceEmbedding,
    core_domain::embedding::HostCapacity,
) {
    use core_domain::embedding::{detect_host_capacity, select_instance, Catalogue};
    let host = detect_host_capacity(&|key: &str| std::env::var(key).ok());
    let selection = select_instance(
        &Catalogue::builtin(),
        Some("standard"),
        None,
        Some("ollama"),
    )
    .expect("the shipped table carries a standard local entry");
    (selection, host)
}

/// Parses OBJECT_STORE plus its companion vars. Unknown values degrade to
/// the documented local none mode rather than failing boot.
fn object_store_from_env() -> core_store::StoreChoice {
    // One parser for every process (core-store owns it): the integrity sweep in
    // the worker and the erasure verb in the CLI must resolve the SAME store the
    // API writes to, and two copies of this resolution is how they stop doing
    // that.
    core_store::StoreChoice::from_env()
}

/// Parses the routing provider selection plus its companion vars (Wave 32
/// lane 7). Unset / unknown values degrade to the documented NONE mode
/// (built-in heuristic) rather than failing boot — a missing routing
/// server never takes scheduling down. A named provider with an empty
/// required credential degrades the same way, loudly.
fn routing_from_env() -> RoutingChoice {
    match std::env::var("ROUTING_PROVIDER").as_deref() {
        Ok("osrm") => {
            let base_url = std::env::var("ROUTING_OSRM_URL").unwrap_or_default();
            if base_url.trim().is_empty() {
                tracing::warn!(
                    "ROUTING_PROVIDER=osrm without ROUTING_OSRM_URL — staying in NONE mode"
                );
                return RoutingChoice::None;
            }
            RoutingChoice::Osrm { base_url }
        }
        Ok("ors") => {
            let base_url = std::env::var("ROUTING_ORS_URL").unwrap_or_default();
            if base_url.trim().is_empty() {
                tracing::warn!(
                    "ROUTING_PROVIDER=ors without ROUTING_ORS_URL — staying in NONE mode"
                );
                return RoutingChoice::None;
            }
            RoutingChoice::Ors {
                base_url,
                api_key: std::env::var("ROUTING_ORS_API_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty()),
            }
        }
        Ok("mapbox") => {
            let access_token = std::env::var("MAPBOX_ACCESS_TOKEN").unwrap_or_default();
            if access_token.trim().is_empty() {
                tracing::warn!(
                    "ROUTING_PROVIDER=mapbox without MAPBOX_ACCESS_TOKEN — staying in NONE mode"
                );
                return RoutingChoice::None;
            }
            RoutingChoice::Mapbox {
                access_token,
                profile: std::env::var("MAPBOX_PROFILE")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| "driving".into()),
            }
        }
        Ok("contract") => {
            let base_url = std::env::var("ROUTING_CONTRACT_URL").unwrap_or_default();
            if base_url.trim().is_empty() {
                tracing::warn!(
                    "ROUTING_PROVIDER=contract without ROUTING_CONTRACT_URL — staying in NONE mode"
                );
                return RoutingChoice::None;
            }
            RoutingChoice::Contract {
                id: std::env::var("ROUTING_CONTRACT_ID")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| "pack".into()),
                base_url,
                token: std::env::var("ROUTING_CONTRACT_TOKEN")
                    .ok()
                    .filter(|v| !v.trim().is_empty()),
            }
        }
        Ok("none") | Ok("") | Err(_) => RoutingChoice::None,
        Ok(other) => {
            tracing::warn!(
                provider = other,
                "unknown ROUTING_PROVIDER — staying in NONE mode"
            );
            RoutingChoice::None
        }
    }
}

/// Which malware scanner the inbound path uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanChoice {
    None,
    Clamd(String),
}

impl Config {
    /// Dev JWT secret — the compose/dev default. The desktop local profile
    /// pins it so the demo seed's at-rest seal key derives identically.
    const DEV_JWT_SECRET: &'static str = "dev-only-insecure-secret-change-me";

    /// Dev machine-seam token — the same value `deploy/docker-compose.yml`
    /// defaults `EMAIL_INTERNAL_TOKEN` to. Used ONLY behind the dev marker
    /// (`MARULA_DEV_TOOLS=1`) or the test alias, exactly as [`Self::DEV_JWT_SECRET`]
    /// is; production boot refuses without a real one.
    const DEV_EMAIL_INTERNAL_TOKEN: &'static str = "dev-email-internal";

    /// Dev bearer token — the same value `deploy/docker-compose.yml` defaults
    /// `MARULA_INTERNAL_TOKEN` to. Used ONLY behind the dev marker or the test
    /// alias, the same rule [`Self::DEV_EMAIL_INTERNAL_TOKEN`] follows.
    const DEV_INTERNAL_TOKEN: &'static str = "dev-internal";

    /// Does the local (desktop) profile serve the dev surface for this build
    /// posture? A release build mounts no `/api/dev/*` route and seeds no demo
    /// account; `cargo run`, `cargo test` and the debug profile keep the whole
    /// local test app (ADR 0005, amendment 2026-10-25).
    ///
    /// Split out from [`Config::from_local`] because `cfg!(debug_assertions)`
    /// is compile-time: a unit test needs both answers in one run, and the
    /// desktop shell asks the same question before it seeds.
    #[must_use]
    pub const fn local_dev_tools(release_build: bool) -> bool {
        !release_build
    }

    /// Does this process admit a loopback destination on a product fetch?
    ///
    /// Two locks, both required, the same shape [`Config::local_dev_tools`]
    /// has: the build is not a release build, and the dev marker is exactly
    /// `1`. The decision is pure — the marker is an argument, not a read — so a
    /// unit test can ask for the release answer *with the marker set*, which a
    /// debug test binary cannot observe any other way.
    ///
    /// The allowance this unlocks is loopback only: `127.0.0.0/8` and `::1`.
    /// See [`core_domain::egress::AddressPolicy`].
    #[must_use]
    pub fn dev_allow_loopback(release_build: bool, dev_tools_env: Option<&str>) -> bool {
        core_domain::egress::AddressPolicy::dev_gated(release_build, dev_tools_env)
            .is_dev_loopback()
    }

    /// The address policy this process's product fetches run under.
    ///
    /// [`Config::dev_allow_loopback`] applied to this process: the
    /// compile-time build posture and the live `MARULA_DEV_TOOLS` marker. The
    /// marker is read here, never inside `core-domain`, which stays free of
    /// environment reads.
    ///
    /// `dev_tools` must hold too. It is this process's dev-surface decision,
    /// and two paths set it without the marker — `from_env_allow_dev_fallback`
    /// (the explicit test alias) and the desktop local profile's `from_local`
    /// (which derives it from the build profile) — so neither may hand out the
    /// allowance on its own. In the server profile `from_env_inner` sets it
    /// from the marker, which makes the two agree.
    #[must_use]
    pub fn egress_policy(&self) -> core_domain::egress::AddressPolicy {
        let marker = std::env::var("MARULA_DEV_TOOLS").ok();
        if self.dev_tools && Self::dev_allow_loopback(!cfg!(debug_assertions), marker.as_deref()) {
            core_domain::egress::AddressPolicy::DevLoopback
        } else {
            core_domain::egress::AddressPolicy::PublicOnly
        }
    }

    /// Local/desktop profile (desktop crate, ADR 0005): a clean
    /// constructor for the double-clickable test app — every external
    /// integration is off (no SMTP/Postmark, no inbound webhook, no
    /// S3/MinIO, no internal worker token, no OTel), the API binds loopback
    /// only, and dev tooling follows the build profile through
    /// [`Config::local_dev_tools`]. Callers inject the embedded Postgres URL,
    /// API port, and object-store directory.
    pub fn from_local(database_url: String, api_port: u16, object_dir: std::path::PathBuf) -> Self {
        Self::from_local_for_build(database_url, api_port, object_dir, !cfg!(debug_assertions))
    }

    /// [`Config::from_local`] with the build posture as an argument, so the
    /// release and debug answers are both reachable from one test binary.
    pub fn from_local_for_build(
        database_url: String,
        api_port: u16,
        object_dir: std::path::PathBuf,
        release_build: bool,
    ) -> Self {
        let jwt_secret = Config::DEV_JWT_SECRET.to_string();
        let (embedding, embedding_host) = shipped_embedding();
        Self {
            database_url,
            // The local profile has no pooler; the single LISTEN connection
            // dials the same database the pool does.
            listen_database_url: None,
            reporting_database_url: None,
            // core-api never connects to Redis in-process (its live event
            // stream rides Postgres LISTEN); the field exists for compose
            // wiring, so an unreachable placeholder documents that.
            redis_url: "redis://127.0.0.1:1/0".into(),
            bind_addr: format!("127.0.0.1:{api_port}"),
            jwt_secret,
            jwt_signing: None,
            access_ttl_secs: 900,
            refresh_ttl_secs: 60 * 60 * 24 * 30,
            cors_origin: None,
            secret_key: derive_dev_key(Config::DEV_JWT_SECRET),
            mfa_pending_ttl_secs: 300,
            webauthn_rp_id: "localhost".into(),
            webauthn_rp_origin: "tauri://localhost".into(),
            public_base_url: format!("http://127.0.0.1:{api_port}"),
            web_base_url: "tauri://localhost".into(),
            email_inbound_hmac_secret: None,
            email_internal_token: None,
            serves_machine_seam: false,
            email_transport: TransportKind::None,
            email_scan_clamd_addr: None,
            email_from_address: "support@marula.local".into(),
            email_from_name: None,
            internal_token: None,
            object_store: core_store::StoreChoice::Local(object_dir.to_string_lossy().into_owned()),
            max_upload_bytes: core_domain::attachments::DEFAULT_MAX_UPLOAD_BYTES,
            // Desktop/test profile: auto-sized to this host. Each in-flight
            // slot is ~19 MiB of argon2 scratch, so the bound follows the
            // cores rather than a shipped number.
            auth_hash_max_concurrency: crate::auth::hash_gate::default_slots(),
            auth_hash_queue_wait_ms: crate::auth::hash_gate::DEFAULT_QUEUE_WAIT_MS,
            db_pool_max: core_db::DEFAULT_POOL_MAX,
            reporting_pool_max: crate::state::DEFAULT_REPORTING_POOL_MAX,
            statement_cache_capacity: core_db::DEFAULT_STATEMENT_CACHE_CAPACITY,
            ref_cache_ttl_secs: crate::cache::DEFAULT_TTL_SECS,
            ref_cache_max_entries: crate::cache::DEFAULT_MAX_ENTRIES as u32,
            // Desktop shell is the API only; the worker still runs as its
            // own process on that profile.
            all_in_one: false,
            worker_database_url: None,
            worker_bind_addr: "0.0.0.0:8082".into(),
            migration_rate_limit_per_min: 600,
            dispatch_rate_limit_per_min: 600,
            scheduling_links_rate_limit_per_min: 60,
            vault_write_budget_per_min: 600,
            vault_bulk_rows_per_sec: 50,
            plugin_signing_key: None,
            plugin_signing_keys: None,
            dev_tools: Self::local_dev_tools(release_build),
            // Desktop/local profile: no deployment certificate status
            // snapshot is mounted; the certificate challenge is not claimed.
            tls_status_file: None,
            tls_issuer_mode: TlsIssuerMode::External,
            // Desktop/test profile: NONE mode — never dials a routing
            // service the operator did not configure.
            routing: RoutingChoice::None,
            // Loopback-only bind: the default trust set (loopback +
            // RFC1918) is already correct for a same-host proxy.
            trusted_proxies: crate::client_ip::TrustedProxies::default(),
            // Desktop/test profile: no environment consulted, so the shipped
            // preset. The mail backoff it drives is the balanced one.
            retry: core_domain::retry::RetryMatrix::from_lookup(|_| None),
            embedding,
            embedding_host,
            embedding_api_key: None,
            retrieval: core_domain::retrieval::RetrievalMode::Exact,
        }
    }

    #[must_use]
    pub fn scan_choice(&self) -> ScanChoice {
        match &self.email_scan_clamd_addr {
            Some(addr) => ScanChoice::Clamd(addr.clone()),
            None => ScanChoice::None,
        }
    }

    /// The process-wide argon2 admission bound this config asks for (Wave 56
    /// lane `p56-auth-bounds`). Installs it on first call; every later call
    /// gets the same gate, because the bound must not resize under load.
    #[must_use]
    pub fn auth_hash_gate(&self) -> &'static crate::auth::hash_gate::HashGate {
        crate::auth::hash_gate::global(self.auth_hash_max_concurrency, self.auth_hash_queue_wait())
    }

    /// The slot-queue deadline as a duration.
    #[must_use]
    pub fn auth_hash_queue_wait(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.auth_hash_queue_wait_ms)
    }

    /// App-pool sizing handed to `core_db::connect_with` (Wave 49 lane R1).
    #[must_use]
    pub fn pool_config(&self) -> core_db::PoolConfig {
        core_db::PoolConfig {
            max_connections: self.db_pool_max,
            acquire_timeout: std::time::Duration::from_secs(core_db::DEFAULT_ACQUIRE_TIMEOUT_SECS),
            statement_cache_capacity: self.statement_cache_capacity,
        }
    }

    /// The URL the ONE `LISTEN` connection dials (Wave 52 lane P9).
    ///
    /// `MARULA_LISTEN_DATABASE_URL` when set, otherwise the app pool's URL.
    /// A transaction pooler cannot hold a subscription, so a deployment that
    /// fronts the pools must set this to a direct URL; unset keeps the
    /// single-box behaviour.
    #[must_use]
    pub fn listen_url(&self) -> &str {
        self.listen_database_url
            .as_deref()
            .unwrap_or(&self.database_url)
    }

    /// The URL the reporting pool dials: `MARULA_REPORTING_DATABASE_URL`
    /// when set, otherwise the primary app URL. The replica pool is read-only
    /// and subject to replication lag; reports run there when configured.
    #[must_use]
    pub fn reporting_url(&self) -> &str {
        self.reporting_database_url
            .as_deref()
            .unwrap_or(&self.database_url)
    }

    /// An explicit reporting-replica URL must connect as the RLS-scoped
    /// `marula_app` role. A different role cannot be silently rewritten:
    /// preserving an owner or superuser credential would bypass RLS on
    /// report reads, and replacing the credential could only fail later at
    /// pool connect. Refuse at boot with a message that names the variable
    /// and never echoes the URL.
    fn validate_reporting_url(&self) -> Result<(), String> {
        let Some(url) = self.reporting_database_url.as_deref() else {
            return Ok(());
        };
        let Some((scheme, rest)) = url.split_once("://") else {
            return Err(
                "MARULA_REPORTING_DATABASE_URL must be a postgres:// URL naming the marula_app role"
                    .into(),
            );
        };
        if scheme != "postgres" && scheme != "postgresql" {
            return Err(
                "MARULA_REPORTING_DATABASE_URL must be a postgres:// or postgresql:// URL naming the marula_app role"
                    .into(),
            );
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let Some((userinfo, host)) = authority.rsplit_once('@') else {
            return Err(
                "MARULA_REPORTING_DATABASE_URL must name the RLS-scoped app role marula_app".into(),
            );
        };
        if host.is_empty() {
            return Err(
                "MARULA_REPORTING_DATABASE_URL must name a host after the app-role credentials"
                    .into(),
            );
        }
        let user = userinfo.split(':').next().unwrap_or_default();
        if user != "marula_app" {
            return Err(
                "MARULA_REPORTING_DATABASE_URL must connect as the RLS-scoped app role marula_app"
                    .into(),
            );
        }
        Ok(())
    }

    /// The transport posture: with `MARULA_REQUIRE_TRANSPORT_TLS` set, refuse
    /// to start when a Postgres URL or the Valkey URL this process will dial
    /// can connect in plaintext.
    ///
    /// The checks live in `core_db::transport_tls` so the worker reads the same
    /// rules. `MARULA_WORKER_DATABASE_URL` is included only in all-in-one
    /// mode, where this process hosts the worker loops; in a split install the
    /// worker checks its own URL when it boots.
    pub fn validate_transport_tls(&self) -> Result<(), String> {
        let worker_url = if self.all_in_one {
            self.worker_database_url.as_deref()
        } else {
            None
        };
        core_db::transport_tls::require_postgres_tls([
            ("DATABASE_URL", Some(self.database_url.as_str())),
            (
                "MARULA_LISTEN_DATABASE_URL",
                self.listen_database_url.as_deref(),
            ),
            (
                "MARULA_REPORTING_DATABASE_URL",
                self.reporting_database_url.as_deref(),
            ),
            ("MARULA_WORKER_DATABASE_URL", worker_url),
        ])?;
        core_db::transport_tls::require_redis_tls([("REDIS_URL", Some(self.redis_url.as_str()))])?;
        if let core_store::StoreChoice::S3(cfg) = &self.object_store {
            core_db::transport_tls::require_s3_tls([("S3_ENDPOINT", cfg.endpoint.as_deref())])?;
        }
        if let TransportKind::Smtp { host, tls, .. } = &self.email_transport {
            core_db::transport_tls::require_smtp_tls(
                "smtp",
                Some(tls.mode.as_str()),
                Some(host.as_str()),
            )?;
        }
        let worker_internal = std::env::var("WORKER_INTERNAL_URL").ok();
        // Chat and transcription can select Ollama per org with an
        // `api_key`/`ollama` credential, which boot cannot see. Every Ollama
        // consumer falls back to the plaintext loopback default when the
        // variable is omitted, so the gate validates that default rather than
        // skipping it for an install whose embedding provider is cloud.
        let ollama = std::env::var("OLLAMA_BASE_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| Some("http://localhost:11434".to_string()));
        let otlp = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok();
        core_db::transport_tls::require_http_tls([
            ("WORKER_INTERNAL_URL", worker_internal.as_deref()),
            ("OLLAMA_BASE_URL", ollama.as_deref()),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", otlp.as_deref()),
        ])
    }

    /// The machine-seam precondition (Wave 54 lane S3d, both token halves from
    /// Wave 55). Runs at boot from `from_env`; a no-op for a profile that does
    /// not serve the seam.
    ///
    /// The seam is `POST /api/internal/*`: the worker's only way to report a
    /// send, enqueue a notification or digest, apply an SLA verdict, run the
    /// gap audit, or post automation and workflow effects. It has two gates:
    /// [`Config::email_internal_token`] on the email pipeline
    /// (`X-Internal-Token`) and [`Config::internal_token`] as the bearer on
    /// every other machine endpoint. Both answer `404` when their token is
    /// absent. A deployment that forgot one therefore serves a seam that
    /// refuses those callers while `/healthz` stays green: mail stays queued,
    /// nudges never fire, escalations never apply, and automation, webhook,
    /// dedupe and workflow-node calls vanish while the worker logs a skip.
    /// Refusing boot names the variable instead, which is the same fail-closed
    /// posture `JWT_SECRET` and `MARULA_SECRET_KEY` already take.
    ///
    /// A blank value is absent. The handlers compare the configured token to
    /// the presented header byte for byte, so `EMAIL_INTERNAL_TOKEN=` would
    /// otherwise authorize a request that presents no header at all.
    pub fn validate_machine_seam(&self) -> Result<(), String> {
        if !self.serves_machine_seam {
            return Ok(());
        }
        let token = self
            .email_internal_token
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if token.is_empty() {
            return Err(
                "EMAIL_INTERNAL_TOKEN is not set — core-api serves the worker machine \
                 seam (/api/internal/*) and refuses every caller without it: mail stays \
                 queued, digests and nudges never send, SLA verdicts and automation \
                 effects never apply. Set the same value on core-api and the worker \
                 (MARULA_DEV_TOOLS=1 enables the dev fallback)."
                    .into(),
            );
        }
        let bearer = self.internal_token.as_deref().map(str::trim).unwrap_or("");
        if bearer.is_empty() {
            return Err(
                "MARULA_INTERNAL_TOKEN is not set — core-api serves the worker machine \
                 seam (/api/internal/*) and its bearer half refuses every caller without \
                 it: SLA verdicts, automation and workflow-node effects, webhook fan-out \
                 and dedupe runs answer 404 while the worker logs a skip, and the \
                 deployment looks healthy. Set the same value on core-api and the worker \
                 (MARULA_DEV_TOOLS=1 enables the dev fallback)."
                    .into(),
            );
        }
        Ok(())
    }

    /// All-in-one preconditions (Wave 49 lane R4). Runs at boot from
    /// `from_env`; a no-op when the mode is off. Two ways the mode is
    /// unusable, both refused with operator copy instead of discovered as a
    /// silent half-run later:
    ///
    /// * the embedded worker has no OWNER-role URL (`MARULA_WORKER_DATABASE_URL`),
    ///   so its cross-org reads would return nothing under the app role's RLS;
    /// * the API's own server and the worker's health server agree on a port,
    ///   so one fails to bind after the other is already running.
    pub fn validate_all_in_one(&self) -> Result<(), String> {
        if !self.all_in_one {
            return Ok(());
        }
        let owner = self
            .worker_database_url
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if owner.is_empty() {
            return Err(
                "MARULA_ALL_IN_ONE=1 requires MARULA_WORKER_DATABASE_URL — the worker \
                 loops read across orgs on the OWNER role; DATABASE_URL is the \
                 RLS-scoped app role, and reusing it makes the outbox relay publish \
                 nothing (RLS filters every row silently, with no error)"
                    .into(),
            );
        }
        if let Some((a, b)) = self.all_in_one_port_clash() {
            return Err(format!(
                "MARULA_ALL_IN_ONE=1 needs two distinct ports, but {a} and {b} share \
                 one: BIND_ADDR={}, MARULA_WORKER_BIND_ADDR={}",
                self.bind_addr, self.worker_bind_addr
            ));
        }
        Ok(())
    }

    /// The two listen addresses that collide, as `(VAR_A, VAR_B)` for the
    /// error copy: the API's own server and the worker's health server
    /// cannot share a port in one process.
    fn all_in_one_port_clash(&self) -> Option<(String, String)> {
        let port = |addr: &str| addr.rsplit(':').next().unwrap_or("").trim().to_string();
        if port(&self.bind_addr) == port(&self.worker_bind_addr) {
            return Some(("BIND_ADDR".into(), "MARULA_WORKER_BIND_ADDR".into()));
        }
        None
    }

    /// First-boot sanity check for the trusted-proxy posture (Wave 47 lane
    /// A10). WARNS, never fails — the same posture as the banned-defaults
    /// and plugin-signing-key checks in the binary's startup sequence: an
    /// operator must be told about the spoofing implication, not locked
    /// out of booting while they read about it.
    ///
    /// Fires when the bind is internet-reachable while only the narrow
    /// default trust set is configured. The default set trusts loopback and
    /// RFC1918 space, which is right for compose and in-VPC proxies and
    /// wrong for an edge deployment: a Cloudflare (or any public) peer is
    /// then untrusted, so `X-Forwarded-For` from that path carries no
    /// authority and every real client collapses onto the edge IP for the
    /// per-IP throttle keys. Naming the fix in the warning is the point.
    pub fn warn_trusted_proxy_posture(&self) {
        if !self.trusted_proxies.is_default() {
            return;
        }
        if !crate::client_ip::bind_is_internet_reachable(&self.bind_addr) {
            return;
        }
        tracing::warn!(
            bind = %self.bind_addr,
            "TRUSTED_PROXIES is unset on an internet-reachable bind: the default trust set \
             (loopback + RFC1918) is in force, so proxy headers from PUBLIC peers are ignored \
             and every request resolves to its direct peer address. Behind Cloudflare or any \
             public load balancer that poisons the per-IP throttle keys (the per-actor keys stay \
             authoritative) — set TRUSTED_PROXIES to your edge CIDRs (Cloudflare's are listed in \
             crates/core-api/src/client_ip.rs) and, for Cloudflare, keep CF_CONNECTING_IP=auto."
        );
    }

    /// Returns the error that closes the confirmed 2026-09-16
    /// secrets-audit finding 'fallback-secrets': production boot refuses
    /// weak/absent secrets INSTEAD of silently falling back.
    ///
    /// Fail-closed rules (threat model §A3):
    /// * `JWT_SECRET` MUST exist and be exactly 64 hex chars.
    /// * `MARULA_SECRET_KEY` (64 hex chars) is required in production -
    ///   the at-rest seal key NEVER silently derives from JWT_SECRET.
    ///
    /// Production detection: absence of the explicit dev markers. The dev
    /// fallback REMAINS available behind `MARULA_DEV_TOOLS=1` (explicit
    /// dev profile, the private build tracker DX2 posture) and `from_local` — where the
    /// same DEV_JWT_SECRET context applies (ADR 0005). Failures return
    /// Err with operator-copy that names the missing variable.
    pub fn from_env() -> Result<Self, String> {
        Self::from_env_inner(false)
    }

    /// EXPLICIT non-boot alias for integration tests (and the desktop
    /// shell, which pins its own dev secret): same parsing as
    /// [`Config::from_env`] but the dev fallback is the DECLARED posture
    /// — a test env without JWT_SECRET still boots with the loud dev
    /// secret, while production boot (from_env) hard-fails (§A3).
    pub fn from_env_allow_dev_fallback() -> Result<Self, String> {
        Self::from_env_inner(true)
    }

    fn from_env_inner(dev_fallback: bool) -> Result<Self, String> {
        let dev_tools = std::env::var("MARULA_DEV_TOOLS").as_deref() == Ok("1") || dev_fallback;
        let jwt_secret = match std::env::var("JWT_SECRET") {
            Ok(secret) if is_64_hex(&secret) => secret,
            Ok(_) => {
                return Err(
                    "JWT_SECRET must be exactly 64 hex characters                      (generate: openssl rand -hex 32)"
                        .into(),
                )
            }
            Err(_) if dev_fallback => {
                // Explicit dev/test profile keeps the compose/dev default;
                // production boot (from_env) never reaches this arm.
                Config::DEV_JWT_SECRET.to_string()
            }
            Err(_) if dev_tools => {
                Config::DEV_JWT_SECRET.to_string()
            }
            Err(_) => {
                return Err(
                    "JWT_SECRET is not set — refusing to boot                      (MARULA_DEV_TOOLS=1 enables the dev fallback)"
                        .into(),
                )
            }
        };
        let active_key = match std::env::var("MARULA_SECRET_KEY") {
            Ok(hex_key) if is_64_hex(&hex_key) => {
                let mut bytes = [0u8; 32];
                if hex::decode_to_slice(&hex_key, &mut bytes).is_err() {
                    return Err(
                        "MARULA_SECRET_KEY is not valid hex (64 hex chars expected)"
                            .into(),
                    );
                }
                bytes
            }
            Ok(_) => {
                return Err(
                    "MARULA_SECRET_KEY must be exactly 64 hex characters"
                        .into(),
                )
            }
            // Dev fallback explicitly behind the dev profile: the derive
            // exists ONLY so the demo seed's at-rest seal key matches.
            Err(_) if dev_tools => {
                tracing::warn!(
                    "MARULA_DEV_TOOLS=1: at-rest secret encryption derives from JWT_SECRET (dev fallback — never ship)"
                );
                *derive_dev_key(&jwt_secret).active_key()
            }
            _ => {
                return Err(
                    "MARULA_SECRET_KEY is not set — at-rest secret encryption needs an explicit key (64 hex chars). MARULA_DEV_TOOLS=1 enables the dev fallback."
                        .into(),
                )
            }
        };
        let previous_secret_keys = parse_previous_secret_keys(
            std::env::var("MARULA_SECRET_KEY_PREVIOUS").ok().as_deref(),
        )?;
        let secret_key = SecretKey::with_previous(active_key, previous_secret_keys);
        let jwt_signing = jwt_signing_from_env()?;
        // Resolved before the struct so a floor refusal fails boot with the
        // numbers, not on the first search after a green health check.
        let (embedding, embedding_host) = embedding_from_env()?;
        // An unknown retrieval-mode token fails here, before the pool opens, so
        // a typo never becomes a deployment that looks healthy. Satisfiability
        // is checked after the pool opens (see `main.rs`).
        let retrieval =
            core_domain::retrieval::RetrievalMode::from_lookup(&|key| std::env::var(key).ok())
                .map_err(|error| error.to_string())?;
        // The worker↔api seam token. A blank value is ABSENT, never a token:
        // the handler compares bytes, and a blank expectation would match the
        // blank a missing header reads as. Production then refuses at
        // `validate_machine_seam`; the dev marker keeps the compose default so
        // a local stack still boots.
        let email_internal_token = match std::env::var("EMAIL_INTERNAL_TOKEN") {
            Ok(token) if !token.trim().is_empty() => Some(token),
            _ if dev_tools => {
                tracing::warn!(
                    "EMAIL_INTERNAL_TOKEN unset or blank: using the dev machine-seam token \
                     (dev profile — never ship)"
                );
                Some(Config::DEV_EMAIL_INTERNAL_TOKEN.to_string())
            }
            _ => None,
        };
        // The bearer half of the same seam (SLA verdicts, automation and
        // workflow effects, webhook fan-out, dedupe runs). Identical rules:
        // a blank value is ABSENT, production refuses at
        // `validate_machine_seam`, and the dev marker keeps the compose
        // default so a local stack still boots.
        let internal_token = match std::env::var("MARULA_INTERNAL_TOKEN") {
            Ok(token) if !token.trim().is_empty() => Some(token),
            _ if dev_tools => {
                tracing::warn!(
                    "MARULA_INTERNAL_TOKEN unset or blank: using the dev machine-seam bearer \
                     token (dev profile — never ship)"
                );
                Some(Config::DEV_INTERNAL_TOKEN.to_string())
            }
            _ => None,
        };
        // The API reads only the redacted status snapshot the host writes; it
        // never opens ca.key or the raw TLS directory. MARULA_TLS_STATUS_FILE
        // names the file; MARULA_TLS_STATUS_DIR resolves a directory to
        // status.json. There is deliberately no fallback to MARULA_TLS_DIR.
        let tls_status_file = match std::env::var("MARULA_TLS_STATUS_FILE")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            Some(file) => Some(std::path::PathBuf::from(file)),
            None => std::env::var("MARULA_TLS_STATUS_DIR")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(|dir| std::path::PathBuf::from(dir).join(core_tls::snapshot::STATUS_FILE)),
        };
        let tls_issuer_mode = TlsIssuerMode::parse(
            std::env::var("MARULA_TLS_ISSUER").ok().as_deref(),
            tls_status_file.is_some(),
        )?;
        let cfg = Self {
            database_url: std::env::var("DATABASE_URL").unwrap_or_else(|_| {
                "postgres://marula_app:marula_app@localhost:15432/marula".into()
            }),
            listen_database_url: std::env::var("MARULA_LISTEN_DATABASE_URL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            reporting_database_url: std::env::var("MARULA_REPORTING_DATABASE_URL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            redis_url: std::env::var("REDIS_URL")
                .unwrap_or_else(|_| "redis://localhost:16379/0".into()),
            bind_addr: std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into()),
            jwt_secret,
            jwt_signing,
            access_ttl_secs: std::env::var("ACCESS_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(900),
            refresh_ttl_secs: std::env::var("REFRESH_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60 * 60 * 24 * 30),
            cors_origin: std::env::var("CORS_ORIGIN").ok(),
            secret_key,
            mfa_pending_ttl_secs: std::env::var("MFA_PENDING_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(300),
            webauthn_rp_id: std::env::var("WEBAUTHN_RP_ID").unwrap_or_else(|_| "localhost".into()),
            webauthn_rp_origin: std::env::var("WEBAUTHN_RP_ORIGIN")
                .unwrap_or_else(|_| "http://localhost:3000".into()),
            public_base_url: std::env::var("PUBLIC_BASE_URL")
                .unwrap_or_else(|_| "http://localhost:8080".into()),
            web_base_url: std::env::var("WEB_BASE_URL")
                .unwrap_or_else(|_| "http://localhost:3000".into()),
            email_inbound_hmac_secret: std::env::var("EMAIL_INBOUND_HMAC_SECRET").ok(),
            email_internal_token,
            serves_machine_seam: true,
            email_transport: TransportKind::parse(
                &std::env::var("EMAIL_TRANSPORT").unwrap_or_default(),
                TransportCredentials {
                    smtp: smtp_from_env(),
                    postmark: postmark_from_env(),
                    ses: ses_from_env(),
                },
            ),
            email_scan_clamd_addr: match std::env::var("EMAIL_SCAN").as_deref() {
                Ok("clamd") => {
                    Some(std::env::var("CLAMD_ADDR").unwrap_or_else(|_| "127.0.0.1:3310".into()))
                }
                _ => None,
            },
            email_from_address: std::env::var("EMAIL_FROM_ADDRESS")
                .unwrap_or_else(|_| "support@marula.local".into()),
            email_from_name: std::env::var("EMAIL_FROM_NAME").ok(),
            internal_token,
            object_store: object_store_from_env(),
            max_upload_bytes: std::env::var("MARULA_MAX_UPLOAD_MB")
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .map(|mb| mb * 1024 * 1024)
                .unwrap_or(core_domain::attachments::DEFAULT_MAX_UPLOAD_BYTES),
            db_pool_max: parse_pool_max("MARULA_DB_POOL_MAX", core_db::DEFAULT_POOL_MAX)?,
            // Wave 56 lane auth-bounds. 0 means auto (cores × 2); anything
            // else is an operator's explicit ceiling. Bounded above at 256:
            // past that the value no longer describes a host's cores, it
            // describes a memory-pressure incident.
            auth_hash_max_concurrency: {
                let requested = parse_bounded_u64("MARULA_AUTH_HASH_MAX_CONCURRENCY", 0, 0, 256)?;
                if requested == 0 {
                    crate::auth::hash_gate::default_slots()
                } else {
                    usize::try_from(requested)
                        .unwrap_or_else(|_| crate::auth::hash_gate::default_slots())
                }
            },
            auth_hash_queue_wait_ms: parse_bounded_u64(
                "MARULA_AUTH_HASH_QUEUE_WAIT_MS",
                crate::auth::hash_gate::DEFAULT_QUEUE_WAIT_MS,
                0,
                5_000,
            )?,
            reporting_pool_max: parse_pool_max(
                "MARULA_REPORTING_POOL_MAX",
                crate::state::DEFAULT_REPORTING_POOL_MAX,
            )?,
            statement_cache_capacity: parse_statement_cache("MARULA_DB_STATEMENT_CACHE")?,
            ref_cache_ttl_secs: parse_bounded_u64(
                "MARULA_REF_CACHE_TTL_SECS",
                crate::cache::DEFAULT_TTL_SECS,
                1,
                86_400,
            )?,
            ref_cache_max_entries: parse_bounded_u64(
                "MARULA_REF_CACHE_MAX_ENTRIES",
                crate::cache::DEFAULT_MAX_ENTRIES as u64,
                1,
                1_048_576,
            )? as u32,
            migration_rate_limit_per_min: std::env::var("MARULA_MIGRATION_RATE_LIMIT_PER_MIN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(600),
            dispatch_rate_limit_per_min: std::env::var("MARULA_DISPATCH_RATE_LIMIT_PER_MIN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(600),
            scheduling_links_rate_limit_per_min: std::env::var(
                "MARULA_SCHEDULING_LINKS_RATE_LIMIT_PER_MIN",
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60),
            vault_write_budget_per_min: std::env::var("MARULA_VAULT_WRITE_BUDGET_PER_MIN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(600),
            vault_bulk_rows_per_sec: std::env::var("MARULA_VAULT_BULK_ROWS_PER_SEC")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(50),
            plugin_signing_key: std::env::var("MARULA_PLUGIN_SIGNING_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty()),
            plugin_signing_keys: std::env::var("MARULA_PLUGIN_SIGNING_KEYS")
                .ok()
                .filter(|v| !v.trim().is_empty()),
            dev_tools,
            tls_status_file,
            tls_issuer_mode,
            routing: routing_from_env(),
            trusted_proxies: crate::client_ip::TrustedProxies::from_env(),
            all_in_one: std::env::var("MARULA_ALL_IN_ONE").as_deref() == Ok("1"),
            worker_database_url: std::env::var("MARULA_WORKER_DATABASE_URL")
                .ok()
                .filter(|v| !v.trim().is_empty()),
            worker_bind_addr: std::env::var("MARULA_WORKER_BIND_ADDR")
                .unwrap_or_else(|_| "0.0.0.0:8082".into()),
            // Resolved last: the retry matrix is a pure function of the
            // environment, and a refused override is reported rather than
            // silently replaced by a guess.
            retry: {
                let resolved =
                    core_domain::retry::RetryMatrix::from_lookup(|key| std::env::var(key).ok());
                for warning in &resolved.warnings {
                    tracing::warn!(%warning, "retry override refused; keeping the preset value");
                }
                resolved
            },
            embedding,
            embedding_host,
            embedding_api_key: std::env::var("MARULA_EMBEDDING_API_KEY")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            retrieval,
        };
        // Fail-closed at the parse step, so the binary and any test that
        // goes through `from_env` inherit the machine-seam and all-in-one
        // preconditions.
        cfg.validate_machine_seam()?;
        cfg.validate_all_in_one()?;
        cfg.validate_reporting_url()?;
        cfg.validate_transport_tls()?;
        Ok(cfg)
    }
}

/// The STATIC bootstrap signing-key trust set (Wave 19 lane 2 rotation
/// semantics): the legacy single key merged with the `key_id=hex` list,
/// de-duplicated by key_id; malformed entries are logged loudly and
/// dropped (never a boot failure — an operator fixing a typo must not
/// take the core down; the DB registry remains the live source of intent
/// and the env set feeds resilience when the DB registry is unreachable
/// or still empty pre-runbook). An EMPTY result disables cryptographic
/// enforcement (the legacy dev posture, logged at boot).
pub fn bootstrap_signing_keys(
    config: &Config,
) -> Vec<plugin_host::distribution::TrustedSigningKey> {
    use plugin_host::distribution::TrustedSigningKey;
    let mut keys: Vec<TrustedSigningKey> = Vec::new();
    let mut push = |key_id: Option<&str>, public_key: &str| {
        let raw = public_key.trim();
        // Two trust formats share the public_key field: bare 64-hex Ed25519
        // keys and `mldsa65:<3904 hex>` ML-DSA-65 keys (a bare 3904-hex
        // value also canonicalises to the prefixed form).
        let (pk, material) = if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            let pk = raw.to_ascii_lowercase();
            (pk.clone(), pk)
        } else if raw.starts_with("mldsa65:") || raw.len() == 3904 {
            match plugin_host::mldsa::canonical_public_key(raw) {
                Ok(canonical) => {
                    let hex_part = canonical
                        .trim_start_matches(plugin_host::mldsa::ML_DSA_65_PREFIX)
                        .to_string();
                    (canonical, hex_part)
                }
                Err(error) => {
                    eprintln!(
                        "[plugins] MARULA signing key dropped: public key is not a valid ML-DSA-65 key ({})",
                        error.code()
                    );
                    return;
                }
            }
        } else {
            eprintln!(
                "[plugins] MARULA signing key dropped: public key must be 64 hex chars (ed25519) or mldsa65:<3904 hex> (got {} chars)",
                raw.len()
            );
            return;
        };
        let key_id = key_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| material.chars().take(16).collect());
        if keys.iter().any(|k| k.key_id == key_id) {
            return;
        }
        keys.push(TrustedSigningKey {
            key_id,
            public_key: pk,
        });
    };
    if let Some(legacy) = config.plugin_signing_key.as_deref() {
        push(None, legacy);
    }
    if let Some(list) = config.plugin_signing_keys.as_deref() {
        for entry in list.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            match entry.split_once('=') {
                Some((key_id, pk)) => push(Some(key_id), pk),
                // A bare hex entry rides the derived default id.
                None => push(None, entry),
            }
        }
    }
    keys
}

#[cfg(test)]
mod signing_keys_tests {
    use super::*;

    #[test]
    fn empty_config_yields_an_empty_trust_set() {
        let config = Config::test_with_secret("s");
        assert!(bootstrap_signing_keys(&config).is_empty());
    }

    #[test]
    fn legacy_and_list_entries_merge_deduplicated() {
        let pk_a = "a".repeat(64);
        let mut config = Config::test_with_secret("s");
        config.plugin_signing_key = Some(pk_a.clone());
        config.plugin_signing_keys = Some(format!("ops-1={pk_a},ops-2={}", "b".repeat(64)));
        let keys = bootstrap_signing_keys(&config);
        // Dedup is by KEY ID, not by key material: the same public key
        // under two identities (legacy derived id + a named id) is TWO
        // trust identities (an artifact may cite either).
        assert_eq!(keys.len(), 3);
        assert_eq!(keys[0].key_id, pk_a.chars().take(16).collect::<String>());
        assert_eq!(keys[1].key_id, "ops-1");
        assert_eq!(keys[2].key_id, "ops-2");
    }

    #[test]
    fn malformed_entries_dropped_loudly_without_failing_boot() {
        let mut config = Config::test_with_secret("s");
        config.plugin_signing_keys = Some("ops-bad=zzz,ops-good=".to_string() + &"c".repeat(64));
        let keys = bootstrap_signing_keys(&config);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key_id, "ops-good");
    }

    #[test]
    fn mldsa_trust_key_is_loaded_alongside_ed25519_keys() {
        use plugin_host::mldsa::ML_DSA_65_PUBLIC_KEY_BYTES;
        let ed = "a".repeat(64);
        // A syntactically valid ML-DSA-65 key: canonical_public_key accepts
        // any 1952-byte value here; structural key validation happens at
        // verification time.
        let mldsa = format!("mldsa65:{}", "b".repeat(ML_DSA_65_PUBLIC_KEY_BYTES * 2));
        let mut config = Config::test_with_secret("s");
        config.plugin_signing_keys = Some(format!("ed={ed},pq={mldsa}"));
        let keys = bootstrap_signing_keys(&config);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].public_key, ed);
        assert_eq!(keys[1].key_id, "pq");
        assert_eq!(keys[1].public_key, mldsa);
        assert!(keys[1].is_mldsa65());
    }
}

/// The audit's hex discipline: exactly 64 hex chars = 32 bytes.
fn is_64_hex(v: &str) -> bool {
    v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit())
}

/// EdDSA signing/verification key resolution (threat-model §A4). Both
/// halves come from env (inline PEM or a mounted file); the private key
/// without a public key is a boot refusal, because the process must be
/// able to verify what it issues. Parsing goes through the SAME
/// constructors signing/verification use, so a bad PEM fails at boot
/// with operator copy instead of at the first login.
fn jwt_signing_from_env() -> Result<Option<JwtSigningKey>, String> {
    fn read_key(inline_var: &str, file_var: &str) -> Result<Option<String>, String> {
        let inline = std::env::var(inline_var)
            .ok()
            .filter(|v| !v.trim().is_empty());
        let file = std::env::var(file_var)
            .ok()
            .filter(|v| !v.trim().is_empty());
        match (inline, file) {
            (Some(_), Some(_)) => Err(format!(
                "set EITHER {inline_var} (inline PEM) OR {file_var} (path), not both"
            )),
            (Some(pem), None) => Ok(Some(pem)),
            (None, Some(path)) => {
                let path = path.trim().to_string();
                std::fs::read_to_string(&path)
                    .map(Some)
                    .map_err(|e| format!("{file_var}: cannot read {path}: {e}"))
            }
            (None, None) => Ok(None),
        }
    }

    let private_pem = read_key(
        "MARULA_JWT_EDDSA_PRIVATE_KEY",
        "MARULA_JWT_EDDSA_PRIVATE_KEY_FILE",
    )?;
    let public_pem = read_key(
        "MARULA_JWT_EDDSA_PUBLIC_KEY",
        "MARULA_JWT_EDDSA_PUBLIC_KEY_FILE",
    )?;
    let (private_pem, public_pem) = match (private_pem, public_pem) {
        (None, None) => return Ok(None),
        (Some(_), None) => {
            return Err(
                "MARULA_JWT_EDDSA_PRIVATE_KEY is set without MARULA_JWT_EDDSA_PUBLIC_KEY — \
                 the process must be able to verify the tokens it signs (generate the pair with: \
                 openssl genpkey -algorithm ED25519)"
                    .into(),
            )
        }
        (None, Some(_)) => {
            return Err(
                "MARULA_JWT_EDDSA_PUBLIC_KEY is set without MARULA_JWT_EDDSA_PRIVATE_KEY — \
                 the process must be able to sign the tokens it verifies (generate the pair with: \
                 openssl genpkey -algorithm ED25519)"
                    .into(),
            )
        }
        (Some(private), Some(public)) => (private, public),
    };
    jsonwebtoken::EncodingKey::from_ed_pem(private_pem.as_bytes()).map_err(|e| {
        format!("MARULA_JWT_EDDSA_PRIVATE_KEY is not a valid Ed25519 PKCS#8 PEM: {e}")
    })?;
    jsonwebtoken::DecodingKey::from_ed_pem(public_pem.as_bytes()).map_err(|e| {
        format!("MARULA_JWT_EDDSA_PUBLIC_KEY is not a valid Ed25519 public-key PEM: {e}")
    })?;
    let kid = std::env::var("MARULA_JWT_KID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "m1".into());
    Ok(Some(JwtSigningKey {
        private_pem,
        public_pem,
        kid,
    }))
}

/// Single source of truth for the dev fallback derivation lives in
/// core-db::demo (the CLI seeder must derive the SAME key or the demo
/// secrets it seals are unopenable by this API).
/// Parses a pool-ceiling env var (Wave 49 lane R1).
///
/// Fail-closed on a present-but-invalid value: a wrong pool size is a
/// capacity incident, not a cosmetic one, so garbage refuses boot rather
/// than silently reverting to the default.
fn parse_pool_max(var: &str, default: u32) -> Result<u32, String> {
    parse_pool_max_value(std::env::var(var).ok(), default, var)
}

fn parse_pool_max_value(raw: Option<String>, default: u32, var: &str) -> Result<u32, String> {
    match raw {
        None => Ok(default),
        Some(v) => match v.trim().parse::<u32>() {
            Ok(n) if (1..=1024).contains(&n) => Ok(n),
            Ok(n) => Err(format!("{var} must be between 1 and 1024 (got {n})")),
            Err(_) => Err(format!("{var} must be a positive integer (got {v:?})")),
        },
    }
}

/// Parses the statement-cache capacity (Wave 52 lane P9).
///
/// Unlike a pool ceiling, ZERO is a meaningful value here — it is the
/// pooler-safe default — so the floor is 0, not 1. The ceiling is sqlx's own
/// order of magnitude, not a capacity decision: a cache above a few hundred
/// statements per connection costs memory on both sides and is not what a
/// pooler deployment wants anyway.
fn parse_statement_cache(var: &str) -> Result<u32, String> {
    parse_statement_cache_value(std::env::var(var).ok(), var)
}

fn parse_statement_cache_value(raw: Option<String>, var: &str) -> Result<u32, String> {
    match raw {
        None => Ok(core_db::DEFAULT_STATEMENT_CACHE_CAPACITY),
        Some(v) => match v.trim().parse::<u32>() {
            Ok(n) if n <= 4096 => Ok(n),
            Ok(n) => Err(format!("{var} must be between 0 and 4096 (got {n})")),
            Err(_) => Err(format!("{var} must be a non-negative integer (got {v:?})")),
        },
    }
}

/// Parses a bounded count/seconds knob. Fail-closed on a present-but-invalid
/// value, the same posture `parse_pool_max` takes: a wrong cache ceiling is a
/// capacity decision, not a cosmetic one.
fn parse_bounded_u64(var: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    match std::env::var(var) {
        Err(_) => Ok(default),
        Ok(v) => match v.trim().parse::<u64>() {
            Ok(n) if (min..=max).contains(&n) => Ok(n),
            Ok(n) => Err(format!("{var} must be between {min} and {max} (got {n})")),
            Err(_) => Err(format!("{var} must be an integer (got {v:?})")),
        },
    }
}

fn derive_dev_key(jwt_secret: &str) -> SecretKey {
    SecretKey::new(core_db::demo::derive_dev_seal_key(jwt_secret))
}

#[cfg(test)]
impl Config {
    /// Deterministic config for unit tests (no env reads).
    pub fn test_with_secret(secret: &str) -> Self {
        Self {
            database_url: String::new(),
            listen_database_url: None,
            reporting_database_url: None,
            redis_url: String::new(),
            bind_addr: String::new(),
            jwt_secret: secret.to_string(),
            jwt_signing: None,
            access_ttl_secs: 900,
            refresh_ttl_secs: 86_400,
            cors_origin: None,
            secret_key: derive_dev_key(secret),
            mfa_pending_ttl_secs: 300,
            webauthn_rp_id: "localhost".into(),
            webauthn_rp_origin: "http://localhost:3000".into(),
            public_base_url: "http://localhost:8080".into(),
            web_base_url: "http://localhost:3000".into(),
            email_inbound_hmac_secret: std::env::var("EMAIL_INBOUND_HMAC_SECRET").ok(),
            email_internal_token: std::env::var("EMAIL_INTERNAL_TOKEN").ok(),
            // A unit fixture never boots, so no seam precondition applies to it;
            // the profile decision is made by the constructors above.
            serves_machine_seam: false,
            email_transport: TransportKind::parse(
                &std::env::var("EMAIL_TRANSPORT").unwrap_or_default(),
                TransportCredentials {
                    smtp: smtp_from_env(),
                    postmark: postmark_from_env(),
                    ses: ses_from_env(),
                },
            ),
            email_scan_clamd_addr: match std::env::var("EMAIL_SCAN").as_deref() {
                Ok("clamd") => {
                    Some(std::env::var("CLAMD_ADDR").unwrap_or_else(|_| "127.0.0.1:3310".into()))
                }
                _ => None,
            },
            email_from_address: std::env::var("EMAIL_FROM_ADDRESS")
                .unwrap_or_else(|_| "support@marula.local".into()),
            email_from_name: std::env::var("EMAIL_FROM_NAME").ok(),
            internal_token: std::env::var("MARULA_INTERNAL_TOKEN").ok(),
            object_store: object_store_from_env(),
            max_upload_bytes: std::env::var("MARULA_MAX_UPLOAD_MB")
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .map(|mb| mb * 1024 * 1024)
                .unwrap_or(core_domain::attachments::DEFAULT_MAX_UPLOAD_BYTES),
            // Read from env like the rest of this fixture, so a test that
            // sets the bound sees it.
            auth_hash_max_concurrency: std::env::var("MARULA_AUTH_HASH_MAX_CONCURRENCY")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|n| (0..=256).contains(n))
                .map(|n| {
                    if n == 0 {
                        crate::auth::hash_gate::default_slots()
                    } else {
                        usize::try_from(n)
                            .unwrap_or_else(|_| crate::auth::hash_gate::default_slots())
                    }
                })
                .unwrap_or_else(crate::auth::hash_gate::default_slots),
            auth_hash_queue_wait_ms: std::env::var("MARULA_AUTH_HASH_QUEUE_WAIT_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(crate::auth::hash_gate::DEFAULT_QUEUE_WAIT_MS),
            db_pool_max: core_db::DEFAULT_POOL_MAX,
            reporting_pool_max: crate::state::DEFAULT_REPORTING_POOL_MAX,
            statement_cache_capacity: core_db::DEFAULT_STATEMENT_CACHE_CAPACITY,
            ref_cache_ttl_secs: crate::cache::DEFAULT_TTL_SECS,
            ref_cache_max_entries: crate::cache::DEFAULT_MAX_ENTRIES as u32,
            all_in_one: false,
            worker_database_url: None,
            worker_bind_addr: "0.0.0.0:8082".into(),
            migration_rate_limit_per_min: 600,
            dispatch_rate_limit_per_min: 600,
            scheduling_links_rate_limit_per_min: 60,
            vault_write_budget_per_min: 600,
            vault_bulk_rows_per_sec: 50,
            plugin_signing_key: None,
            plugin_signing_keys: None,
            dev_tools: false,
            tls_status_file: None,
            tls_issuer_mode: TlsIssuerMode::External,
            routing: RoutingChoice::None,
            trusted_proxies: crate::client_ip::TrustedProxies::from_env(),
            // Resolved from env like the rest of this test fixture, so a test
            // that exercises an override sees it.
            retry: core_domain::retry::RetryMatrix::from_lookup(|key| std::env::var(key).ok()),
            // The shipped model, not an env read: a unit test must not depend
            // on which tier the machine running it was configured for.
            embedding: shipped_embedding().0,
            embedding_host: shipped_embedding().1,
            embedding_api_key: None,
            retrieval: core_domain::retrieval::RetrievalMode::Exact,
        }
    }
}

fn smtp_from_env() -> Option<SmtpCredentials> {
    let host = std::env::var("SMTP_HOST").ok()?;
    let port = std::env::var("SMTP_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(25);
    let tls = SmtpTlsConfig {
        mode: SmtpTlsMode::parse(std::env::var("SMTP_TLS_MODE").ok().as_deref()),
        ca_file: std::env::var("SMTP_TLS_CA")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
    };
    Some(SmtpCredentials {
        host,
        port,
        username: std::env::var("SMTP_USERNAME").ok(),
        password: std::env::var("SMTP_PASSWORD").ok(),
        tls,
    })
}

fn postmark_from_env() -> Option<(String, String)> {
    let token = std::env::var("POSTMARK_SERVER_TOKEN").ok()?;
    Some((
        token,
        std::env::var("POSTMARK_BASE_URL").unwrap_or_else(|_| "https://api.postmarkapp.com".into()),
    ))
}

/// SES v2 credentials, or `None` when the pair is incomplete.
///
/// BOTH the key id and the secret are required, and a half-configured SES
/// resolves to `None` (which `TransportKind::parse` turns into none-mode)
/// rather than to a partially-signed adapter. An access key id with no
/// secret cannot sign anything, and an adapter that 403s on every send is a
/// worse outcome than one that keeps the mail queued and says why.
fn ses_from_env() -> Option<(String, String, String, Option<String>)> {
    let access_key_id = std::env::var("AWS_SES_ACCESS_KEY_ID").ok()?;
    let secret_access_key = std::env::var("AWS_SES_SECRET_ACCESS_KEY").ok()?;
    if access_key_id.trim().is_empty() || secret_access_key.trim().is_empty() {
        return None;
    }
    // Region is part of the endpoint, not a preference, so it has a default
    // rather than being optional: a missing region that defaulted to
    // "whatever" would send to the wrong data centre.
    let region = std::env::var("AWS_SES_REGION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "eu-west-1".into());
    // Optional override for a VPC endpoint or a local capture server.
    let endpoint = std::env::var("AWS_SES_ENDPOINT")
        .ok()
        .filter(|v| !v.trim().is_empty());
    Some((access_key_id, secret_access_key, region, endpoint))
}
#[cfg(test)]
mod hardening_tests {
    use super::*;

    /// The from_env probes mutate the process env: serialized + restored
    /// here so parallel tests stay deterministic.
    static ENV_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

    struct CleanEnv {
        state: Vec<(String, Option<String>)>,
        _held: std::sync::MutexGuard<'static, ()>,
    }

    impl CleanEnv {
        /// Holds the env-mutation lock for the WHOLE test body, then
        /// restores every snapped variable on drop (parallel safety).
        fn snapshot() -> Self {
            let mutex = ENV_MUTEX.get_or_init(|| std::sync::Mutex::new(()));
            let _held = mutex.lock().unwrap();
            let mut state = Vec::new();
            for key in [
                "JWT_SECRET",
                "MARULA_SECRET_KEY",
                "MARULA_SECRET_KEY_PREVIOUS",
                "MARULA_DEV_TOOLS",
                "MARULA_JWT_EDDSA_PRIVATE_KEY",
                "MARULA_JWT_EDDSA_PRIVATE_KEY_FILE",
                "MARULA_JWT_EDDSA_PUBLIC_KEY",
                "MARULA_JWT_EDDSA_PUBLIC_KEY_FILE",
                "MARULA_JWT_KID",
                // The embedding selection is read from the environment at
                // boot, so the floor-refusal test below must restore it too.
                "MARULA_EMBEDDING_TIER",
                "MARULA_EMBEDDING_MODEL",
                "MARULA_EMBEDDING_PROVIDER",
                "MARULA_EMBEDDING_API_KEY",
                "MARULA_EMBEDDING_CUSTOM_MODELS",
                "MARULA_HOST_MEMORY_MB",
                // The retrieval mode is resolved at boot too, so a test that
                // sets a bad token must not leak it into the next one.
                "MARULA_RETRIEVAL_MODE",
                // The machine seam refuses boot without this, so a value from
                // the developer's shell must not decide a test's outcome.
                "EMAIL_INTERNAL_TOKEN",
                // The transport gate reads these at boot. A value exported in
                // the developer's shell must not decide whether a boot test
                // expects a plaintext URL to be refused.
                "DATABASE_URL",
                "MARULA_LISTEN_DATABASE_URL",
                "MARULA_REPORTING_DATABASE_URL",
                "MARULA_WORKER_DATABASE_URL",
                "REDIS_URL",
                "OBJECT_STORE",
                "S3_ENDPOINT",
                "MARULA_S3_SSL",
                "MARULA_S3_TLS_CA",
                "MARULA_REQUIRE_TRANSPORT_TLS",
                "EMAIL_TRANSPORT",
                "SMTP_HOST",
                "SMTP_PORT",
                "SMTP_USERNAME",
                "SMTP_PASSWORD",
                "SMTP_TLS_MODE",
                "SMTP_TLS_CA",
                "MARULA_HTTP_TLS",
                "MARULA_TLS_STATUS_DIR",
                "MARULA_TLS_STATUS_FILE",
                "MARULA_TLS_DIR",
                "MARULA_TLS_ISSUER",
                "WORKER_INTERNAL_URL",
                "OLLAMA_BASE_URL",
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                "MARULA_INTERNAL_TOKEN",
                "MARULA_ALL_IN_ONE",
            ] {
                state.push((key.to_string(), std::env::var(key).ok()));
            }
            CleanEnv { state, _held }
        }
    }

    impl Drop for CleanEnv {
        fn drop(&mut self) {
            for (key, value) in &self.state {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn is_64_hex_is_what_the_hard_gate_uses() {
        assert!(!is_64_hex("a".repeat(32).as_str()));
        assert!(is_64_hex("f".repeat(64).as_str()));
        assert!(!is_64_hex("0".repeat(63).as_str()));
        assert!(!is_64_hex("z".repeat(64).as_str()));
    }

    #[test]
    fn production_boot_fails_closed_without_jwt_secret() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("JWT_SECRET");
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::remove_var("MARULA_SECRET_KEY");
        let err = Config::from_env().expect_err("production boot must hard-fail");
        assert!(
            err.contains("JWT_SECRET"),
            "operator copy names the variable: {err}"
        );
    }

    #[test]
    fn production_boot_fails_closed_on_short_jwt_secret() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "short");
        std::env::remove_var("MARULA_DEV_TOOLS");
        let err = Config::from_env().expect_err("short secret must fail");
        assert!(
            err.contains("64 hex"),
            "operator copy names the discipline: {err}"
        );
    }

    #[test]
    fn production_boot_requires_explicit_secret_key() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::remove_var("MARULA_SECRET_KEY");
        std::env::remove_var("MARULA_DEV_TOOLS");
        let err = Config::from_env().expect_err("missing secret key must fail");
        assert!(
            err.contains("MARULA_SECRET_KEY"),
            "operator copy names the variable: {err}"
        );
    }

    #[test]
    fn secret_key_ring_parses_and_validates_previous_keys() {
        let active = "ab".repeat(32);
        let old = "cd".repeat(32);
        let ring = SecretKey::from_hex(&active, Some(&format!("{old}, {old}")))
            .expect("active plus previous keys parse");
        assert_eq!(*ring.active_key(), [0xab; 32]);
        assert_eq!(ring.previous_keys(), &[[0xcd; 32], [0xcd; 32]]);
        assert!(SecretKey::from_hex(&active, None)
            .expect("no previous keys")
            .previous_keys()
            .is_empty());
        assert!(SecretKey::from_hex(&active, Some("  "))
            .expect("blank previous list is none")
            .previous_keys()
            .is_empty());
        for bad in [
            "short",
            &"z".repeat(64),
            &format!("{old},"),
            &format!("{old},,"),
        ] {
            let error = SecretKey::from_hex(&active, Some(bad))
                .expect_err("malformed previous list must refuse");
            assert!(error.contains("MARULA_SECRET_KEY_PREVIOUS"), "{error}");
        }
        let error = SecretKey::from_hex("not-hex", None).expect_err("bad active key");
        assert!(error.contains("MARULA_SECRET_KEY"), "{error}");
    }

    #[test]
    fn production_boot_loads_previous_keys_and_refuses_malformed_ones() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::set_var(
            "MARULA_SECRET_KEY_PREVIOUS",
            format!("{}, {}", "b".repeat(64), "c".repeat(64)),
        );
        let cfg = Config::from_env().expect("valid previous keys boot");
        assert_eq!(*cfg.secret_key.active_key(), [0xaa; 32]);
        assert_eq!(cfg.secret_key.previous_keys(), &[[0xbb; 32], [0xcc; 32]]);

        std::env::set_var("MARULA_SECRET_KEY_PREVIOUS", "not-hex");
        let err = Config::from_env().expect_err("malformed previous must refuse boot");
        assert!(err.contains("MARULA_SECRET_KEY_PREVIOUS"), "{err}");

        std::env::set_var("MARULA_SECRET_KEY_PREVIOUS", format!("{},", "b".repeat(64)));
        let err = Config::from_env().expect_err("trailing comma must refuse boot");
        assert!(err.contains("MARULA_SECRET_KEY_PREVIOUS"), "{err}");

        std::env::remove_var("MARULA_SECRET_KEY_PREVIOUS");
        let cfg = Config::from_env().expect("unset previous keeps the old posture");
        assert!(cfg.secret_key.previous_keys().is_empty());
    }

    #[test]
    fn the_transport_flag_refuses_a_plaintext_database_url_at_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:sup3rsecret@postgres:5432/marula",
        );
        std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");

        let error = Config::from_env().expect_err("a plaintext URL must refuse boot");
        assert!(error.contains("MARULA_REQUIRE_TRANSPORT_TLS"), "{error}");
        assert!(error.contains("DATABASE_URL"), "{error}");
        assert!(error.contains("postgres:5432"), "{error}");
        assert!(
            !error.contains("sup3rsecret"),
            "the refusal must not carry the credential: {error}"
        );
    }

    #[test]
    fn the_transport_flag_refuses_a_plaintext_redis_url_at_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
        );
        std::env::set_var("REDIS_URL", "redis://:redissecret@redis:6379/0");
        std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");

        let error = Config::from_env().expect_err("a plaintext Valkey URL must refuse boot");
        assert!(error.contains("REDIS_URL"), "{error}");
        assert!(error.contains("redis:6379"), "{error}");
        assert!(!error.contains("redissecret"), "{error}");
    }

    #[test]
    fn the_transport_flag_refuses_a_plaintext_reporting_replica_url() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
        );
        std::env::set_var(
            "MARULA_REPORTING_DATABASE_URL",
            "postgres://marula_app:replicasecret@replica:5432/marula",
        );
        std::env::set_var("REDIS_URL", "rediss://redis:6380/0");
        std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");

        let error = Config::from_env().expect_err("a plaintext replica URL must refuse boot");
        assert!(error.contains("MARULA_REPORTING_DATABASE_URL"), "{error}");
        assert!(error.contains("replica:5432"), "{error}");
        assert!(!error.contains("replicasecret"), "{error}");
    }

    #[test]
    fn a_reporting_replica_url_must_name_the_app_role() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::remove_var("MARULA_REQUIRE_TRANSPORT_TLS");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
        );
        std::env::set_var(
            "MARULA_REPORTING_DATABASE_URL",
            "postgres://marula:ownersecret@replica:5432/marula",
        );

        let error = Config::from_env().expect_err("a reporting replica must use the app role");
        assert!(error.contains("MARULA_REPORTING_DATABASE_URL"), "{error}");
        assert!(error.contains("marula_app"), "{error}");
        assert!(!error.contains("ownersecret"), "{error}");

        std::env::set_var(
            "MARULA_REPORTING_DATABASE_URL",
            "postgres://marula_app:replicasecret@replica:5432/marula",
        );
        Config::from_env().expect("an app-role reporting URL boots");
    }

    #[test]
    fn the_transport_flag_refuses_a_plaintext_s3_endpoint_at_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
        );
        std::env::set_var("REDIS_URL", "rediss://:redissecret@redis:6380/0");
        std::env::set_var("OBJECT_STORE", "s3");
        std::env::set_var("MARULA_S3_SSL", "on");
        std::env::set_var("S3_ENDPOINT", "http://s3secret:secret@garage:3900");
        std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");

        let error = Config::from_env().expect_err("a plaintext S3 endpoint must refuse boot");
        assert!(error.contains("S3_ENDPOINT"), "{error}");
        assert!(error.contains("garage:3900"), "{error}");
        assert!(!error.contains("s3secret"), "{error}");
        std::env::set_var("S3_ENDPOINT", "https://garage:3900");
        Config::from_env().expect("an HTTPS S3 endpoint boots");

        // Legacy install: S3 switch absent, so the plaintext endpoint still
        // boots until the upgrade turns the S3 terminator on.
        std::env::remove_var("MARULA_S3_SSL");
        std::env::set_var("S3_ENDPOINT", "http://garage:3900");
        Config::from_env().expect("legacy S3 install keeps booting");
    }

    #[test]
    fn the_transport_flag_refuses_a_plaintext_smtp_transport_at_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
        );
        std::env::set_var("REDIS_URL", "rediss://redis:6380/0");
        std::env::set_var("EMAIL_TRANSPORT", "smtp");
        std::env::set_var("SMTP_HOST", "smtp.internal");
        std::env::set_var("SMTP_PORT", "587");
        std::env::set_var("SMTP_PASSWORD", "smtpsecret");
        std::env::remove_var("SMTP_TLS_MODE");
        std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");

        let error = Config::from_env().expect_err("plaintext SMTP must refuse boot");
        assert!(error.contains("MARULA_REQUIRE_TRANSPORT_TLS"), "{error}");
        assert!(error.contains("SMTP_TLS_MODE"), "{error}");
        assert!(error.contains("smtp.internal"), "{error}");
        assert!(!error.contains("smtpsecret"), "{error}");

        std::env::set_var("SMTP_TLS_MODE", "startls");
        let error = Config::from_env().expect_err("an unrecognised SMTP_TLS_MODE must refuse boot");
        assert!(error.contains("SMTP_TLS_MODE=startls"), "{error}");
        assert!(error.contains("not a recognised mode"), "{error}");

        std::env::set_var("SMTP_TLS_MODE", "starttls");
        Config::from_env().expect("starttls satisfies the transport posture");
    }

    #[test]
    fn the_http_switch_refuses_a_plaintext_internal_http_seam_at_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "a".repeat(64));
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "test-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "test-internal-token");
        std::env::remove_var("MARULA_ALL_IN_ONE");
        std::env::remove_var("MARULA_WORKER_DATABASE_URL");
        std::env::remove_var("MARULA_LISTEN_DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
        );
        std::env::set_var("REDIS_URL", "rediss://redis:6380/0");
        std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");
        std::env::set_var("MARULA_HTTP_TLS", "on");
        std::env::remove_var("OLLAMA_BASE_URL");
        std::env::remove_var("OTEL_EXPORTER_OTLP_ENDPOINT");
        std::env::set_var("WORKER_INTERNAL_URL", "http://u:sup3rsecret@worker:8082");

        let error = Config::from_env().expect_err("a plaintext worker URL must refuse boot");
        assert!(error.contains("WORKER_INTERNAL_URL"), "{error}");
        assert!(error.contains("worker:8082"), "{error}");
        assert!(!error.contains("sup3rsecret"), "{error}");

        // Legacy install: switch absent, so the plaintext internal default
        // still boots until the upgrade turns the seam on.
        std::env::remove_var("MARULA_HTTP_TLS");
        Config::from_env().expect("legacy install keeps booting");

        // An omitted OLLAMA_BASE_URL resolves to the Ollama consumer's
        // localhost default, so the HTTP gate refuses it rather than skip.
        // Select the provider explicitly so a developer's exported value does
        // not decide the test's outcome.
        std::env::set_var("MARULA_HTTP_TLS", "on");
        std::env::set_var("MARULA_EMBEDDING_PROVIDER", "ollama");
        std::env::set_var("WORKER_INTERNAL_URL", "https://worker-tls:8443");
        let error = Config::from_env().expect_err("the default Ollama endpoint is plaintext");
        assert!(error.contains("OLLAMA_BASE_URL"), "{error}");
        assert!(error.contains("localhost:11434"), "{error}");

        // A cloud embedding provider does not close the per-org chat or
        // transcription Ollama credential path; the default stays refused.
        std::env::set_var("MARULA_EMBEDDING_PROVIDER", "openai");
        std::env::set_var("MARULA_EMBEDDING_API_KEY", "test-embedding-key");
        let error = Config::from_env().expect_err("the Ollama default covers every consumer");
        assert!(error.contains("OLLAMA_BASE_URL"), "{error}");

        std::env::set_var("OLLAMA_BASE_URL", "https://ollama-tls:8443");
        Config::from_env().expect("HTTPS worker and Ollama URLs boot");
    }

    #[test]
    fn dev_profile_keeps_the_explicit_fallback() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("JWT_SECRET");
        std::env::remove_var("MARULA_SECRET_KEY");
        std::env::set_var("MARULA_DEV_TOOLS", "1");
        let cfg = Config::from_env().expect("dev profile boots");
        assert_eq!(cfg.jwt_secret, Config::DEV_JWT_SECRET);
    }

    #[test]
    fn test_alias_keeps_the_explicit_dev_fallback_even_without_dev_tools() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("JWT_SECRET");
        std::env::remove_var("MARULA_SECRET_KEY");
        std::env::remove_var("MARULA_DEV_TOOLS");
        let cfg = Config::from_env_allow_dev_fallback().expect("test alias boots");
        assert_eq!(cfg.jwt_secret, Config::DEV_JWT_SECRET);
    }

    /// The floor refusal is the boot path's, and its wording is the operator's
    /// only clue: it has to name the model, the tier, both numbers and the two
    /// levers that fix the situation (Wave 52 lane R14).
    #[test]
    fn the_boot_refuses_a_model_this_host_cannot_host_and_names_the_numbers() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("MARULA_EMBEDDING_TIER", "advanced");
        std::env::set_var("MARULA_HOST_MEMORY_MB", "512");
        std::env::remove_var("MARULA_EMBEDDING_MODEL");
        let err = Config::from_env().expect_err("512 MB cannot host the multimodal build");
        assert!(
            err.contains("embeddinggemma-2:740m-q8_0")
                && err.contains("needs at least 4 cores and 2048 MB of RAM (tier `advanced`)"),
            "the refusal names the model, the tier and both requirements: {err}"
        );
        assert!(
            err.contains("512 MB") && err.contains("MARULA_EMBEDDING_TIER"),
            "the refusal names what the host offers and the lever that fixes it: {err}"
        );
        assert!(
            err.contains("MARULA_EMBEDDING_PROVIDER=openai"),
            "the cloud escape hatch is named too: {err}"
        );
    }

    /// The retrieval mode is a deployment lever, so the boot path has to do two
    /// things with it (Wave 52 lane R15): take a valid token, and refuse a typo
    /// by listing the tokens. Resolving a typo to `exact` would put a
    /// deployment on the slow scan while its operator believed an index was
    /// answering. Satisfiability is not tested here — it is a database fact
    /// (`crates/core-db/tests/retrieval_mode_queries.rs`); this is only the
    /// resolve-from-environment contract.
    #[test]
    fn the_retrieval_lever_resolves_known_tokens_and_refuses_a_typo() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::remove_var("MARULA_DEV_TOOLS");
        // Satisfies the machine-seam preconditions so the success arms below
        // fail only on the lever this test is about.
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "r15-test-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "r15-test-bearer");

        std::env::remove_var("MARULA_RETRIEVAL_MODE");
        let cfg = Config::from_env().expect("unset means exact");
        assert_eq!(cfg.retrieval, core_domain::retrieval::RetrievalMode::Exact);

        for mode in core_domain::retrieval::RetrievalMode::ALL {
            std::env::set_var("MARULA_RETRIEVAL_MODE", mode.as_str());
            let cfg = Config::from_env().expect("a known token boots");
            assert_eq!(cfg.retrieval, mode, "the lever selects {}", mode.as_str());
        }

        std::env::set_var("MARULA_RETRIEVAL_MODE", "iterativ");
        let err = Config::from_env().expect_err("a typo must refuse boot");
        assert!(
            err.contains("MARULA_RETRIEVAL_MODE") && err.contains("iterativ"),
            "the refusal names the lever and the token: {err}"
        );
        assert!(
            err.contains("exact") && err.contains("iterative") && err.contains("index"),
            "the refusal lists the tokens that would have worked: {err}"
        );
    }

    // --- EdDSA signing upgrade env contract (Wave 34 lane 6) -------------

    #[test]
    fn eddsa_private_key_without_public_key_refuses_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::set_var("MARULA_JWT_EDDSA_PRIVATE_KEY", "not-a-pem");
        std::env::remove_var("MARULA_JWT_EDDSA_PUBLIC_KEY");
        std::env::remove_var("MARULA_JWT_EDDSA_PUBLIC_KEY_FILE");
        let err = Config::from_env().expect_err("private without public must refuse");
        assert!(
            err.contains("MARULA_JWT_EDDSA_PUBLIC_KEY"),
            "operator copy names the missing variable: {err}"
        );
    }

    #[test]
    fn eddsa_public_key_without_private_key_refuses_boot() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::set_var("MARULA_JWT_EDDSA_PUBLIC_KEY", "not-a-pem");
        std::env::remove_var("MARULA_JWT_EDDSA_PRIVATE_KEY");
        std::env::remove_var("MARULA_JWT_EDDSA_PRIVATE_KEY_FILE");
        let err = Config::from_env().expect_err("public without private must refuse");
        assert!(
            err.contains("MARULA_JWT_EDDSA_PRIVATE_KEY"),
            "operator copy names the missing variable: {err}"
        );
    }

    #[test]
    fn eddsa_malformed_private_pem_refuses_boot_with_the_variable_name() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::set_var("MARULA_JWT_EDDSA_PRIVATE_KEY", "not-a-pem");
        std::env::set_var("MARULA_JWT_EDDSA_PUBLIC_KEY", "not-a-pem");
        let err = Config::from_env().expect_err("malformed PEM must refuse");
        assert!(
            err.contains("MARULA_JWT_EDDSA_PRIVATE_KEY"),
            "operator copy names the malformed variable: {err}"
        );
    }

    // --- machine seam (Wave 54, lane S3d) --------------------------------

    /// A production env that satisfies every other secret, so the only thing
    /// a boot can fail on is the machine-seam tokens.
    fn production_env_without_the_seam_token() -> CleanEnv {
        let guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::remove_var("EMAIL_INTERNAL_TOKEN");
        std::env::remove_var("MARULA_INTERNAL_TOKEN");
        guard
    }

    /// A deployment that serves the seam without a token looks healthy and
    /// does nothing: every worker report and every effect is a `404`. The
    /// boot refuses instead, and the copy names the variable and the fallout.
    #[test]
    fn production_boot_refuses_the_machine_seam_without_a_token() {
        let _guard = production_env_without_the_seam_token();
        let err = Config::from_env().expect_err("no token means no seam");
        assert!(
            err.contains("EMAIL_INTERNAL_TOKEN") && err.contains("/api/internal/*"),
            "operator copy names the variable and the seam: {err}"
        );
    }

    /// `EMAIL_INTERNAL_TOKEN=` (blank) is the shape a deployment file produces
    /// when a value is missing. Byte-compared against a missing header it used
    /// to MATCH, so blank counts as absent and refuses boot.
    #[test]
    fn a_blank_seam_token_is_absent_and_refuses_boot() {
        let _guard = production_env_without_the_seam_token();
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "   ");
        let err = Config::from_env().expect_err("blank is not a token");
        assert!(err.contains("EMAIL_INTERNAL_TOKEN"), "got: {err}");
    }

    /// `MARULA_INTERNAL_TOKEN` is the bearer half of the same seam, and a
    /// deployment that sets only the email token leaves SLA, automation,
    /// webhook, dedupe and workflow-node calls answering `404`. Boot refuses
    /// and names the bearer variable.
    #[test]
    fn production_boot_refuses_the_bearer_half_of_the_machine_seam() {
        let _guard = production_env_without_the_seam_token();
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "shared-email-token");
        let err = Config::from_env().expect_err("no bearer means no bearer surfaces");
        assert!(
            err.contains("MARULA_INTERNAL_TOKEN") && err.contains("/api/internal/*"),
            "operator copy names the variable and the seam: {err}"
        );
    }

    /// ``MARULA_INTERNAL_TOKEN=`` is the shape a deployment file produces when
    /// a value is missing, and a blank expectation would authorize a bare
    /// `Authorization: Bearer ` header. Blank counts as absent.
    #[test]
    fn a_blank_bearer_token_is_absent_and_refuses_boot() {
        let _guard = production_env_without_the_seam_token();
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "shared-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "   ");
        let err = Config::from_env().expect_err("blank is not a token");
        assert!(err.contains("MARULA_INTERNAL_TOKEN"), "got: {err}");
    }

    /// The present-token path: real values boot and reach the handlers.
    #[test]
    fn a_configured_seam_token_passes_the_boot_check() {
        let _guard = production_env_without_the_seam_token();
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "shared-seam-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "shared-bearer-token");
        let cfg = Config::from_env().expect("a present token boots");
        assert!(cfg.serves_machine_seam);
        assert_eq!(
            cfg.email_internal_token.as_deref(),
            Some("shared-seam-token")
        );
        assert_eq!(cfg.internal_token.as_deref(), Some("shared-bearer-token"));
        assert!(cfg.validate_machine_seam().is_ok());
    }

    /// The desktop local profile is the one profile that does NOT serve the
    /// seam: no worker loop calls it and every integration is off by design,
    /// so the missing token is not a fault and must not block the demo.
    #[test]
    fn the_desktop_local_profile_does_not_serve_the_machine_seam() {
        let cfg = Config::from_local(
            "postgres://marula_app@127.0.0.1:5432/marula".into(),
            8080,
            std::path::PathBuf::from("./objects"),
        );
        assert!(!cfg.serves_machine_seam);
        assert!(cfg.email_internal_token.is_none());
        assert!(
            cfg.validate_machine_seam().is_ok(),
            "a profile with no worker to call the seam is not required to carry its token"
        );
    }

    /// The dev fallback the rest of this file already uses: the explicit dev
    /// marker takes the compose defaults for BOTH seam tokens, so local
    /// development keeps booting (and the API and worker still agree on one
    /// value).
    #[test]
    fn the_dev_marker_keeps_the_documented_seam_fallback() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("JWT_SECRET");
        std::env::remove_var("MARULA_SECRET_KEY");
        std::env::remove_var("EMAIL_INTERNAL_TOKEN");
        std::env::remove_var("MARULA_INTERNAL_TOKEN");
        std::env::set_var("MARULA_DEV_TOOLS", "1");
        let cfg = Config::from_env().expect("dev profile boots");
        assert_eq!(
            cfg.email_internal_token.as_deref(),
            Some(Config::DEV_EMAIL_INTERNAL_TOKEN)
        );
        assert_eq!(
            cfg.internal_token.as_deref(),
            Some(Config::DEV_INTERNAL_TOKEN)
        );
        assert!(cfg.validate_machine_seam().is_ok());
    }

    /// The egress loopback allowance needs BOTH locks (F64). A release build
    /// refuses with the dev marker set in the process environment — the case a
    /// debug test binary cannot otherwise observe, because `cfg!` is decided at
    /// compile time — and a debug build refuses every value that is not
    /// exactly `1`.
    ///
    /// The environment is read by the TEST and passed to the pure constructor,
    /// so the constructor stays free of environment reads and the assertion is
    /// about the decision rather than about the harness.
    #[test]
    fn a_release_build_refuses_loopback_even_with_the_dev_marker_in_the_environment() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("MARULA_DEV_TOOLS", "1");
        let marker = std::env::var("MARULA_DEV_TOOLS").ok();
        assert_eq!(
            marker.as_deref(),
            Some("1"),
            "the marker really is set in this process"
        );

        assert!(
            !Config::dev_allow_loopback(true, marker.as_deref()),
            "a release build must refuse a loopback fetch with MARULA_DEV_TOOLS=1 set"
        );
        assert!(
            Config::dev_allow_loopback(false, marker.as_deref()),
            "a debug build with the marker is the one admitted case"
        );

        std::env::remove_var("MARULA_DEV_TOOLS");
        assert!(
            !Config::dev_allow_loopback(false, None),
            "the debug build alone is not enough"
        );
        for value in ["0", "", "true", "yes", " 1"] {
            assert!(
                !Config::dev_allow_loopback(false, Some(value)),
                "{value:?} is not the dev marker"
            );
        }
    }

    /// `egress_policy` is the profile question, not the marker alone: the test
    /// alias and the desktop local profile both turn on `dev_tools` without the
    /// marker, and neither may hand out the allowance.
    #[test]
    fn the_egress_policy_needs_the_dev_surface_and_the_marker() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_DEV_TOOLS");
        let mut cfg = Config::test_with_secret("egress-policy-test");

        cfg.dev_tools = false;
        std::env::set_var("MARULA_DEV_TOOLS", "1");
        assert_eq!(
            cfg.egress_policy(),
            core_domain::egress::AddressPolicy::PublicOnly,
            "the marker without the dev surface is not enough"
        );

        cfg.dev_tools = true;
        std::env::remove_var("MARULA_DEV_TOOLS");
        assert_eq!(
            cfg.egress_policy(),
            core_domain::egress::AddressPolicy::PublicOnly,
            "the dev surface without the marker is not enough"
        );

        std::env::set_var("MARULA_DEV_TOOLS", "1");
        assert_eq!(
            cfg.egress_policy(),
            core_domain::egress::AddressPolicy::DevLoopback,
            "both locks in a debug test binary is the admitted case"
        );
    }

    /// The profile table (ADR 0005 amendment 2026-10-25, extended to the
    /// bearer half in Wave 55). The dev surface and the seam are decisions of
    /// the PROFILE, not of an operator's environment: production serves no dev
    /// route and serves the seam with real tokens; the dev marker keeps the
    /// whole local test app; the desktop local profile follows the build
    /// posture and serves no seam either way.
    #[test]
    fn the_three_profiles_agree_on_the_dev_surface_and_both_seam_tokens() {
        let _guard = CleanEnv::snapshot();
        std::env::set_var("JWT_SECRET", "f".repeat(64));
        std::env::set_var("MARULA_SECRET_KEY", "e".repeat(64));
        std::env::remove_var("MARULA_DEV_TOOLS");
        std::env::set_var("EMAIL_INTERNAL_TOKEN", "prod-email-token");
        std::env::set_var("MARULA_INTERNAL_TOKEN", "prod-bearer-token");

        let production = Config::from_env().expect("production env boots");
        assert!(!production.dev_tools, "production exposes no dev surface");
        assert!(production.serves_machine_seam);
        assert_eq!(
            production.email_internal_token.as_deref(),
            Some("prod-email-token")
        );
        assert_eq!(
            production.internal_token.as_deref(),
            Some("prod-bearer-token")
        );

        std::env::set_var("MARULA_DEV_TOOLS", "1");
        std::env::remove_var("EMAIL_INTERNAL_TOKEN");
        std::env::remove_var("MARULA_INTERNAL_TOKEN");
        let dev = Config::from_env().expect("dev marker boots");
        assert!(
            dev.dev_tools,
            "the dev marker keeps the whole local test app"
        );
        assert!(dev.serves_machine_seam);
        assert_eq!(
            dev.email_internal_token.as_deref(),
            Some(Config::DEV_EMAIL_INTERNAL_TOKEN)
        );
        assert_eq!(
            dev.internal_token.as_deref(),
            Some(Config::DEV_INTERNAL_TOKEN)
        );

        // The desktop local profile derives dev tools from the build posture,
        // and serves no seam either way: it runs no worker loop to call it.
        let local = |release_build: bool| {
            Config::from_local_for_build(
                "postgres://marula_app@127.0.0.1:5432/marula".into(),
                8080,
                std::path::PathBuf::from("./objects"),
                release_build,
            )
        };
        assert!(
            local(false).dev_tools,
            "a debug build is the local test app"
        );
        let release = local(true);
        assert!(
            !release.dev_tools,
            "a release build mounts no /api/dev/* route"
        );
        assert!(!release.serves_machine_seam);
        assert!(release.email_internal_token.is_none());
        assert!(release.internal_token.is_none());
        assert!(!Config::local_dev_tools(true));
        assert!(Config::local_dev_tools(false));

        // And the real constructor answers for the profile it was compiled
        // with, so nothing above is reachable only through the test seam.
        let built = Config::from_local(
            "postgres://marula_app@127.0.0.1:5432/marula".into(),
            8080,
            std::path::PathBuf::from("./objects"),
        );
        assert_eq!(built.dev_tools, cfg!(debug_assertions));
    }

    #[test]
    fn tls_status_file_config_resolves_and_never_falls_back_to_the_raw_tls_dir() {
        let _guard = CleanEnv::snapshot();
        std::env::remove_var("MARULA_TLS_STATUS_FILE");
        std::env::remove_var("MARULA_TLS_STATUS_DIR");
        std::env::remove_var("MARULA_TLS_ISSUER");
        std::env::set_var("MARULA_TLS_DIR", "/srv/marula/tls");
        let cfg = Config::from_env_allow_dev_fallback().expect("config");
        assert_eq!(
            cfg.tls_status_file, None,
            "MARULA_TLS_DIR must never point the API at raw key material"
        );
        assert_eq!(cfg.tls_issuer_mode, TlsIssuerMode::External);

        std::env::set_var("MARULA_TLS_STATUS_DIR", "/etc/marula/tls-status");
        let cfg = Config::from_env_allow_dev_fallback().expect("config");
        assert_eq!(
            cfg.tls_status_file.as_deref(),
            Some(std::path::Path::new("/etc/marula/tls-status/status.json"))
        );
        assert_eq!(cfg.tls_issuer_mode, TlsIssuerMode::Local);

        std::env::set_var("MARULA_TLS_STATUS_FILE", "/run/marula/status.json");
        std::env::set_var("MARULA_TLS_ISSUER", "external");
        let cfg = Config::from_env_allow_dev_fallback().expect("config");
        assert_eq!(
            cfg.tls_status_file.as_deref(),
            Some(std::path::Path::new("/run/marula/status.json"))
        );
        assert_eq!(cfg.tls_issuer_mode, TlsIssuerMode::External);
        std::env::remove_var("MARULA_TLS_DIR");
    }
}

#[cfg(test)]
mod pool_max_tests {
    use super::*;

    /// Wave 49 lane R1: the pool-ceiling env parse is fail-closed. An
    /// absent value takes the default; a present but invalid one refuses
    /// boot rather than silently reverting (a wrong pool size is a
    /// capacity incident).
    #[test]
    fn pool_max_parsing_is_fail_closed() {
        assert_eq!(
            parse_pool_max_value(None, 20, "MARULA_DB_POOL_MAX").unwrap(),
            20
        );
        assert_eq!(
            parse_pool_max_value(Some("5".into()), 20, "MARULA_DB_POOL_MAX").unwrap(),
            5
        );
        assert_eq!(
            parse_pool_max_value(Some("  64 ".into()), 20, "MARULA_DB_POOL_MAX").unwrap(),
            64
        );
        // 0, out-of-range, and non-numeric all refuse, naming the variable.
        for bad in ["0", "1025", "abc", "-1"] {
            let err = parse_pool_max_value(Some(bad.into()), 20, "MARULA_DB_POOL_MAX")
                .expect_err("invalid pool ceiling must refuse");
            assert!(
                err.contains("MARULA_DB_POOL_MAX"),
                "operator copy names the variable: {err}"
            );
        }
    }

    /// Unset takes the unpooled single-node default (64); an explicit value
    /// wins (0 for a pooled deployment); absurd or unparseable values refuse
    /// boot rather than silently reverting.
    #[test]
    fn statement_cache_parsing_defaults_to_unpooled_and_refuses_garbage() {
        assert_eq!(
            parse_statement_cache_value(None, "MARULA_DB_STATEMENT_CACHE").unwrap(),
            core_db::DEFAULT_STATEMENT_CACHE_CAPACITY
        );
        assert_eq!(core_db::DEFAULT_STATEMENT_CACHE_CAPACITY, 64);
        assert_eq!(
            parse_statement_cache_value(Some("0".into()), "MARULA_DB_STATEMENT_CACHE").unwrap(),
            0
        );
        assert_eq!(
            parse_statement_cache_value(Some(" 64 ".into()), "MARULA_DB_STATEMENT_CACHE").unwrap(),
            64
        );
        for bad in ["4097", "abc", "-1"] {
            let err = parse_statement_cache_value(Some(bad.into()), "MARULA_DB_STATEMENT_CACHE")
                .expect_err("invalid cache capacity must refuse");
            assert!(
                err.contains("MARULA_DB_STATEMENT_CACHE"),
                "operator copy names the variable: {err}"
            );
        }
    }

    /// `MARULA_LISTEN_DATABASE_URL` is optional; unset means the pool's URL,
    /// which keeps every single-box deployment unchanged.
    #[test]
    fn the_listen_url_falls_back_to_the_pool_url() {
        let mut c = Config::test_with_secret("s");
        c.database_url = "postgres://app@postgres:5432/marula".into();
        assert_eq!(c.listen_url(), "postgres://app@postgres:5432/marula");
        c.listen_database_url = Some("postgres://app@direct:5432/marula".into());
        assert_eq!(c.listen_url(), "postgres://app@direct:5432/marula");
    }

    /// `MARULA_REPORTING_DATABASE_URL` is optional; unset means the primary,
    /// and a set replica URL is what the reporting pool dials.
    #[test]
    fn the_reporting_url_falls_back_to_the_primary() {
        let mut c = Config::test_with_secret("s");
        c.database_url = "postgres://app@postgres:5432/marula".into();
        assert_eq!(c.reporting_url(), "postgres://app@postgres:5432/marula");
        c.reporting_database_url = Some("postgres://marula_app:pw@replica:5432/marula".into());
        assert_eq!(
            c.reporting_url(),
            "postgres://marula_app:pw@replica:5432/marula"
        );
    }
}

#[cfg(test)]
mod all_in_one_tests {
    use super::*;

    fn enabled() -> Config {
        let mut c = Config::test_with_secret("s");
        c.all_in_one = true;
        c.worker_database_url = Some("postgres://marula:marula@db:5432/marula".into());
        c
    }

    /// The default topology is untouched: the mode off means no new
    /// preconditions.
    #[test]
    fn off_by_default_is_a_no_op() {
        let c = Config::test_with_secret("s");
        assert!(!c.all_in_one);
        assert!(c.validate_all_in_one().is_ok());
    }

    /// The embedded worker MUST get an owner-role URL; the app role would
    /// drain nothing under RLS. Absent and whitespace-only both refuse, and
    /// the copy names the variable.
    #[test]
    fn requires_the_owner_role_url() {
        let mut c = enabled();
        c.worker_database_url = None;
        let err = c.validate_all_in_one().unwrap_err();
        assert!(err.contains("MARULA_WORKER_DATABASE_URL"), "got: {err}");

        c.worker_database_url = Some("   ".into());
        assert!(c.validate_all_in_one().is_err());
    }

    /// One process serving two ports: a shared port means one server fails
    /// to bind after the other is live, so the clash is refused up front.
    /// Host spelling is irrelevant — the port is what collides.
    #[test]
    fn refuses_a_shared_port_between_the_two_servers() {
        let mut c = enabled();
        c.bind_addr = "0.0.0.0:8080".into();
        c.worker_bind_addr = "0.0.0.0:8082".into();
        assert!(c.validate_all_in_one().is_ok());

        c.worker_bind_addr = "127.0.0.1:8080".into();
        let err = c.validate_all_in_one().unwrap_err();
        assert!(err.contains("distinct ports"), "got: {err}");
    }
}
