//! The machine-credential scope vocabulary, and the operations it opens.
//!
//! Purpose: one place that answers three questions the API used to answer
//! in prose only — which scopes an org may write onto an API key, what
//! permission each one grants, and which documented operations a key
//! holding it can actually reach. The OpenAPI document publishes this
//! module verbatim (`components.securitySchemes`, `x-scope-catalog`,
//! per-operation `x-api-key-scopes`), and the key-creation validator reads
//! the same list, so a scope cannot exist on one side and be absent from
//! the other.
//!
//! Non-purpose: no enforcement. The auth middleware still decides what a
//! scope grants on a request (`permissions_from_scopes`), and every handler
//! still runs its own permission and record-level gates. This module
//! describes that decision; it does not make it.

use core_domain::policy::Permission;
use core_domain::policy::{Action, Module};

/// One scope an organization can write onto an API key.
pub struct ApiScope {
    /// The wire name, e.g. `observability:read`.
    pub name: &'static str,
    /// What holding it lets a machine do. Published to API consumers.
    pub description: &'static str,
    /// Exactly the permissions the auth middleware derives from it. The
    /// parity test in `auth::middleware` compares this to the resolver, so
    /// a scope that grants nothing cannot ship.
    pub grants: &'static [Permission],
}

const fn matrix(module: Module, action: Action) -> Permission {
    Permission::Matrix { module, action }
}

/// Every mintable scope, in the order the API-key validator reports them.
///
/// Read and write are separate scopes on purpose: a write key does not
/// imply its read half, so a connector that only pushes never receives the
/// read-back surface. The org-namespaced scopes (`org_usage:read`,
/// `observability:read`, the custom-domain and directory pairs) are the
/// narrowest grants in the list — each unlocks one read or one management
/// surface and no matrix peer.
pub const SCOPES: &[ApiScope] = &[
    ApiScope {
        name: "tickets:read",
        description: "Read tickets, their comments, checklists, links and time entries.",
        grants: &[matrix(Module::Tickets, Action::View)],
    },
    ApiScope {
        name: "tickets:write",
        description: "Read tickets and create or edit them, including status changes and comments.",
        grants: &[
            matrix(Module::Tickets, Action::View),
            matrix(Module::Tickets, Action::Create),
            matrix(Module::Tickets, Action::Edit),
        ],
    },
    ApiScope {
        name: "tickets_correspondence:read",
        description: "Read a ticket's email correspondence. Its own scope so a connector can mirror mail without a general ticket write path.",
        grants: &[matrix(Module::Tickets, Action::View)],
    },
    ApiScope {
        name: "clients:read",
        description: "Read clients, sites, contacts, assets and configuration items.",
        grants: &[matrix(Module::Clients, Action::View)],
    },
    ApiScope {
        name: "clients:write",
        description: "Read clients and create or edit clients, sites, contacts, assets and configuration items.",
        grants: &[
            matrix(Module::Clients, Action::View),
            matrix(Module::Clients, Action::Create),
            matrix(Module::Clients, Action::Edit),
        ],
    },
    // No `timers:*` scope, deliberately. A timer is the signed-in person's
    // own work and the handlers read `principal.user.id`; a machine identity
    // has no timer of its own. Minting the scope produced a credential that
    // authenticated and was then refused by the path gate, so the published
    // pair promised a surface no key could reach.
    ApiScope {
        name: "migration:read",
        description: "Read the migration connector's checked-out data families. The read half of a pull.",
        grants: &[matrix(Module::Clients, Action::View)],
    },
    ApiScope {
        name: "migration:write",
        description: "Push whole entity families through the migration engine, and drive import batches.",
        grants: &[
            matrix(Module::Clients, Action::View),
            matrix(Module::Clients, Action::Create),
            matrix(Module::Clients, Action::Edit),
        ],
    },
    ApiScope {
        name: "dispatch:read",
        description: "Read the dispatch connector's schedule and technician roster.",
        grants: &[matrix(Module::Scheduling, Action::View)],
    },
    ApiScope {
        name: "dispatch:write",
        description: "Read the dispatch connector and push field-service status changes.",
        grants: &[
            matrix(Module::Scheduling, Action::View),
            matrix(Module::Scheduling, Action::Create),
            matrix(Module::Scheduling, Action::Edit),
        ],
    },
    // The document surface is the DMS plugin contract: `dms-sync` is the
    // engine, and every vendor adapter reaches Core through these routes. A
    // new DMS plugin therefore needs no Core change, only a key holding this
    // pair. Deletion is deliberately outside both scopes: a sync reconciles,
    // it does not destroy, and the path gate refuses it before a handler runs.
    ApiScope {
        name: "documents:read",
        description: "Read documents, their layout list, and the links between a document or asset and the records it points at.",
        grants: &[matrix(Module::Documents, Action::View)],
    },
    ApiScope {
        name: "documents:write",
        description: "Read documents and create or edit them, their layouts and their links. Deletion stays outside every machine scope.",
        grants: &[
            matrix(Module::Documents, Action::View),
            matrix(Module::Documents, Action::Create),
            matrix(Module::Documents, Action::Edit),
        ],
    },
    ApiScope {
        name: "voip:write",
        description: "Push call logs from a voice platform. Call logs hang off tickets, so the grant is ticket view and nothing else: it writes a record, it does not edit the ticket.",
        grants: &[matrix(Module::Tickets, Action::View)],
    },
    ApiScope {
        name: "org_usage:read",
        description: "Read the caller's own org usage counts and configured quotas. One read, no reporting surface.",
        grants: &[Permission::ViewOrgUsage],
    },
    ApiScope {
        name: "rag:read",
        description: "Query the vector namespace and verify deletion receipts.",
        grants: &[matrix(Module::Kb, Action::View)],
    },
    ApiScope {
        name: "rag:write",
        description: "Ingest and delete vector sources on top of the read surface.",
        grants: &[
            matrix(Module::Kb, Action::View),
            matrix(Module::Kb, Action::Create),
            matrix(Module::Kb, Action::Edit),
            matrix(Module::Kb, Action::Delete),
        ],
    },
    ApiScope {
        name: "org_custom_domain:read",
        description: "Read the caller's own org custom-domain state. The read half a reverse proxy needs.",
        grants: &[Permission::ViewOrgCustomDomain],
    },
    ApiScope {
        name: "org_custom_domain:manage",
        description: "Set, verify and remove the caller's own org custom domain on its behalf.",
        grants: &[Permission::ManageOrgCustomDomain],
    },
    ApiScope {
        name: "org_suspension:read",
        description: "Read the caller's own org suspension notice state. Read-only: setting the flag stays an admin act.",
        grants: &[Permission::ViewOrgSuspension],
    },
    ApiScope {
        name: "observability:read",
        description: "Read the org audit trail, including the forward-only export cursor. Append-only: no write half exists.",
        grants: &[Permission::ViewObservability],
    },
    ApiScope {
        name: "directory_groups:read",
        description: "Read directory groups, their members and their role mappings.",
        grants: &[Permission::ViewDirectoryGroups],
    },
    ApiScope {
        name: "directory_groups:write",
        description: "Create, update and delete directory groups, memberships and role mappings.",
        grants: &[Permission::ManageDirectoryGroups],
    },
    ApiScope {
        name: "certificates:read",
        description: "Read the deployment's transport certificate lifecycle state: CA and leaf expiry, fingerprints, SAN drift, verification, rollover and last apply state. Never private key material.",
        grants: &[Permission::ViewCertificateLifecycle],
    },
    ApiScope {
        name: "certificates:manage",
        description: "Request transport certificate lifecycle operations on the caller's own deployment: renew, rotate, apply, stage or commit a CA rollover, and backup or restore requests. Refused when the deployment does not own the issuer.",
        grants: &[Permission::ManageCertificateLifecycle],
    },
    ApiScope {
        name: "analytics:read",
        description: "Read curated analytics datasets, metadata and paginated JSON/CSV/NDJSON exports. Financial datasets additionally require analytics:financial:read.",
        grants: &[
            matrix(Module::Reporting, Action::View),
            matrix(Module::Clients, Action::View),
        ],
    },
    ApiScope {
        name: "analytics:financial:read",
        description: "Read curated analytics datasets including financial marts: invoicing view and financial:read are included, and connection creation records that grant explicitly.",
        grants: &[
            matrix(Module::Reporting, Action::View),
            matrix(Module::Clients, Action::View),
            matrix(Module::Invoicing, Action::View),
            Permission::ViewFinancials,
        ],
    },
];

/// The scope with this wire name, if one exists.
pub fn get(name: &str) -> Option<&'static ApiScope> {
    SCOPES.iter().find(|s| s.name == name)
}

/// Every mintable scope name, for validation and error messages.
pub fn names() -> impl Iterator<Item = &'static str> {
    SCOPES.iter().map(|s| s.name)
}

/// A documented operation a machine key can reach, and the scopes that
/// grant it.
///
/// `prefix` is the canonical `/api/v1` path as it appears in the document
/// (braces included, e.g. `/api/v1/orgs/{org_id}/usage`). An empty
/// `methods` list means every method; a rule naming methods must come
/// before the all-methods rule for the same prefix, because the first
/// match wins.
pub struct MachineRule {
    pub prefix: &'static str,
    pub methods: &'static [&'static str],
    pub scopes: &'static [&'static str],
}

/// The key-reachable operations, most specific first.
///
/// Sources: the API-key path allowance in [`crate::auth::middleware`] and
/// the permission each handler checks. A path that appears here without a
/// scope is not automatically machine-reachable — the rule is the claim,
/// and `openapi::tests` checks every rule against the built document so a
/// renamed route cannot leave a stale entry behind.
pub const RULES: &[MachineRule] = &[
    // Org sub-resources are narrower than their prefix, so they come first.
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/usage",
        methods: &["get"],
        scopes: &["org_usage:read"],
    },
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/quotas",
        methods: &["get"],
        scopes: &["org_usage:read"],
    },
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/suspension-status",
        methods: &["get"],
        scopes: &["org_suspension:read"],
    },
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/certificates",
        methods: &["get"],
        scopes: &["certificates:read"],
    },
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/certificates",
        methods: &["post"],
        scopes: &["certificates:manage"],
    },
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/custom-domain",
        methods: &["get"],
        scopes: &["org_custom_domain:read"],
    },
    MachineRule {
        prefix: "/api/v1/orgs/{org_id}/custom-domain",
        methods: &[],
        scopes: &["org_custom_domain:manage"],
    },
    // The audit trail: one read, one export contract.
    MachineRule {
        prefix: "/api/v1/audit-events",
        methods: &["get"],
        scopes: &["observability:read"],
    },
    // RAG: `query` is a POST that only reads, so it precedes the write rule.
    MachineRule {
        prefix: "/api/v1/rag/query",
        methods: &["post"],
        scopes: &["rag:read", "rag:write"],
    },
    MachineRule {
        prefix: "/api/v1/rag",
        methods: &["get"],
        scopes: &["rag:read", "rag:write"],
    },
    MachineRule {
        prefix: "/api/v1/rag",
        methods: &[],
        scopes: &["rag:write"],
    },
    // The docs connector's article surface (the middleware's
    // `kb_article_sync_allowed`): list reads, create/update write, deletion
    // still has no rule because the path gate refuses it. The scopes are the
    // RAG pair because that is the mintable name for the KB grants.
    MachineRule {
        prefix: "/api/v1/kb/articles",
        methods: &["get"],
        scopes: &["rag:read", "rag:write"],
    },
    MachineRule {
        prefix: "/api/v1/kb/articles",
        methods: &["post", "patch"],
        scopes: &["rag:write"],
    },
    MachineRule {
        prefix: "/api/v1/directory-groups",
        methods: &["get"],
        scopes: &["directory_groups:read"],
    },
    MachineRule {
        prefix: "/api/v1/directory-groups",
        methods: &[],
        scopes: &["directory_groups:write"],
    },
    // Ticket correspondence is its own capability; ordinary ticket read also
    // satisfies the handler, so either scope is enough.
    MachineRule {
        prefix: "/api/v1/tickets/{id}/emails",
        methods: &["get"],
        scopes: &[
            "tickets_correspondence:read",
            "tickets:read",
            "tickets:write",
        ],
    },
    MachineRule {
        prefix: "/api/v1/tickets",
        methods: &["get"],
        scopes: &[
            "tickets:read",
            "tickets:write",
            "tickets_correspondence:read",
        ],
    },
    MachineRule {
        prefix: "/api/v1/tickets",
        methods: &[],
        scopes: &["tickets:write"],
    },
    // The DMS plugin surface. Assets ride the Clients matrix in this
    // codebase (`routes/assets.rs`), so an asset rule names the client pair
    // rather than inventing a third vocabulary for the same rows.
    // The VoIP ingest.
    MachineRule {
        prefix: "/api/v1/connectors/voip",
        methods: &["post"],
        scopes: &["voip:write"],
    },
    MachineRule {
        prefix: "/api/v1/documents",
        methods: &["get"],
        scopes: &["documents:read", "documents:write"],
    },
    MachineRule {
        prefix: "/api/v1/documents",
        methods: &["post", "patch"],
        scopes: &["documents:write"],
    },
    MachineRule {
        prefix: "/api/v1/assets",
        methods: &["get"],
        scopes: &["clients:read", "clients:write"],
    },
    MachineRule {
        prefix: "/api/v1/assets",
        methods: &["post", "patch"],
        scopes: &["clients:write"],
    },
    MachineRule {
        prefix: "/api/v1/clients",
        methods: &["get"],
        scopes: &["clients:read", "clients:write"],
    },
    MachineRule {
        prefix: "/api/v1/clients",
        methods: &[],
        scopes: &["clients:write"],
    },
    // Configuration items ride the Clients matrix, not a module of their own.
    MachineRule {
        prefix: "/api/v1/config-items",
        methods: &["get"],
        scopes: &["clients:read", "clients:write"],
    },
    MachineRule {
        prefix: "/api/v1/config-items",
        methods: &[],
        scopes: &["clients:write"],
    },
    // Import batches demand Create and Edit together on the machine path, so
    // either write scope satisfies them and no read scope does.
    MachineRule {
        prefix: "/api/v1/imports",
        methods: &[],
        scopes: &["clients:write", "migration:write"],
    },
    MachineRule {
        // The migration connector's write scope includes the pull half: a
        // tool that pushes families also reads back its checkpoint and pulls
        // the reference families. Read-only keys still cannot push.
        prefix: "/api/v1/migration",
        methods: &["get"],
        scopes: &["migration:read", "migration:write"],
    },
    MachineRule {
        prefix: "/api/v1/migration",
        methods: &[],
        scopes: &["migration:write"],
    },
    MachineRule {
        // The field-service write scope also reads its schedule back, the
        // same way the migration connector's write scope pulls.
        prefix: "/api/v1/dispatch-connector",
        methods: &["get"],
        scopes: &["dispatch:read", "dispatch:write"],
    },
    MachineRule {
        prefix: "/api/v1/dispatch-connector",
        methods: &[],
        scopes: &["dispatch:write"],
    },
    // Curated analytics dataset feed (#424): read-only JSON/CSV/NDJSON over
    // the #423 marts. Financial datasets are gated in-handler by the key's
    // resolved permissions; analytics:read alone never passes that gate.
    MachineRule {
        prefix: "/api/v1/analytics/datasets",
        methods: &["get"],
        scopes: &["analytics:read", "analytics:financial:read"],
    },
    // `/api/v1/timers` is absent for the same reason it is absent from
    // `auth::middleware::API_KEY_PATHS`: a machine key cannot reach it, and a
    // scope published here would describe access the middleware refuses.
];

/// Whether `path` is `prefix` itself or a child of it. A `{name}` segment in
/// the published rule matches any one concrete request segment, so the same
/// table serves documentation paths (`/api/v1/clients/{id}`) and the live
/// middleware's request paths (`/api/v1/clients/<uuid>`).
fn under(prefix: &str, path: &str) -> bool {
    let mut path_segments = path.trim_start_matches('/').split('/');
    for rule_segment in prefix.trim_start_matches('/').split('/') {
        let Some(path_segment) = path_segments.next() else {
            return false;
        };
        let is_placeholder = rule_segment.starts_with('{') && rule_segment.ends_with('}');
        if !is_placeholder && rule_segment != path_segment {
            return false;
        }
    }
    true
}

/// The scopes that authorize a machine caller at this operation, if any.
///
/// `None` means no mintable scope grants what the operation requires: a key
/// may authenticate and will then be refused. That distinction is the point
/// of publishing this at all.
pub fn scopes_for(path: &str, method: &str) -> Option<&'static [&'static str]> {
    // Axum serves HEAD through the GET handler, so HEAD takes the GET rules.
    let normalized = method.to_ascii_lowercase();
    let method: &str = if normalized == "head" {
        "get"
    } else {
        normalized.as_str()
    };
    RULES
        .iter()
        .find(|rule| {
            under(rule.prefix, path) && (rule.methods.is_empty() || rule.methods.contains(&method))
        })
        .map(|rule| rule.scopes)
}

/// Whether a key holding `scopes` may reach a concrete request path.
///
/// Operations with a published rule require one of the rule's scopes; a path
/// with no rule keeps the middleware's existing allowance behavior. This is
/// the scope-to-route boundary: a key carrying only an analytics scope cannot
/// borrow the Clients View permission that scope grants internally to reach
/// `/api/clients`, while a key that also holds `clients:read` keeps that access.
pub fn scopes_permit(scopes: &[String], path: &str, method: &str) -> bool {
    let Some(required) = scopes_for(path, method) else {
        return true;
    };
    required
        .iter()
        .any(|scope| scopes.iter().any(|held| held == scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scope_name_is_unique_and_namespaced() {
        let mut seen = std::collections::HashSet::new();
        for scope in SCOPES {
            assert!(seen.insert(scope.name), "duplicate scope {}", scope.name);
            assert!(
                scope.name.split_once(':').is_some(),
                "{} is not module:action shaped",
                scope.name
            );
            assert!(
                !scope.description.trim().is_empty(),
                "{} publishes no description",
                scope.name
            );
        }
    }

    #[test]
    fn every_rule_names_a_mintable_scope_and_a_canonical_path() {
        for rule in RULES {
            assert!(
                rule.prefix.starts_with("/api/v1/"),
                "{} is not canonical",
                rule.prefix
            );
            for scope in rule.scopes {
                assert!(get(scope).is_some(), "{} is not a mintable scope", scope);
            }
            for method in rule.methods {
                assert_eq!(*method, method.to_ascii_lowercase());
            }
        }
    }

    /// A timer belongs to the signed-in person (`principal.user.id`), and the
    /// middleware's path gate refuses `/api/timers` for keys. The scope pair
    /// that used to be published promised a surface no credential could reach
    /// (F102), so both halves are asserted: the name is gone from the
    /// vocabulary, and no rule claims the path.
    #[test]
    fn the_timer_surface_is_not_published_to_machine_keys() {
        assert!(get("timers:read").is_none());
        assert!(get("timers:write").is_none());
        for method in ["get", "post"] {
            assert!(
                scopes_for("/api/v1/timers/active", method).is_none(),
                "{method} /api/v1/timers/active must not advertise a key scope"
            );
            assert!(
                scopes_for("/api/v1/timers/working-set", method).is_none(),
                "{method} /api/v1/timers/working-set must not advertise a key scope"
            );
        }
    }

    #[test]
    fn the_specific_rule_wins_over_the_family_rule() {
        assert_eq!(
            scopes_for("/api/v1/rag/query", "post"),
            Some(["rag:read", "rag:write"].as_slice())
        );
        assert_eq!(
            scopes_for("/api/v1/rag/chunks", "post"),
            Some(["rag:write"].as_slice())
        );
        assert_eq!(
            scopes_for("/api/v1/orgs/{org_id}/usage", "get"),
            Some(["org_usage:read"].as_slice())
        );
        // A child of the custom-domain prefix inherits its manage half.
        assert_eq!(
            scopes_for("/api/v1/orgs/{org_id}/custom-domain/verify", "post"),
            Some(["org_custom_domain:manage"].as_slice())
        );
        // And an operation no scope grants answers `None`, not an empty list.
        assert_eq!(scopes_for("/api/v1/agent-proposals", "get"), None);
    }

    #[test]
    fn write_scopes_keep_the_read_half_their_grants_promise() {
        for (scope, method, path) in [
            ("clients:write", "GET", "/api/v1/clients"),
            ("clients:write", "GET", "/api/v1/clients/abc/contacts"),
            ("clients:write", "GET", "/api/v1/assets"),
            ("clients:write", "GET", "/api/v1/config-items"),
            ("tickets:write", "GET", "/api/v1/tickets"),
            ("tickets:write", "GET", "/api/v1/tickets/abc/emails"),
            ("documents:write", "GET", "/api/v1/documents"),
            ("documents:write", "GET", "/api/v1/documents/layouts"),
            ("rag:write", "GET", "/api/v1/kb/articles"),
            ("rag:write", "POST", "/api/v1/rag/query"),
            ("rag:write", "GET", "/api/v1/rag/chunks"),
            ("migration:write", "GET", "/api/v1/migration"),
            (
                "dispatch:write",
                "GET",
                "/api/v1/dispatch-connector/schedule",
            ),
        ] {
            assert!(
                scopes_permit(&[scope.to_string()], path, method),
                "{scope} must keep {method} {path}"
            );
        }
        for (scope, method, path) in [
            ("analytics:read", "GET", "/api/v1/clients"),
            ("analytics:read", "GET", "/api/v1/tickets"),
            ("analytics:read", "GET", "/api/v1/kb/articles"),
            ("clients:write", "GET", "/api/v1/tickets"),
            ("rag:write", "GET", "/api/v1/clients"),
        ] {
            assert!(
                !scopes_permit(&[scope.to_string()], path, method),
                "{scope} must stay out of {method} {path}"
            );
        }
    }

    #[test]
    fn scopes_permit_matches_concrete_paths_and_preserves_other_scopes() {
        let analytics = vec!["analytics:read".to_string()];
        assert!(scopes_permit(
            &analytics,
            "/api/v1/analytics/datasets",
            "GET"
        ));
        assert!(scopes_permit(
            &analytics,
            "/api/v1/analytics/datasets/profitability_daily/data",
            "GET"
        ));
        assert!(!scopes_permit(&analytics, "/api/v1/clients", "GET"));
        assert!(!scopes_permit(
            &analytics,
            "/api/v1/clients/abc/contacts",
            "GET"
        ));
        let combined = vec!["analytics:read".to_string(), "clients:read".to_string()];
        assert!(scopes_permit(&combined, "/api/v1/clients", "GET"));
        let clients = vec!["clients:read".to_string()];
        assert!(scopes_permit(
            &clients,
            "/api/v1/clients/abc/contacts",
            "GET"
        ));
        assert!(scopes_permit(&clients, "/api/v1/clients", "HEAD"));
        assert_eq!(
            scopes_for("/api/v1/clients", "HEAD"),
            Some(["clients:read", "clients:write"].as_slice())
        );
        assert!(!scopes_permit(&clients, "/api/v1/clients", "POST"));
        assert!(!scopes_permit(&clients, "/api/v1/tickets", "GET"));
        let correspondence = vec!["tickets_correspondence:read".to_string()];
        assert!(scopes_permit(&correspondence, "/api/v1/tickets", "GET"));
        assert!(scopes_permit(
            &correspondence,
            "/api/v1/tickets/abc/emails",
            "GET"
        ));
        assert!(!scopes_permit(&correspondence, "/api/v1/tickets", "POST"));
        // A path with no published rule keeps the existing allowance behavior.
        assert!(scopes_permit(&analytics, "/api/v1/me", "GET"));
    }
}
