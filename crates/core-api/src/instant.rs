//! Instant-first write-path primitives (the private build tracker IF1–IF3, binding contract
//! in `docs/instant-first.md`).
//!
//! ONE shared layer that every autosave-style mutation routes through, so
//! endpoints added by later lanes converge to the contract for free:
//!
//! 1. [`claim`] — the idempotency gate (IF1). A create/update carrying an
//!    idempotency key claims its key row inside the SAME transaction that
//!    performs the write. Same key + same payload ⇒ [`InstantClaim::Replay`]
//!    with the byte-identical stored response (debounce/retry safe, never
//!    double-applies). Same key + different payload ⇒ typed 409
//!    `idempotency_key_reused`. Only a fully resolved entity persists: the
//!    claim, the entity write, the trail row, and the stored response all
//!    commit — or roll back — atomically.
//! 2. [`entity_seq`] — the If-Match-style version gate + monotonic seq
//!    allocation (IF1/IF2). When the caller presents a `version`, it must
//!    match the entity's current seq or the write is rejected with a typed
//!    409 `version_conflict` before anything changes; the allocated seq
//!    doubles as the next version clients echo back.
//! 3. [`record`] — the read-your-write substrate (IF2). Appends the
//!    write-trail row (prior value + new value, the undo substrate) and
//!    stores the exact response under the idempotency key, then returns the
//!    [`MutationMeta`] every mutation response carries.
//!
//! Usage pattern for a handler (see `routes/tickets.rs` for live examples):
//!
//! ```ignore
//! let fingerprint = serde_json::to_value(&req)?;
//! let key = req.instant.idempotency_key.clone();
//! let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
//!     if let InstantClaim::Replay(value) = instant::claim(&mut ctx, ClaimSpec {
//!         entity: "ticket", entity_id: Some(id), key: key.as_deref(),
//!         fingerprint: &fingerprint,
//!     }).await? {
//!         return Ok((ctx, MutationOutcome::Replayed(value)));
//!     }
//!     let before = load_entity(/* NotFound inside a mutation ⇒ RlsSparse */).await?;
//!     let seq = instant::entity_seq(&mut ctx, "ticket", id, req.instant.version).await?;
//!     // ... apply the write, emit events ...
//!     let meta = instant::record(&mut ctx, RecordSpec { /* before/after/payload */ }).await?;
//!     Ok((ctx, MutationOutcome::Applied(ResponseStruct { entity, mutation: meta })))
//! }).await?;
//! Ok(Json(outcome.into_response()?))
//! ```

use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

/// The autosave mutation parameters every gated create/update body carries
/// (flattened into the request struct — purely additive fields).
#[derive(Debug, Clone, Default, serde::Deserialize, Serialize, ToSchema)]
pub struct MutationParams {
    /// Idempotency key: the same key with the same payload replays the
    /// SAME stored result (never double-applies); the same key with a
    /// different payload is a typed 409. Generate one per user edit
    /// debounce/retry episode (UUID works). The key may not be empty and
    /// is at most 200 characters, the same unit the schema publishes.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 200)]
    pub idempotency_key: Option<String>,
    /// If-Match-style version: the entity `version` the caller last saw
    /// (the `mutation.version` of the previous response). A mismatch
    /// rejects the write with a typed 409 `version_conflict` carrying
    /// `expected`/`provided`; omit for creates and for legacy callers.
    #[serde(default)]
    pub version: Option<i64>,
}

/// What the idempotency gate decided.
#[derive(Debug)]
pub enum InstantClaim {
    /// No key, or this request just claimed the key row: proceed with the
    /// write inside this transaction.
    Fresh,
    /// The key was already committed with an identical payload: replay the
    /// stored response verbatim and touch nothing.
    Replay(Value),
}

/// What a gated mutation body produced: the freshly applied typed response,
/// or the byte-identical replay of an earlier identical request.
#[derive(Debug)]
pub enum MutationOutcome<T> {
    Applied(T),
    Replayed(Value),
}

impl<T: DeserializeOwned> MutationOutcome<T> {
    /// Collapses the outcome into the typed response the handler returns.
    /// A replay deserializes into the same concrete shape it was stored as,
    /// so the client receives the identical result on every attempt.
    pub fn into_response(self) -> ApiResult<T> {
        match self {
            MutationOutcome::Applied(t) => Ok(t),
            MutationOutcome::Replayed(value) => serde_json::from_value(value)
                .map_err(|e| ApiError::Internal(anyhow::anyhow!("stored replay mismatch: {e}"))),
        }
    }
}

/// Input to [`claim`].
#[derive(Debug)]
pub struct ClaimSpec<'a> {
    /// Entity family the write targets (e.g. `"ticket"`). A key claimed
    /// against one family cannot replay on another.
    pub entity: &'a str,
    /// Known target id; `None` for creates (the id exists only after the
    /// insert) and for flows that resolve it mid-transaction.
    pub entity_id: Option<Uuid>,
    pub key: Option<&'a str>,
    /// The canonical request body; hashed into the replay fingerprint.
    pub fingerprint: &'a Value,
}

/// Input to [`entity_seq`].
#[derive(Debug)]
pub struct SeqSpec<'a> {
    pub entity: &'a str,
    pub entity_id: Uuid,
    /// The caller-presented version to enforce, when any.
    pub version: Option<i64>,
}

/// Provenance context the envelope write path carries onto the trail
/// (IF9). The default actor is "human"; agent flows (IF8-approved
/// proposals landing as normal writes) override the kind and supply the
/// session / skill / rule-set hash that governed the write, and undo
/// reverts (IF7) flag themselves. Everything is optional — absent
/// context records a plain human write, exactly as before.
#[derive(Debug, Clone, Default)]
pub struct ProvenanceContext {
    /// Actor-kind override from the audit vocabulary
    /// (`entity_writes.actor_kind` CHECK, migration 0028). `None` = human.
    pub actor_kind: Option<&'static str>,
    /// Agent session the write belongs to, when the actor is an agent.
    pub session_id: Option<Uuid>,
    /// Skill that authored the write, when present.
    pub skill: Option<String>,
    /// Hash of the rule-set that governed the write, when present.
    pub ruleset_hash: Option<String>,
    /// True for undo reverts riding the normal idempotent write path
    /// (IF7): provenance keeps the trail append-only and never rewrites
    /// the reverted row — the revert is its own write.
    pub is_undo: bool,
}

/// The complete `entity_writes.actor_kind` vocabulary (migration 0028
/// CHECK). Validated at the envelope so a bad override is a typed 422
/// instead of a raw constraint error.
pub(crate) const ACTOR_KINDS: &[&str] = &[
    "human",
    "agent",
    "plugin",
    "connector",
    "system",
    "portal_contact",
    "portal_approver",
    "portal_it_manager",
    "import",
];

/// Input to [`record`].
#[derive(Debug)]
pub struct RecordSpec<'a, T: Serialize> {
    pub entity: &'a str,
    pub entity_id: Uuid,
    /// Machine-readable operation name for the trail (`create`, `update`,
    /// `status_change`, `comment_add`, `timer_start`, `timer_stop`, ...).
    pub op: &'a str,
    /// The seq allocated by [`entity_seq`].
    pub seq: i64,
    /// Prior entity snapshot; `None` for creates.
    pub before: Option<Value>,
    /// Applied entity snapshot.
    pub after: Value,
    /// The entity's own `updated_at` (or creation time) surfaced in the
    /// mutation metadata.
    pub updated_at: DateTime<Utc>,
    /// The idempotency key this request claimed, if any.
    pub key: Option<&'a str>,
    /// The typed response body (entity fields at the top level). Stored
    /// under the key with the mutation metadata merged in so replays are
    /// byte-identical.
    pub payload: &'a T,
    /// Provenance context (IF9): actor kind, agent session/skill/rule-set
    /// hash, undo flag. Defaults to a plain human write.
    pub provenance: ProvenanceContext,
}

/// Read-your-write metadata every mutation response carries (IF2), merged
/// as the additive `mutation` object alongside the entity fields.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct MutationMeta {
    /// Monotonic per-entity sequence: strictly increases by one per
    /// applied write, so clients order reconciliations against the event
    /// stream.
    pub seq: i64,
    /// Version token for If-Match-style writes; mirrors `seq`. Echo it in
    /// the next write's `version` field.
    pub version: i64,
    /// The applied entity's `updated_at`.
    #[schema(value_type = String)]
    pub updated_at: DateTime<Utc>,
    /// Prior entity snapshot (the undo substrate). `null` on creates. The
    /// OpenAPI schema stays a plain object; generated clients get the
    /// runtime-typed view through the SDK's `snapshotOf` accessor.
    #[schema(value_type = Object, nullable = true)]
    pub before: Option<Value>,
    /// Applied entity snapshot.
    #[schema(value_type = Object)]
    pub after: Value,
    /// The idempotency key that claimed this result, when the caller
    /// supplied one.
    #[schema(nullable = true)]
    pub idempotency_key: Option<String>,
}

pub(crate) fn request_hash(entity: &str, fingerprint: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(entity.as_bytes());
    hasher.update([0]);
    hasher.update(
        serde_json::to_string(fingerprint)
            .unwrap_or_default()
            .as_bytes(),
    );
    hex::encode(hasher.finalize())
}

fn validate_key(key: &str) -> ApiResult<()> {
    if key.is_empty() {
        return Err(ApiError::Validation(
            "idempotency_key must not be empty".into(),
        ));
    }
    if key.chars().count() > 200 {
        return Err(ApiError::Validation(
            "idempotency_key must be at most 200 characters".into(),
        ));
    }
    Ok(())
}

/// Maps a read miss inside a MUTATION to the typed `rls_sparse` envelope
/// code: under row-level security the target is invisible whether it was
/// deleted, moved out of scope, or never existed — mutations surface that
/// as `rls_sparse` (reads keep `not_found`).
pub(crate) fn mutation_scope_err(e: ApiError) -> ApiError {
    match e {
        ApiError::NotFound => ApiError::RlsSparse,
        other => other,
    }
}

/// The idempotency gate. Must be the FIRST statement sequence of the
/// mutation transaction: a replay returns before any state changes.
pub async fn claim(ctx: &mut OrgTx<'_>, spec: ClaimSpec<'_>) -> ApiResult<InstantClaim> {
    let Some(key) = spec.key else {
        return Ok(InstantClaim::Fresh);
    };
    validate_key(key)?;
    let hash = request_hash(spec.entity, spec.fingerprint);
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO idempotency_keys (id, org_id, key, entity, entity_id, request_hash, response, actor_id) \
         VALUES ($1, $2, $3, $4, $5, $6, NULL, $7) \
         ON CONFLICT (org_id, key) DO NOTHING RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(ctx.org_id)
    .bind(key)
    .bind(spec.entity)
    .bind(spec.entity_id)
    .bind(&hash)
    .bind(ctx.user_id)
    .fetch_optional(&mut *ctx.tx)
    .await?;
    if claimed.is_some() {
        return Ok(InstantClaim::Fresh);
    }

    // The key row exists: wait on its row lock so an in-flight first
    // request finishes committing, then judge by its stored fingerprint.
    let existing = sqlx::query!(
        "SELECT entity, entity_id, request_hash, response FROM idempotency_keys \
         WHERE org_id = $1 AND key = $2 FOR UPDATE",
        ctx.org_id,
        key,
    )
    .fetch_optional(&mut *ctx.tx)
    .await?;
    match existing {
        Some(row) => {
            // A create claims with no known id (record fills entity_id later);
            // a targeted write must still match the entity it originally wrote.
            let target_mismatch = spec
                .entity_id
                .is_some_and(|expected| row.entity_id != Some(expected));
            if row.entity != spec.entity || target_mismatch || row.request_hash != hash {
                return Err(ApiError::IdempotencyKeyReused);
            }
            match row.response {
                Some(stored) => Ok(InstantClaim::Replay(stored)),
                // Unreachable through the API (claim + stored response
                // commit atomically), but fail closed rather than writing.
                None => Err(ApiError::Conflict(
                    "idempotency claim has no stored response".into(),
                )),
            }
        }
        // The original claim rolled back; the key is free again — retry
        // once inside this transaction.
        None => {
            let reclaimed: Option<Uuid> = sqlx::query_scalar(
                "INSERT INTO idempotency_keys (id, org_id, key, entity, entity_id, request_hash, response, actor_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, NULL, $7) \
                 ON CONFLICT (org_id, key) DO NOTHING RETURNING id",
            )
            .bind(Uuid::now_v7())
            .bind(ctx.org_id)
            .bind(key)
            .bind(spec.entity)
            .bind(spec.entity_id)
            .bind(&hash)
            .bind(ctx.user_id)
            .fetch_optional(&mut *ctx.tx)
            .await?;
            if reclaimed.is_some() {
                Ok(InstantClaim::Fresh)
            } else {
                Err(ApiError::Conflict(
                    "idempotency key contention; retry with a fresh key".into(),
                ))
            }
        }
    }
}

/// Validates a caller-presented version against an existing entity without
/// allocating a seq. Mirrors the gate inside [`entity_seq`], for flows that
/// write a NEW entity derived from a source row (a retry validates the source
/// run's version, then creates the new run at seq 1).
pub async fn check_version(
    ctx: &mut OrgTx<'_>,
    entity: &'static str,
    entity_id: Uuid,
    version: Option<i64>,
) -> ApiResult<()> {
    let Some(provided) = version else {
        return Ok(());
    };
    let current = sqlx::query_scalar!(
        "SELECT seq FROM entity_write_seqs \
         WHERE org_id = $1 AND entity = $2 AND entity_id = $3",
        ctx.org_id,
        entity,
        entity_id,
    )
    .fetch_optional(&mut *ctx.tx)
    .await?;
    let expected = current.unwrap_or(0);
    if expected == 0 {
        if provided != 0 {
            return Err(ApiError::VersionConflict {
                expected: 0,
                provided,
            });
        }
        return Ok(());
    }
    if provided != expected {
        return Err(ApiError::VersionConflict { expected, provided });
    }
    Ok(())
}

/// Current monotonic seq for an entity, or 0 when no write has allocated one.
/// Used to resume a request-key reservation without incrementing twice.
pub async fn current_seq(
    ctx: &mut OrgTx<'_>,
    entity: &'static str,
    entity_id: Uuid,
) -> ApiResult<i64> {
    let current = sqlx::query_scalar!(
        "SELECT seq FROM entity_write_seqs \
         WHERE org_id = $1 AND entity = $2 AND entity_id = $3",
        ctx.org_id,
        entity,
        entity_id,
    )
    .fetch_optional(&mut *ctx.tx)
    .await?;
    Ok(current.unwrap_or(0))
}

/// Release an idempotency claim inserted by this transaction when the request
/// turned out non-terminal (for example a rejection while another submission
/// attempt on the same run is still acceptance-unknown).
pub async fn release_claim(ctx: &mut OrgTx<'_>, key: &str) -> ApiResult<()> {
    sqlx::query!(
        "DELETE FROM idempotency_keys WHERE org_id = $1 AND key = $2",
        ctx.org_id,
        key,
    )
    .execute(&mut *ctx.tx)
    .await?;
    Ok(())
}

/// Enforces the If-Match-style version gate and allocates the entity's
/// next monotonic seq. Call once per write, at the point the entity id is
/// known; the row lock on the counter serializes concurrent writers to the
/// same entity only.
pub async fn entity_seq(ctx: &mut OrgTx<'_>, spec: SeqSpec<'_>) -> ApiResult<i64> {
    // A non-zero presented version can never describe a missing row, so check
    // the existing counter under its lock BEFORE any INSERT: a rejected version
    // must leave the transaction untouched (no counter row written).
    if let Some(provided) = spec.version {
        if provided != 0 {
            let current: Option<i64> = sqlx::query_scalar(
                "SELECT seq FROM entity_write_seqs \
                 WHERE org_id = $1 AND entity = $2 AND entity_id = $3 FOR UPDATE",
            )
            .bind(ctx.org_id)
            .bind(spec.entity)
            .bind(spec.entity_id)
            .fetch_optional(&mut *ctx.tx)
            .await?;
            let Some(cur) = current else {
                return Err(ApiError::VersionConflict {
                    expected: 0,
                    provided,
                });
            };
            if provided != cur {
                return Err(ApiError::VersionConflict {
                    expected: cur,
                    provided,
                });
            }
            let next = cur + 1;
            sqlx::query(
                "UPDATE entity_write_seqs SET seq = $4, updated_at = now() \
                 WHERE org_id = $1 AND entity = $2 AND entity_id = $3",
            )
            .bind(ctx.org_id)
            .bind(spec.entity)
            .bind(spec.entity_id)
            .bind(next)
            .execute(&mut *ctx.tx)
            .await?;
            return Ok(next);
        }
    }
    for _ in 0..3 {
        // Ensure the counter row exists before taking its row lock. INSERT ...
        // ON CONFLICT DO NOTHING never raises 23505, so a concurrent first
        // writer cannot abort the request transaction; the loser falls through
        // to the locked read below after the winner commits.
        let inserted = sqlx::query(
            "INSERT INTO entity_write_seqs (org_id, entity, entity_id, seq) \
             VALUES ($1, $2, $3, 1) \
             ON CONFLICT (org_id, entity, entity_id) DO NOTHING",
        )
        .bind(ctx.org_id)
        .bind(spec.entity)
        .bind(spec.entity_id)
        .execute(&mut *ctx.tx)
        .await?;
        if inserted.rows_affected() == 1 {
            return Ok(1);
        }
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT seq FROM entity_write_seqs \
             WHERE org_id = $1 AND entity = $2 AND entity_id = $3 FOR UPDATE",
        )
        .bind(ctx.org_id)
        .bind(spec.entity)
        .bind(spec.entity_id)
        .fetch_optional(&mut *ctx.tx)
        .await?;
        let Some(cur) = current else {
            // The row vanished between the insert and the lock; retry.
            continue;
        };
        if let Some(provided) = spec.version {
            if provided != cur {
                return Err(ApiError::VersionConflict {
                    expected: cur,
                    provided,
                });
            }
        }
        let next = cur + 1;
        sqlx::query(
            "UPDATE entity_write_seqs SET seq = $4, updated_at = now() \
             WHERE org_id = $1 AND entity = $2 AND entity_id = $3",
        )
        .bind(ctx.org_id)
        .bind(spec.entity)
        .bind(spec.entity_id)
        .bind(next)
        .execute(&mut *ctx.tx)
        .await?;
        return Ok(next);
    }
    Err(ApiError::Conflict("entity write contention; retry".into()))
}

/// Appends the write-trail row and stores the exact response under the
/// idempotency key, then returns the metadata the handler merges into its
/// response. Runs last, inside the same transaction as the write.
/// Staff-surface shorthand for [`record_as`] with the `human` actor kind.
pub async fn record<T: Serialize>(
    ctx: &mut OrgTx<'_>,
    spec: RecordSpec<'_, T>,
) -> ApiResult<MutationMeta> {
    if let Some(kind) = spec.provenance.actor_kind {
        if !ACTOR_KINDS.contains(&kind) {
            return Err(ApiError::Validation(format!("unknown actor kind {kind:?}")));
        }
    }
    sqlx::query(
        "INSERT INTO entity_writes (id, org_id, entity, entity_id, seq, op, actor_id, actor_kind, idempotency_key, before, after, session_id, skill, ruleset_hash, is_undo) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(Uuid::now_v7())
    .bind(ctx.org_id)
    .bind(spec.entity)
    .bind(spec.entity_id)
    .bind(spec.seq)
    .bind(spec.op)
    .bind(ctx.user_id)
    .bind(spec.provenance.actor_kind.unwrap_or("human"))
    .bind(spec.key)
    .bind(spec.before.clone())
    .bind(&spec.after)
    .bind(spec.provenance.session_id)
    .bind(&spec.provenance.skill)
    .bind(&spec.provenance.ruleset_hash)
    .bind(spec.provenance.is_undo)
    .execute(&mut *ctx.tx)
    .await?;

    let meta = MutationMeta {
        seq: spec.seq,
        version: spec.seq,
        updated_at: spec.updated_at,
        before: spec.before.clone(),
        after: spec.after.clone(),
        idempotency_key: spec.key.map(str::to_string),
    };

    if let Some(key) = spec.key {
        // Persist the exact response so a replay with the same key and
        // payload returns byte-identical output. The claim row already
        // exists (this transaction created it).
        let mut wrapped = serde_json::to_value(spec.payload)
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("response serialize: {e}")))?;
        if let Some(map) = wrapped.as_object_mut() {
            map.insert(
                "mutation".to_string(),
                serde_json::to_value(&meta)
                    .map_err(|e| ApiError::Internal(anyhow::anyhow!("meta serialize: {e}")))?,
            );
        }
        let updated = sqlx::query(
            "UPDATE idempotency_keys SET response = $3, entity_id = COALESCE(entity_id, $2) \
             WHERE org_id = $1 AND key = $4",
        )
        .bind(ctx.org_id)
        .bind(spec.entity_id)
        .bind(&wrapped)
        .bind(key)
        .execute(&mut *ctx.tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ApiError::Conflict(
                "idempotency claim row vanished; retry".into(),
            ));
        }
    }

    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::MutationParams;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    struct Probe {
        #[allow(dead_code)]
        pub title: String,
        #[serde(flatten)]
        pub instant: MutationParams,
    }

    #[derive(Debug, Deserialize)]
    struct ProbeEmbedded {
        #[allow(dead_code)]
        pub title: String,
        #[serde(default)]
        pub instant: MutationParams,
    }

    #[test]
    fn flattened_params_capture_top_level_keys() {
        let req: Probe = serde_json::from_value(serde_json::json!({
            "title": "x",
            "idempotency_key": "KEY",
            "version": 3,
        }))
        .expect("deserialize");
        assert_eq!(req.instant.idempotency_key.as_deref(), Some("KEY"));
        assert_eq!(req.instant.version, Some(3));

        // WITHOUT flatten (embedded object): must also work.
        let emb: ProbeEmbedded = serde_json::from_value(serde_json::json!({
            "title": "x",
            "instant": { "idempotency_key": "KEY2" },
        }))
        .expect("deserialize");
        assert_eq!(emb.instant.idempotency_key.as_deref(), Some("KEY2"));
    }

    #[test]
    fn the_idempotency_key_bound_counts_characters() {
        assert!(super::validate_key(&"é".repeat(200)).is_ok());
        assert!(super::validate_key(&"é".repeat(201)).is_err());
        assert!(super::validate_key("").is_err());
    }
}
