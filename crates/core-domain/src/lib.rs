//! core-domain — entities, policies, and domain services for Marula.
//!
//! Purpose: the pure, framework-free heart of the product. Every rule that must
//! hold regardless of HTTP, queues, or storage lives here, heavily tested.
//!
//! Non-purpose: no I/O of any kind. No SQL, no HTTP, no Redis, no clocks read
//! from the environment — time and effects are always injected as parameters.

pub mod attachments;
pub mod automations;
pub mod cadence;
pub mod completion;
pub mod connectors;
pub mod csat;
pub mod custom_fields;
pub mod data_surface;
pub mod day_pack;
pub mod deprecation;
pub mod egress;
pub mod email_signature;
pub mod embedding;
pub mod entities;
pub mod error;
pub mod events;
pub mod fx;
pub mod ids;
pub mod import_core;
pub mod iso4217;
pub mod labels;
pub mod mass;
pub mod mentions;
pub mod money;
pub mod node_help;
pub mod node_registry;
pub mod notes;
pub mod notifications;
pub mod patch_window;
pub mod policy;
pub mod rag;
pub mod reply_snippets;
pub mod retrieval;
pub mod retry;
pub mod revenue;
pub mod routing;
pub mod scheduling;
pub mod search;
pub mod settings;
pub mod sla_engine;
pub mod status;
pub mod tax;
pub mod templates;
pub mod theme_pack;
pub mod time_audit;
pub mod usage;
pub mod webhooks;
pub mod workflow;
pub mod workflow_approvals;
pub mod workflow_document;
pub mod workflow_overrides;
pub mod workflow_runs;
pub mod workflow_schedules;
pub mod workflow_sim;
pub mod workflow_subjects;
pub mod workflow_tasks;
pub mod workflow_templates;

pub use completion::{
    CompletionError, CompletionMessage, CompletionProvider, CompletionRequest, CompletionResponse,
    CompletionUsage, EmbeddingRequest, EmbeddingResponse, MessageRole, NoneCompletionProvider,
    SEARCH_EMBEDDING_DIM,
};
pub use entities::*;
pub use error::DomainError;
pub use ids::*;
pub use mass::{MassInput, MassView, WeightUnit};
pub use money::Money;
pub use policy::{Permission, PolicyDecision};
pub use retry::{
    AttemptBudget, ConflictPosture, ErrorClass, Jitter, RetryPolicy, RobustnessPreset, Subsystem,
};
pub use status::{Priority, TicketStatusCategory};
pub use webhooks::VerifyError as WebhookVerifyError;
pub use workflow::{TransitionEdge, TransitionRejection};

/// Semantic categories every custom ticket status must bind to (§5).
/// SLA timers, pause logic, automations, billing rules, and reports bind to
/// these categories — never to display labels.
pub const STATUS_CATEGORIES: [TicketStatusCategory; 4] = [
    TicketStatusCategory::Open,
    TicketStatusCategory::InProgress,
    TicketStatusCategory::Waiting,
    TicketStatusCategory::Closed,
];

/// Version of the domain event envelope schema emitted by this build.
pub const EVENT_SCHEMA_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_round_trips() {
        for c in STATUS_CATEGORIES {
            assert_eq!(c.as_str().parse::<TicketStatusCategory>().unwrap(), c);
        }
    }
}
