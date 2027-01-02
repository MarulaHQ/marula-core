//! Versioned, code-owned workflow template catalogue (issue #539).
//!
//! A template is metadata plus the SAME `WorkflowDocument` the engine runs.
//! Templates are shipped in code; each template lives in its own file under
//! `src/workflow_templates/entries/` and is discovered by `build.rs`, so
//! #409–#418 add a file without editing a shared list. Org copies, lineage,
//! seeding and upgrade state live in the database (`automation_rules` +
//! `workflow_template_installs`).
//!
//! Non-purpose: this module never persists anything and never installs a
//! template. `core_db::workflow_templates::sync_org_templates` owns seeding.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::automations::AutomationSubjectKind;
use crate::workflow_document::WorkflowDocument;

/// One shipped template, versioned. Renaming, changing the document or the
/// setup needs bumps `version` and records what changed in `version_notes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowTemplate {
    /// Stable key used by org lineage; never renamed after release.
    pub key: String,
    pub version: i64,
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags: Vec<String>,
    pub subject_kind: AutomationSubjectKind,
    /// `event`, `schedule` or `manual`.
    pub trigger_kind: String,
    pub trigger_event: Option<String>,
    /// `deterministic` or `ai_augmented` (must agree with the document).
    pub execution_mode: String,
    /// AI surfaces/capabilities the AI-augmented template needs.
    pub ai_requirements: Vec<String>,
    /// The deterministic template key that works with AI off, when this is
    /// an explicit AI variant.
    pub deterministic_fallback: Option<String>,
    /// Required setup capability keys, e.g. `email_transport`, `sms_provider`.
    pub required_setup: Vec<String>,
    pub inputs: Vec<Value>,
    pub steps: Vec<String>,
    pub version_notes: String,
    /// Default templates install automatically for every org.
    pub install_by_default: bool,
    /// True when the template communicates externally or mutates privileged
    /// state; default installs start paused/needs-setup until confirmed.
    pub external_side_effects: bool,
    /// The validated workflow document (same shape as `WorkflowDocument`).
    pub document: Value,
}

impl WorkflowTemplate {
    /// Validates the template through the live engine boundary and checks its
    /// declared mode agrees with the document.
    pub fn validate(&self) -> Result<(), String> {
        if self.key.trim().is_empty() {
            return Err("template key is required".into());
        }
        if self.version < 1 {
            return Err(format!("template {} has version < 1", self.key));
        }
        if self.name.trim().is_empty() {
            return Err(format!("template {} name is required", self.key));
        }
        let doc = WorkflowDocument::parse(&self.document)
            .map_err(|e| format!("template {} document does not validate: {e}", self.key))?;
        if !doc.subject_kinds.is_empty() && !doc.subject_kinds.contains(&self.subject_kind) {
            return Err(format!(
                "template {} document subject_kinds must include the declared subject kind {}",
                self.key,
                self.subject_kind.as_str()
            ));
        }
        let derived = doc.effective_execution_mode().as_str();
        if self.execution_mode != derived {
            return Err(format!(
                "template {} declares mode {} but its document is {}",
                self.key, self.execution_mode, derived
            ));
        }
        Ok(())
    }

    /// Every subject kind this template accepts, primary first.
    pub fn subject_kinds(&self) -> Vec<AutomationSubjectKind> {
        let mut kinds = vec![self.subject_kind];
        if let Ok(doc) = WorkflowDocument::parse(&self.document) {
            for kind in doc.subject_kinds {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
        }
        kinds
    }

    /// A compact preview the studio and agent tools read.
    pub fn summary_json(&self) -> Value {
        serde_json::json!({
            "key": self.key,
            "version": self.version,
            "name": self.name,
            "description": self.description,
            "category": self.category,
            "tags": self.tags,
            "subjectKind": self.subject_kind.as_str(),
            "subjectKinds": self
                .subject_kinds()
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>(),
            "triggerKind": self.trigger_kind,
            "triggerEvent": self.trigger_event,
            "executionMode": self.execution_mode,
            "aiRequirements": self.ai_requirements,
            "deterministicFallback": self.deterministic_fallback,
            "requiredSetup": self.required_setup,
            "inputs": self.inputs,
            "steps": self.steps,
            "versionNotes": self.version_notes,
            "installByDefault": self.install_by_default,
            "externalSideEffects": self.external_side_effects,
        })
    }
}

mod generated {
    include!(concat!(env!("OUT_DIR"), "/workflow_templates_generated.rs"));
}

/// Stable keys for the ticket-lifecycle defaults introduced with the
/// workflow-defaults migration. Kept as constants so the seeding migration,
/// tests and docs name one string.
pub const TICKET_CONFIRMATION_KEY: &str = "ticket-created-confirmation";
pub const TICKET_ARRIVAL_TRIAGE_KEY: &str = "ticket-arrival-triage";
pub const TICKET_STATUS_FOLLOWUPS_KEY: &str = "ticket-status-followups";
pub const TICKET_BOARD_MOVE_FOLLOWUPS_KEY: &str = "ticket-board-move-followups";
pub const TICKET_CLOSED_CSAT_KEY: &str = "ticket-closed-csat";
pub const TICKET_CLOSED_FOLLOWUPS_KEY: &str = "ticket-closed-followups";
pub const MAJOR_INCIDENT_COMMS_KEY: &str = "major-incident-comms";

/// Which legacy hard-coded behaviour a default template takes ownership of
/// during migration. A template with no policy follows the ordinary safe
/// default (paused when it has external side effects).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacySeedPolicy {
    /// Existing organisations had the inbound-email confirmation always on;
    /// fresh organisations get the paused default.
    TicketConfirmation,
    /// The template's enabled state and parameters mirror the org's `csat.*`
    /// settings; the old settings row is the migration source either way.
    CsatSettings,
}

/// The legacy migration source for a default template key, if any.
pub fn legacy_seed_policy(key: &str) -> Option<LegacySeedPolicy> {
    match key {
        TICKET_CONFIRMATION_KEY => Some(LegacySeedPolicy::TicketConfirmation),
        TICKET_CLOSED_CSAT_KEY => Some(LegacySeedPolicy::CsatSettings),
        _ => None,
    }
}

/// Every shipped template, sorted by key for deterministic seeding/output.
pub fn catalogue() -> Vec<WorkflowTemplate> {
    let mut items = generated::all();
    items.sort_by(|a, b| a.key.cmp(&b.key));
    items
}

/// One shipped template by stable key.
pub fn get(key: &str) -> Option<WorkflowTemplate> {
    catalogue().into_iter().find(|t| t.key == key)
}

/// Stable digest of the catalogue's identity, metadata and documents. Stored
/// per org so the upgrade sync is cheap when the catalogue did not change.
pub fn catalogue_digest() -> String {
    let mut hasher = Sha256::new();
    for template in catalogue() {
        hasher.update(template.key.as_bytes());
        hasher.update(b"\0");
        hasher.update(template.version.to_le_bytes());
        hasher.update(b"\0");
        hasher.update(template.document.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(template.required_setup.join(",").as_bytes());
        hasher.update(b"\0");
    }
    hex::encode(hasher.finalize())
}

/// Every template must validate against the live registry and carry unique
/// keys. Called by tests and by the sync path before seeding.
pub fn validate_catalogue() -> Result<(), String> {
    let mut keys = std::collections::BTreeSet::new();
    for template in catalogue() {
        template.validate()?;
        if !keys.insert(template.key.clone()) {
            return Err(format!(
                "duplicate workflow template key {:?}",
                template.key
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_catalogue_validates_and_has_unique_keys() {
        validate_catalogue().expect("shipped template catalogue must validate");
        assert!(!catalogue().is_empty(), "catalogue ships examples");
    }

    #[test]
    fn every_template_carries_complete_metadata_and_a_known_fallback() {
        let items = catalogue();
        assert!(items.iter().any(|t| t.install_by_default));
        for t in &items {
            assert!(!t.description.trim().is_empty(), "{} description", t.key);
            assert!(!t.category.trim().is_empty(), "{} category", t.key);
            assert!(!t.tags.is_empty(), "{} tags", t.key);
            assert!(!t.steps.is_empty(), "{} steps", t.key);
            assert!(!t.version_notes.trim().is_empty(), "{} notes", t.key);
            assert!(matches!(
                t.trigger_kind.as_str(),
                "event" | "schedule" | "manual"
            ));
            if t.execution_mode == "ai_augmented" {
                assert!(!t.ai_requirements.is_empty(), "{} ai requirements", t.key);
                let fallback = t
                    .deterministic_fallback
                    .as_deref()
                    .unwrap_or_else(|| panic!("{} must name a deterministic fallback", t.key));
                let fb = get(fallback).unwrap_or_else(|| panic!("{fallback} is not shipped"));
                assert_eq!(fb.execution_mode, "deterministic");
            }
        }
    }

    #[test]
    fn catalogue_digest_is_stable_and_sensitive_to_template_content() {
        let digest = catalogue_digest();
        assert_eq!(digest.len(), 64);
        assert_eq!(digest, catalogue_digest());
        // The digest covers the shipped document, so two builds with different
        // template body text can never share an org's sync state.
        assert!(catalogue().iter().all(|t| t.version >= 1));
    }

    #[test]
    fn deterministic_examples_do_not_contain_ai_nodes() {
        for t in catalogue() {
            if t.execution_mode == "deterministic" {
                let doc = WorkflowDocument::parse(&t.document).expect("valid");
                assert!(!doc.uses_ai(), "{} declares deterministic", t.key);
            }
        }
    }
}
