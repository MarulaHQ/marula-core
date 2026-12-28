//! worker/restore_stream — reconcile the retained event stream with a
//! Postgres database restored to an older recovery point.
//!
//! Purpose: Postgres and Valkey are separate stores. The Helm chart retains
//! Valkey's data on a claim, so a database restore does not roll Valkey back.
//! The stream can then hold events newer than the restored database, which
//! consumers would apply as webhooks for changes the restore removed. Deleting
//! the whole stream avoids that but also discards pre-recovery entries whose
//! consumers had not finished: the relay only republishes outbox rows with
//! `published_at IS NULL`, and recreating a group starts at the tail.
//!
//! The operator records the recovery point in Valkey (`marula:restore:cutoff`,
//! RFC 3339 UTC) before starting the worker. The value is signed with
//! HMAC-SHA256 (`v1:<timestamp>:<hex>`) so ordinary Valkey reachability — which
//! in the shipped chart is the whole release namespace — cannot trigger or
//! veto a restore. The worker verifies the signature with the dedicated
//! `MARULA_RESTORE_KEY`; an unsigned or incorrectly signed value is logged and
//! ignored so a writer without the key cannot block Postgres-backed jobs, while
//! a signed value with an invalid timestamp stops
//! startup until an operator corrects or deletes it. The recorded instant is a
//! publish-order boundary: the relay publishes an event only after its
//! mutation transaction commits, so a stream entry whose stream ID predates
//! the boundary cannot come from a transaction that committed after the backup
//! snapshot. On startup, before any consumer group is created or the relay
//! publishes, the worker:
//!
//! * keeps entries whose event is present in the restored `outbox_events`;
//! * keeps entries published more than the clock-skew margin before the
//!   boundary whose event timestamp is at or before the boundary; and
//! * keeps much older entries whose outbox row can legitimately have been
//!   pruned by outbox retention, so a pre-recovery pending delivery is not lost
//!   merely because retention removed its row;
//! * removes the remaining entries and clears their IDs from every group's
//!   pending list.
//!
//! The stream ID comes from Valkey's clock and the recovery point from
//! Postgres's clock, so entries within [`RESTORE_CLOCK_SKEW_MARGIN_MS`] before
//! the boundary still go through the restored-outbox check. This rejects an
//! entry from a transaction that started before the backup but committed after
//! its snapshot: `occurred_at` is transaction start time, but its publish
//! stream ID is after the boundary. Existing groups and their delivery
//! positions are preserved, so unfinished pre-recovery work stays available. A
//! transient reconciliation failure leaves the marker in place and retries
//! with backoff before startup instead of letting the relay run against an
//! unreconciled stream.
//!
//! Non-purpose: no re-publication of outbox rows already marked published, no
//! reconstruction of entries already trimmed out of Valkey, and no database
//! writes beyond reading `outbox_events.id`.

use chrono::{DateTime, Utc};
use core_events::{Envelope, EVENT_STREAM};
use hmac::{Hmac, KeyInit, Mac};
use redis::streams::{StreamInfoGroupsReply, StreamRangeReply};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

/// The Valkey key the operator sets to a signed recovery point (RFC 3339 UTC)
/// before starting the worker after a Postgres restore.
pub const RESTORE_CUTOFF_KEY: &str = "marula:restore:cutoff";

/// Marker version prefix; the HMAC covers `v1:<timestamp>`.
const RESTORE_MARKER_VERSION: &str = "v1";

/// Temporary cursor so a restarted worker resumes scanning a large stream
/// instead of replaying retained pages from the beginning.
const RESTORE_PROGRESS_KEY: &str = "marula:restore:progress";

/// Entries whose stream ID falls within this window before the recovery point
/// still need the restored-outbox check, because Valkey and Postgres stamp
/// different clocks. Entries more than five minutes before the boundary (with
/// an event timestamp at or before it) are kept without the outbox query.
pub const RESTORE_CLOCK_SKEW_MARGIN_MS: u64 = 5 * 60 * 1_000;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RestoreProgress {
    marker: String,
    cursor: String,
}

/// Stream entries read per `XRANGE` page.
const PAGE: usize = 1_000;

/// IDs sent per `XACK`/`XDEL` batch.
const BATCH: usize = 500;

/// What the restore reconciliation changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Stream entries read.
    pub scanned: u64,
    /// Entries kept in the stream (inside the recovery point or matched by a
    /// restored outbox row).
    pub kept: u64,
    /// Entries removed from the stream.
    pub removed: u64,
    /// Pending-list IDs acknowledged across consumer groups because their
    /// stream entries were removed.
    pub pending_cleared: u64,
    /// Entries without a parseable envelope; kept untouched.
    pub unreadable: u64,
}

/// A restore marker whose owner proved possession of the key but whose
/// timestamp cannot be parsed. Unlike an unsigned value (ignored), this is an
/// operator error: startup stops until the marker is corrected or deleted.
#[derive(Debug, thiserror::Error)]
pub enum RestoreMarkerError {
    #[error("signed {key} marker {value:?} has an invalid RFC 3339 UTC timestamp: {detail}")]
    InvalidTimestamp {
        key: &'static str,
        value: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MarkerOutcome {
    Authorized(DateTime<Utc>),
    Unauthorized(String),
    InvalidSigned(String),
}

/// Signs a recovery-point timestamp the way the worker verifies it. Exposed
/// for tests and text-based operator tooling.
#[must_use]
pub fn sign_marker(timestamp: &str, key: &str) -> String {
    let signature = match HmacSha256::new_from_slice(key.as_bytes()) {
        Ok(mut mac) => {
            mac.update(format!("{RESTORE_MARKER_VERSION}:{timestamp}").as_bytes());
            hex::encode(mac.finalize().into_bytes())
        }
        Err(_) => String::new(),
    };
    format!("{RESTORE_MARKER_VERSION}:{timestamp}:{signature}")
}

/// Verifies the marker signature before parsing the timestamp. A value that is
/// malformed or incorrectly signed is reported as unauthorized (ignored so a
/// Valkey writer cannot block startup); a correctly signed value with an
/// invalid timestamp is reported as invalid and stops startup.
fn parse_marker(raw: &str, key: Option<&str>) -> MarkerOutcome {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix(&format!("{RESTORE_MARKER_VERSION}:")) else {
        return MarkerOutcome::Unauthorized("missing v1 signed-marker prefix".to_string());
    };
    let Some((timestamp, signature_hex)) = rest.rsplit_once(':') else {
        return MarkerOutcome::Unauthorized("missing signature".to_string());
    };
    if timestamp.is_empty() || signature_hex.contains(':') {
        return MarkerOutcome::Unauthorized("malformed signed-marker fields".to_string());
    }
    let Some(key) = key.filter(|key| !key.trim().is_empty()) else {
        return MarkerOutcome::Unauthorized("MARULA_RESTORE_KEY is not configured".to_string());
    };
    let Ok(signature) = hex::decode(signature_hex) else {
        return MarkerOutcome::Unauthorized("signature is not hex".to_string());
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(key.as_bytes()) else {
        return MarkerOutcome::Unauthorized("restore key rejected by HMAC".to_string());
    };
    mac.update(format!("{RESTORE_MARKER_VERSION}:{timestamp}").as_bytes());
    if mac.verify_slice(&signature).is_err() {
        return MarkerOutcome::Unauthorized("signature does not match".to_string());
    }
    match DateTime::parse_from_rfc3339(timestamp) {
        Ok(parsed) => MarkerOutcome::Authorized(parsed.with_timezone(&Utc)),
        Err(error) => MarkerOutcome::InvalidSigned(error.to_string()),
    }
}

/// One parsed stream entry, before consulting the restored outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedEntry {
    stream_id: String,
    stream_id_ms: Option<u64>,
    event_id: Option<Uuid>,
    org_id: Option<Uuid>,
    occurred_at: Option<DateTime<Utc>>,
}

impl ObservedEntry {
    fn from_stream(entry: &redis::streams::StreamId) -> Self {
        let parsed = entry
            .get::<String>("data")
            .and_then(|raw| serde_json::from_str::<Envelope>(&raw).ok());
        match parsed {
            Some(envelope) => Self {
                stream_id: entry.id.clone(),
                stream_id_ms: crate::stream_health::stream_id_ms(&entry.id),
                event_id: Some(envelope.id),
                org_id: Some(envelope.org_id),
                occurred_at: Some(envelope.occurred_at),
            },
            None => Self {
                stream_id: entry.id.clone(),
                stream_id_ms: None,
                event_id: None,
                org_id: None,
                occurred_at: None,
            },
        }
    }
}

/// The next stream ID after `id`, used to page `XPENDING` without relying on
/// the exclusive-range syntax.
#[must_use]
pub fn next_stream_id(id: &str) -> Option<String> {
    let (ms, seq) = id.split_once('-')?;
    let ms: u64 = ms.parse().ok()?;
    let seq: u64 = seq.parse().ok()?;
    match seq.checked_add(1) {
        Some(next) => Some(format!("{ms}-{next}")),
        None => ms.checked_add(1).map(|next| format!("{next}-0")),
    }
}

/// Splits read entries into kept entries, unreadable entries, and those that
/// need an outbox-presence check in the restored database.
///
/// `retention_days` is the outbox retention window. A row published before the
/// snapshot can have been pruned from the outbox before the backup only if it
/// is older than that window; keeping such an entry protects an old pending
/// delivery while still rejecting a transaction that started just before the
/// snapshot and published just after it.
fn classify_entries(
    entries: Vec<ObservedEntry>,
    recovery_point: DateTime<Utc>,
    retention_days: u64,
) -> (u64, u64, Vec<(String, Uuid, Uuid)>) {
    let mut kept = 0_u64;
    let mut unreadable = 0_u64;
    let mut candidates = Vec::new();
    let cutoff_ms = u64::try_from(recovery_point.timestamp_millis()).unwrap_or(0);
    let prune_boundary = i64::try_from(retention_days)
        .ok()
        .and_then(chrono::Duration::try_days)
        .and_then(|window| recovery_point.checked_sub_signed(window));
    for entry in entries {
        let (Some(event_id), Some(org_id), Some(occurred_at), Some(stream_id_ms)) = (
            entry.event_id,
            entry.org_id,
            entry.occurred_at,
            entry.stream_id_ms,
        ) else {
            unreadable += 1;
            continue;
        };
        // Stream IDs carry Valkey's clock and the recovery point carries the
        // database's. Only entries more than the skew margin before the
        // boundary are proven to predate it; entries within the margin (and
        // same-millisecond entries) go through the restored-outbox check.
        let before_skew_margin = cutoff_ms.saturating_sub(RESTORE_CLOCK_SKEW_MARGIN_MS);
        let published_before_snapshot =
            stream_id_ms < before_skew_margin && occurred_at <= recovery_point;
        let may_have_been_pruned = prune_boundary.is_some_and(|boundary| occurred_at <= boundary);
        if published_before_snapshot || may_have_been_pruned {
            kept += 1;
        } else {
            candidates.push((entry.stream_id, event_id, org_id));
        }
    }
    (kept, unreadable, candidates)
}

/// Reconciles `marula:events` with the restored database when the marker key
/// names a recovery point. Returns `None` when no marker is set.
pub async fn reconcile_if_requested(
    pool: &PgPool,
    redis_url: &str,
    retention_days: u64,
    restore_key: Option<&str>,
) -> anyhow::Result<Option<RestoreReport>> {
    let client = core_events::client(redis_url)
        .await
        .map_err(|error| anyhow::anyhow!("redis client: {error}"))?;
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|error| anyhow::anyhow!("redis connection: {error}"))?;
    let mut last_report = None;
    loop {
        let raw_marker = match read_marker(&mut conn).await? {
            MarkerRead::Value(Some(marker)) => marker,
            MarkerRead::Value(None) => {
                clear_progress(&mut conn).await?;
                return Ok(last_report);
            }
            MarkerRead::NotString => return Ok(last_report),
        };
        let recovery_point = match parse_marker(&raw_marker, restore_key) {
            MarkerOutcome::Authorized(point) => point,
            MarkerOutcome::Unauthorized(reason) => {
                // Reachability to Valkey alone must not veto worker startup,
                // and a foreign writer cannot forge a restore. Leave the key
                // for the operator to inspect and continue.
                tracing::error!(
                    key = RESTORE_CUTOFF_KEY,
                    %reason,
                    "ignoring unauthorized restore marker; set MARULA_RESTORE_KEY and \
                     rewrite the signed marker to reconcile a restore, or delete the \
                     key if no restore is pending"
                );
                return Ok(last_report);
            }
            MarkerOutcome::InvalidSigned(detail) => {
                return Err(anyhow::Error::new(RestoreMarkerError::InvalidTimestamp {
                    key: RESTORE_CUTOFF_KEY,
                    value: raw_marker,
                    detail,
                }));
            }
        };
        let start = read_progress(&mut conn, &raw_marker).await?;
        let report = reconcile(
            pool,
            &mut conn,
            recovery_point,
            retention_days,
            &raw_marker,
            &start,
        )
        .await?;
        // Compare-and-delete using the exact stored string (including any
        // surrounding whitespace) so a concurrent update or differently shaped
        // marker is never mistaken for the one we just reconciled.
        let script = redis::Script::new(
            "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) else return 0 end",
        );
        let deleted: i64 = match script
            .key(RESTORE_CUTOFF_KEY)
            .arg(&raw_marker)
            .invoke_async(&mut conn)
            .await
        {
            Ok(deleted) => deleted,
            Err(error) if is_wrong_type(&error) => {
                tracing::error!(
                    key = RESTORE_CUTOFF_KEY,
                    "ignoring non-string restore marker (WRONGTYPE) during reconciliation"
                );
                return Ok(last_report);
            }
            Err(error) => {
                return Err(anyhow::anyhow!("clearing {RESTORE_CUTOFF_KEY}: {error}"));
            }
        };
        if deleted == 0 {
            let current = match read_marker(&mut conn).await? {
                MarkerRead::Value(current) => current,
                MarkerRead::NotString => return Ok(last_report),
            };
            if current.is_some() {
                tracing::warn!(
                    marker = %raw_marker,
                    "restore marker changed during reconciliation; reconciling the replacement"
                );
                last_report = Some(report);
                continue;
            }
        }
        clear_progress(&mut conn).await?;
        tracing::info!(
            recovery_point = %recovery_point,
            scanned = report.scanned,
            kept = report.kept,
            removed = report.removed,
            pending_cleared = report.pending_cleared,
            unreadable = report.unreadable,
            "restore stream reconciliation complete"
        );
        return Ok(Some(report));
    }
}

enum MarkerRead {
    Value(Option<String>),
    /// The key holds a list, hash or other non-string type; it cannot be a
    /// signed marker, so ignore it instead of retrying startup forever.
    NotString,
}

fn is_wrong_type(error: &redis::RedisError) -> bool {
    error.code() == Some("WRONGTYPE")
        || error
            .to_string()
            .split_whitespace()
            .next()
            .is_some_and(|head| head == "WRONGTYPE")
}

async fn read_marker(conn: &mut redis::aio::MultiplexedConnection) -> anyhow::Result<MarkerRead> {
    match conn.get::<_, Option<String>>(RESTORE_CUTOFF_KEY).await {
        Ok(marker) => Ok(MarkerRead::Value(marker)),
        Err(error) if is_wrong_type(&error) => {
            tracing::error!(
                key = RESTORE_CUTOFF_KEY,
                "ignoring non-string restore marker (WRONGTYPE); delete \
                 marula:restore:cutoff and write a signed marker if a restore is pending"
            );
            Ok(MarkerRead::NotString)
        }
        Err(error) => Err(anyhow::anyhow!("reading {RESTORE_CUTOFF_KEY}: {error}")),
    }
}

async fn read_progress(
    conn: &mut redis::aio::MultiplexedConnection,
    marker: &str,
) -> anyhow::Result<String> {
    let raw: Option<String> = conn
        .get(RESTORE_PROGRESS_KEY)
        .await
        .map_err(|error| anyhow::anyhow!("reading {RESTORE_PROGRESS_KEY}: {error}"))?;
    Ok(raw
        .and_then(|raw| serde_json::from_str::<RestoreProgress>(&raw).ok())
        .filter(|progress| progress.marker == marker)
        .map(|progress| progress.cursor)
        .unwrap_or_else(|| "-".to_string()))
}

async fn save_progress(
    conn: &mut redis::aio::MultiplexedConnection,
    marker: &str,
    cursor: &str,
) -> anyhow::Result<()> {
    let raw = serde_json::to_string(&RestoreProgress {
        marker: marker.to_string(),
        cursor: cursor.to_string(),
    })
    .map_err(|error| anyhow::anyhow!("encoding restore progress: {error}"))?;
    let _: () = conn
        .set(RESTORE_PROGRESS_KEY, raw)
        .await
        .map_err(|error| anyhow::anyhow!("writing {RESTORE_PROGRESS_KEY}: {error}"))?;
    Ok(())
}

async fn clear_progress(conn: &mut redis::aio::MultiplexedConnection) -> anyhow::Result<()> {
    let _: i64 = conn
        .del(RESTORE_PROGRESS_KEY)
        .await
        .map_err(|error| anyhow::anyhow!("clearing {RESTORE_PROGRESS_KEY}: {error}"))?;
    Ok(())
}

async fn reconcile(
    pool: &PgPool,
    conn: &mut redis::aio::MultiplexedConnection,
    recovery_point: DateTime<Utc>,
    retention_days: u64,
    marker: &str,
    start: &str,
) -> anyhow::Result<RestoreReport> {
    let mut report = RestoreReport::default();
    let mut start = start.to_string();
    let mut groups: Option<Vec<String>> = None;
    loop {
        let page: StreamRangeReply = redis::cmd("XRANGE")
            .arg(EVENT_STREAM)
            .arg(&start)
            .arg("+")
            .arg("COUNT")
            .arg(PAGE)
            .query_async(conn)
            .await
            .map_err(|error| anyhow::anyhow!("XRANGE {EVENT_STREAM}: {error}"))?;
        let count = page.ids.len();
        if count == 0 {
            break;
        }
        let entries: Vec<ObservedEntry> = page.ids.iter().map(ObservedEntry::from_stream).collect();
        report.scanned += count as u64;

        let (kept_before, unreadable, candidates) =
            classify_entries(entries, recovery_point, retention_days);
        report.kept += kept_before;
        report.unreadable += unreadable;

        // Ask the restored database which candidate entries still belong to
        // their organization's history (an event committed between the
        // recorded clock reading and the backup snapshot, for instance).
        let mut by_org: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
        for (_, event_id, org_id) in &candidates {
            by_org.entry(*org_id).or_default().push(*event_id);
        }
        let mut outbox_ids: HashSet<(Uuid, Uuid)> = HashSet::new();
        for (org_id, event_ids) in by_org {
            for chunk in event_ids.chunks(BATCH) {
                let ids: Vec<Uuid> = chunk.to_vec();
                let found: Vec<Uuid> = sqlx::query!(
                    "SELECT id FROM outbox_events WHERE org_id = $1 AND id = ANY($2)",
                    org_id,
                    &ids
                )
                .fetch_all(pool)
                .await
                .map_err(|error| anyhow::anyhow!("reading restored outbox_events: {error}"))?
                .into_iter()
                .map(|row| row.id)
                .collect();
                outbox_ids.extend(found.into_iter().map(|id| (org_id, id)));
            }
        }
        let mut delete_ids = Vec::new();
        for (stream_id, event_id, org_id) in candidates {
            if outbox_ids.contains(&(org_id, event_id)) {
                report.kept += 1;
            } else {
                delete_ids.push(stream_id);
            }
        }

        // Delete and clear pending IDs page by page so a restart partway
        // through a large reconciliation keeps the progress already made.
        if !delete_ids.is_empty() {
            if groups.is_none() {
                let reply: StreamInfoGroupsReply = conn
                    .xinfo_groups(EVENT_STREAM)
                    .await
                    .map_err(|error| anyhow::anyhow!("XINFO GROUPS {EVENT_STREAM}: {error}"))?;
                groups = Some(reply.groups.into_iter().map(|group| group.name).collect());
            }
            for group in groups.as_deref().unwrap_or_default() {
                for chunk in delete_ids.chunks(BATCH) {
                    let acked: usize = conn
                        .xack(EVENT_STREAM, group, chunk)
                        .await
                        .map_err(|error| anyhow::anyhow!("XACK {group}: {error}"))?;
                    report.pending_cleared += acked as u64;
                }
            }
            for chunk in delete_ids.chunks(BATCH) {
                let removed: usize = conn
                    .xdel(EVENT_STREAM, chunk)
                    .await
                    .map_err(|error| anyhow::anyhow!("XDEL {EVENT_STREAM}: {error}"))?;
                report.removed += removed as u64;
            }
        }

        let Some(last) = page.ids.last() else {
            break;
        };
        let Some(next) = next_stream_id(&last.id) else {
            break;
        };
        save_progress(conn, marker, &next).await?;
        if count < PAGE {
            break;
        }
        start = next;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(id: Uuid, occurred_at: DateTime<Utc>) -> Envelope {
        Envelope {
            id,
            event_type: "ticket.created".into(),
            org_id: Uuid::now_v7(),
            entity: "ticket".into(),
            entity_id: None,
            occurred_at,
            payload_schema_ref: "core-domain/v1".into(),
            payload: serde_json::json!({"title": "x"}),
        }
    }

    fn point() -> Result<DateTime<Utc>, chrono::ParseError> {
        Ok(DateTime::parse_from_rfc3339("2026-12-27T03:00:00Z")?.with_timezone(&Utc))
    }

    fn stream_id_ms(point: DateTime<Utc>) -> u64 {
        u64::try_from(point.timestamp_millis()).unwrap_or_default()
    }

    fn observed(stream_id: &str, envelope: Option<&Envelope>) -> ObservedEntry {
        match envelope {
            Some(envelope) => ObservedEntry {
                stream_id: stream_id.into(),
                stream_id_ms: crate::stream_health::stream_id_ms(stream_id),
                event_id: Some(envelope.id),
                org_id: Some(envelope.org_id),
                occurred_at: Some(envelope.occurred_at),
            },
            None => ObservedEntry {
                stream_id: stream_id.into(),
                stream_id_ms: crate::stream_health::stream_id_ms(stream_id),
                event_id: None,
                org_id: None,
                occurred_at: None,
            },
        }
    }

    #[test]
    fn next_stream_id_advances_sequence_and_carries_millisecond() {
        assert_eq!(
            next_stream_id("1700000000000-0").as_deref(),
            Some("1700000000000-1")
        );
        assert_eq!(
            next_stream_id("1700000000000-9").as_deref(),
            Some("1700000000000-10")
        );
        assert_eq!(
            next_stream_id(&format!("1700000000000-{}", u64::MAX)).as_deref(),
            Some("1700000000001-0")
        );
        assert_eq!(next_stream_id("bad"), None);
    }

    #[test]
    fn entries_before_the_recovery_point_and_unreadable_entries_are_kept(
    ) -> Result<(), chrono::ParseError> {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        let before = envelope(Uuid::now_v7(), point - chrono::Duration::seconds(1));
        let after = envelope(Uuid::now_v7(), point + chrono::Duration::seconds(1));
        let entries = vec![
            observed(
                &format!("{}-0", cutoff_ms - RESTORE_CLOCK_SKEW_MARGIN_MS - 1_000),
                Some(&before),
            ),
            observed(&format!("{}-0", cutoff_ms + 1_000), Some(&after)),
            observed("not-an-id", None),
        ];
        let (kept, unreadable, candidates) = classify_entries(entries, point, 7);
        assert_eq!(kept, 1);
        assert_eq!(unreadable, 1);
        assert_eq!(
            candidates,
            vec![(format!("{}-0", cutoff_ms + 1_000), after.id, after.org_id)]
        );
        Ok(())
    }

    #[test]
    fn a_newer_entry_kept_by_the_restored_outbox_is_not_deleted() -> Result<(), chrono::ParseError>
    {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        let after = envelope(Uuid::now_v7(), point + chrono::Duration::seconds(1));
        let entry = observed(&format!("{}-0", cutoff_ms + 1_000), Some(&after));
        let (_, _, candidates) = classify_entries(vec![entry], point, 7);
        let outbox: HashSet<(Uuid, Uuid)> = [(after.org_id, after.id)].into_iter().collect();
        assert_eq!(candidates.len(), 1);
        assert!(outbox.contains(&(candidates[0].2, candidates[0].1)));
        Ok(())
    }

    #[test]
    fn an_entry_in_the_cutoff_millisecond_goes_through_the_outbox_check(
    ) -> Result<(), chrono::ParseError> {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        let event = envelope(Uuid::now_v7(), point - chrono::Duration::seconds(1));
        let entry = observed(&format!("{cutoff_ms}-0"), Some(&event));
        let (kept, _, candidates) = classify_entries(vec![entry], point, 7);
        assert_eq!(kept, 0);
        assert_eq!(
            candidates,
            vec![(format!("{cutoff_ms}-0"), event.id, event.org_id)]
        );
        Ok(())
    }

    #[test]
    fn a_transaction_spanning_the_backup_snapshot_is_not_kept_by_occurred_at(
    ) -> Result<(), chrono::ParseError> {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        // The transaction started before the snapshot, so occurred_at is
        // before the cutoff; it committed and was published afterward, so its
        // stream id is after the cutoff and the restored outbox lacks its row.
        let event = envelope(Uuid::now_v7(), point - chrono::Duration::seconds(1));
        let entry = observed(&format!("{}-0", cutoff_ms + 1_000), Some(&event));
        let (kept, _, candidates) = classify_entries(vec![entry], point, 7);
        assert_eq!(kept, 0);
        assert_eq!(
            candidates,
            vec![(format!("{}-0", cutoff_ms + 1_000), event.id, event.org_id)]
        );
        assert!(!HashSet::<(Uuid, Uuid)>::new().contains(&(candidates[0].2, candidates[0].1)));
        Ok(())
    }

    #[test]
    fn an_older_pending_entry_with_a_pruned_outbox_row_is_kept() -> Result<(), chrono::ParseError> {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        let old = envelope(Uuid::now_v7(), point - chrono::Duration::days(10));
        let entry = observed(
            &format!("{}-0", cutoff_ms - 10 * 24 * 60 * 60 * 1_000),
            Some(&old),
        );
        let (kept, unreadable, candidates) = classify_entries(vec![entry], point, 7);
        assert_eq!(kept, 1);
        assert_eq!(unreadable, 0);
        assert!(candidates.is_empty());
        Ok(())
    }

    #[test]
    fn an_entry_inside_the_clock_skew_margin_is_checked_against_the_outbox(
    ) -> Result<(), chrono::ParseError> {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        let event = envelope(Uuid::now_v7(), point - chrono::Duration::seconds(1));
        let entry = observed(
            &format!("{}-0", cutoff_ms - RESTORE_CLOCK_SKEW_MARGIN_MS + 1_000),
            Some(&event),
        );
        let (kept, _, candidates) = classify_entries(vec![entry], point, 7);
        assert_eq!(kept, 0);
        assert_eq!(candidates.len(), 1);
        Ok(())
    }

    #[test]
    fn a_signed_marker_verifies_and_a_wrong_key_or_unsigned_value_is_unauthorized(
    ) -> Result<(), chrono::ParseError> {
        let point = point()?;
        let marker = sign_marker("2026-12-27T03:00:00Z", "secret-key");
        assert_eq!(
            parse_marker(&marker, Some("secret-key")),
            MarkerOutcome::Authorized(point)
        );
        assert_eq!(
            parse_marker(&format!(" {marker} "), Some("secret-key")),
            MarkerOutcome::Authorized(point)
        );
        assert!(matches!(
            parse_marker(&marker, Some("other-key")),
            MarkerOutcome::Unauthorized(_)
        ));
        assert!(matches!(
            parse_marker(&marker, None),
            MarkerOutcome::Unauthorized(_)
        ));
        assert!(matches!(
            parse_marker("2026-12-27T03:00:00Z", Some("secret-key")),
            MarkerOutcome::Unauthorized(_)
        ));
        assert!(matches!(
            parse_marker("v1:2026-12-27T03:00:00Z:not-hex", Some("secret-key")),
            MarkerOutcome::Unauthorized(_)
        ));
        Ok(())
    }

    #[test]
    fn wrong_type_errors_are_recognized_by_code_or_message() {
        let error = redis::RedisError::from((
            redis::ErrorKind::Extension,
            "WRONGTYPE Operation against a key holding the wrong kind of value",
        ));
        assert!(is_wrong_type(&error));
        let timeout = redis::RedisError::from((redis::ErrorKind::Io, "connection timed out"));
        assert!(!is_wrong_type(&timeout));
    }

    #[test]
    fn a_signed_marker_with_a_malformed_timestamp_is_an_operator_error() {
        let marker = sign_marker("not-a-timestamp", "secret-key");
        assert!(matches!(
            parse_marker(&marker, Some("secret-key")),
            MarkerOutcome::InvalidSigned(_)
        ));
    }

    #[test]
    fn an_unrepresentable_retention_window_does_not_panic() -> Result<(), chrono::ParseError> {
        let point = point()?;
        let cutoff_ms = stream_id_ms(point);
        let old = envelope(Uuid::now_v7(), point - chrono::Duration::days(10));
        let entry = observed(&format!("{}-0", cutoff_ms + 1_000), Some(&old));
        let (kept, _, candidates) = classify_entries(vec![entry], point, u64::MAX);
        assert_eq!(kept, 0);
        assert_eq!(candidates.len(), 1);
        Ok(())
    }
}
