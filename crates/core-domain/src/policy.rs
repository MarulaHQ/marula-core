//! Centralized authorization policy — the ONE module every permission check
//! flows through (§6). Unit-tested, auditable, exhaustive.

use crate::entities::Role;
use serde::Serialize;
use uuid::Uuid;

/// Product modules that carry a permission matrix (view/create/edit/delete/export).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Module {
    Tickets,
    Clients,
    Time,
    Scheduling,
    Projects,
    Commercial,
    Invoicing,
    Kb,
    /// Documents with immutable version history (the private build tracker D4,
    /// agent-platform §6). Owner/Admin hold the full matrix; Read-Only
    /// holds view. Staff roles gain it by explicit custom-role grant —
    /// additive to widen later without breaking stored roles.
    Documents,
    /// Staff password vault (docs-platform v1, migration 0053).
    /// Owner/Admin hold the full matrix; Technician can use the vault
    /// (view/create/edit — credentials are working material); Dispatcher,
    /// Auditor, and Read-Only hold view. Reveal additionally requires edit
    /// (enforced in the route, not the matrix).
    Passwords,
    /// Native secrets vault generalization (ADR 0006, migration 0078):
    /// module-level matrix rides the SAME shape as Passwords; category
    /// visibility is additionally gated per folder through
    /// `secret_category_grants` (deny-by-default `restricted` folders —
    /// the `financial:read` gate shape). Reveal additionally requires
    /// edit (enforced in the route, not the matrix).
    Secrets,
    Reporting,
    Admin,
    Plugins,
}

impl Module {
    pub const ALL: [Module; 14] = [
        Module::Tickets,
        Module::Clients,
        Module::Time,
        Module::Scheduling,
        Module::Projects,
        Module::Commercial,
        Module::Invoicing,
        Module::Kb,
        Module::Documents,
        Module::Passwords,
        Module::Secrets,
        Module::Reporting,
        Module::Admin,
        Module::Plugins,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Module::Tickets => "tickets",
            Module::Clients => "clients",
            Module::Time => "time",
            Module::Scheduling => "scheduling",
            Module::Projects => "projects",
            Module::Commercial => "commercial",
            Module::Invoicing => "invoicing",
            Module::Kb => "kb",
            Module::Documents => "documents",
            Module::Passwords => "passwords",
            Module::Secrets => "secrets",
            Module::Reporting => "reporting",
            Module::Admin => "admin",
            Module::Plugins => "plugins",
        }
    }
}

/// CRUD + export actions, plus module-independent operational grants.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Action {
    View,
    Create,
    Edit,
    Delete,
    Export,
}

impl Action {
    pub const ALL: [Action; 5] = [
        Action::View,
        Action::Create,
        Action::Edit,
        Action::Delete,
        Action::Export,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Action::View => "view",
            Action::Create => "create",
            Action::Edit => "edit",
            Action::Delete => "delete",
            Action::Export => "export",
        }
    }
}

/// A concrete grant: `module:action` (matrix) or a special operational grant.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Matrix {
        module: Module,
        action: Action,
    },
    ManageUsers,
    ManageRoles,
    ManageBoards,
    ApproveTime,
    ViewFinancials,
    ManageBilling,
    ManagePlugins,
    ManageApiKeys,
    ViewAuditLog,
    PortalAdmin,
    ViewOrgUsage,
    /// Wave 47 lane A8 (`p47-org-custom-domains`): read a valid-type org's
    /// custom-domain state (domain, verification status, whether a
    /// DNS-provider plugin is installed). Held by SERVICE ACCOUNTS and
    /// custom roles — org members read their own state through membership,
    /// which is why no shipped preset carries it.
    ViewOrgCustomDomain,
    /// Wave 47 lane A8: set/clear a valid-type org's custom domain and run the
    /// DNS verification workflow. A human owner/admin holds the authority
    /// through the Admin matrix (`Module::Admin` + `Action::Edit`), exactly
    /// like org settings; this permission is what a machine caller (or a
    /// custom role) presents instead. The `org_custom_domain.manage` plugin
    /// capability resolves onto it.
    ManageOrgCustomDomain,
    /// Wave 47 lane A7 (`p47-org-suspension-notice`): read an org's suspension
    /// NOTICE state — when it was flagged, why, and when the notice starts
    /// showing. Held by SERVICE ACCOUNTS and custom roles (org members read
    /// their own state through membership, which is why no shipped preset
    /// carries it). The flag is informational: nothing in the core blocks,
    /// rejects or degrades a flagged org, so this grant widens what a machine
    /// may OBSERVE and nothing else.
    ViewOrgSuspension,
    /// Wave 52 lane R12 (`p52-extension-hooks`): the observability READ grant a
    /// machine principal presents to read the org's own operational evidence —
    /// today the audit trail through `GET /api/audit-events`, including its
    /// ascending export cursor.
    ///
    /// It exists because the only other gate on that trail is
    /// `special:view_audit_log`, an admin special no plugin may ever hold
    /// (`admin_specials_should_never_be_grantable`), so a premium pack that
    /// exports or forwards the trail had no principal that could read it at
    /// all. The wire key follows the `org_usage:read` precedent: module-
    /// namespaced, not `special:`-prefixed, so a custom role or a service
    /// account carries it like any matrix peer, and no shipped preset carries
    /// it because a human auditor already reads the trail through the special.
    ///
    /// What it does NOT grant: nothing writes the trail, nothing leaves the
    /// org, and it opens no other route.
    ViewObservability,
    /// Wave 52 lane R16 (`p52-directory-read-scope`): read the org's directory
    /// groups — the group list, and one group with its members and the roles
    /// mapped onto it.
    ///
    /// It exists for the identity pack, whose SCIM connector and directory
    /// admin run as separate processes. Both reach core over HTTP, and the
    /// only gates on the group surface were `special:manage_users` and
    /// `special:manage_roles`, which a plugin may never hold. The wire key
    /// follows the `org_usage:read` / `observability:read` shape: module-
    /// namespaced, not `special:`-prefixed, so a service account or a custom
    /// role carries it, and no shipped preset carries it because a human
    /// manager already reads the roster through the specials.
    ///
    /// What it does NOT grant: no write of any kind, and no other route. The
    /// read it opens is org-pinned exactly as a human manager's read is.
    ViewDirectoryGroups,
    /// Wave 52 lane R16: manage the org's directory groups — create, rename,
    /// re-point the external id, delete, add and remove members, and map or
    /// unmap a role onto a group.
    ///
    /// It exists for the same reason as the read half: a SCIM connector's job
    /// is to write what the directory says, and `special:manage_roles` is an
    /// admin special a plugin may never hold. No shipped preset carries it.
    ///
    /// What it does NOT grant: role CRUD (`/api/roles` still demands the
    /// special), user administration, API keys, org settings, or any other
    /// route. It is the smallest grant that lets an external identity service
    /// mirror a directory into this org, and an org granting it is delegating
    /// role assignment for its users — which is what the mirror does.
    ManageDirectoryGroups,
    /// The on-site parts grant: receive, consume, adjust, transfer and ship out
    /// stock against the append-only movement ledger.
    ///
    /// It exists because moving parts is field work, not commercial
    /// administration. Technicians do the on-site parts workflow and never held
    /// `commercial:edit`, so the five movement routes asked for a permission
    /// their own preset could not carry. The grant covers the ledger legs and
    /// nothing else: stock item and location CRUD, thresholds and the board
    /// reads stay on the Commercial matrix.
    ///
    /// Held by the on-site technician and the back office — the Technician and
    /// Senior Tech presets, and the Owner, Admin and Dispatcher presets, which
    /// ran these movements before this grant existed. No read-only preset
    /// carries it.
    MoveStock,
    /// Read the deployment's transport certificate lifecycle status — CA and
    /// leaf expiry, fingerprints, SAN drift, verification, rollover state and
    /// last apply state. Never private key material.
    ///
    /// Held by machine credentials and custom roles; a human owner/admin reads
    /// the same status through the Admin matrix. No shipped preset carries it.
    ViewCertificateLifecycle,
    /// Request transport certificate lifecycle operations on the caller's own
    /// deployment: renew, rotate, apply, stage or commit a CA rollover, and
    /// backup or restore requests. A deployment with an external issuer refuses
    /// the local action instead of touching key custody it does not own.
    ///
    /// Held by machine credentials and custom roles; a human owner/admin holds
    /// the authority through the Admin matrix. No shipped preset carries it.
    ManageCertificateLifecycle,
    /// Read the org's payroll export surface: providers, connections (never
    /// credentials), mappings, previews and run history. Payroll carries
    /// people's hours and identifiers, so this is its own grant rather than a
    /// member of the Admin matrix; custom roles can hold it and the Owner and
    /// Admin presets carry it by default.
    ViewPayrollExports,
    /// Configure payroll connections and mappings, create/hold/submit/retry
    /// export runs, and download generated artifacts. Separate from
    /// [`Permission::ViewPayrollExports`] because reading the surface is not
    /// the same authority as sending people's time out of the building.
    ManagePayrollExports,
    /// Read tax configuration and assessments: org/client/vendor profiles,
    /// codes, releases and exemption certificates (tax IDs are masked unless
    /// the caller also holds `tax:manage`).
    ViewTax,
    /// Configure tax profiles, codes, releases, exemptions and attachments.
    ManageTax,
    /// Read the org's e-signature surface: provider connections (never
    /// credentials), signature requests, recipient status, timeline events
    /// and signed copies the caller is scoped to see. E-signature carries
    /// legal evidence, so the pair has its own keys rather than riding a
    /// generic document or commercial grant; Owner/Admin hold both by default
    /// and no API-key scope reaches either.
    ViewEsign,
    /// Configure e-signature provider connections, send/void/resync
    /// requests, download signed copies, rotate webhook tokens and choose
    /// whether signed copies are included in an org export. Separate from
    /// [`Permission::ViewEsign`] because reading status is not the same
    /// authority as sending a document out for signature.
    ManageEsign,
}

impl Permission {
    pub fn key(self) -> String {
        match self {
            Permission::Matrix { module, action } => {
                format!("{}:{}", module.as_str(), action.as_str())
            }
            other => match other {
                Permission::ManageUsers => "special:manage_users".into(),
                Permission::ManageRoles => "special:manage_roles".into(),
                Permission::ManageBoards => "special:manage_boards".into(),
                Permission::ApproveTime => "special:approve_time".into(),
                // ADR 0004 (RB2): financial visibility is its OWN permission
                // with its own wire key — `financial:read` gates cost rates,
                // contract rates, and margin panels. It is deliberately NOT
                // namespaced under `special:` because it is a matrix-peer
                // grant orgs legitimately fork into custom roles.
                Permission::ViewFinancials => "financial:read".into(),
                Permission::ManageBilling => "special:manage_billing".into(),
                Permission::ManagePlugins => "special:manage_plugins".into(),
                Permission::ManageApiKeys => "special:manage_api_keys".into(),
                Permission::ViewAuditLog => "special:view_audit_log".into(),
                Permission::PortalAdmin => "special:portal_admin".into(),
                // Wave 47 lane A6 (org usage/quota read API): the wire key
                // mirrors the `financial:read` precedent — module-
                // namespaced rather than `special:`-prefixed — because
                // orgs legitimately fork this read-only reporting grant
                // into custom roles beside its Reporting matrix peers. A
                // human member reads their own org's usage through their
                // membership, so the permission exists for SERVICE ACCOUNTS
                // and custom roles; no shipped preset carries it, and
                // nothing anywhere enforces what the numbers say.
                Permission::ViewOrgUsage => "org_usage:read".into(),
                // Wave 47 lane A8: the same module-namespaced shape as
                // `financial:read` / `org_usage:read`. Read is a
                // machine/custom-role grant (members read by membership);
                // manage is what a service account presents in place of the
                // Admin matrix a human admin holds.
                Permission::ViewOrgCustomDomain => "org_custom_domain:read".into(),
                Permission::ManageOrgCustomDomain => "org_custom_domain:manage".into(),
                // Wave 47 lane A7: the same module-namespaced shape as
                // `org_usage:read` / `org_custom_domain:read`. A human member
                // reads their own org's notice state by membership; the
                // permission exists for SERVICE ACCOUNTS and custom roles, so
                // no shipped preset carries it.
                Permission::ViewOrgSuspension => "org_suspension:read".into(),
                // Wave 52 lane R12: the same module-namespaced read-only shape.
                // The observability reader is a machine/custom-role grant, so
                // no preset carries it and a human auditor keeps reading the
                // trail through `special:view_audit_log`.
                Permission::ViewObservability => "observability:read".into(),
                // Wave 52 lane R16: the directory pair, same shape again. A
                // service account or custom role holds these; a human manager
                // keeps using `special:manage_users` / `special:manage_roles`.
                Permission::ViewDirectoryGroups => "directory_groups:read".into(),
                Permission::ManageDirectoryGroups => "directory_groups:write".into(),
                // Stock movements are a field grant, not a commercial one.
                // The wire key follows the `financial:read` / `org_usage:read`
                // shape — module-namespaced, not `special:`-prefixed — so a
                // custom role or a service account carries it like any matrix
                // peer.
                Permission::MoveStock => "stock:move".into(),
                Permission::ViewCertificateLifecycle => "certificates:read".into(),
                Permission::ManageCertificateLifecycle => "certificates:manage".into(),
                // Payroll is people's time and identifiers. The pair follows
                // the `financial:read` module-namespaced shape so a custom
                // role can be granted exactly the read half or both, and the
                // closed API-key scope vocabulary deliberately carries neither
                // (no machine scope reaches payroll by default).
                Permission::ViewPayrollExports => "payroll:read".into(),
                Permission::ManagePayrollExports => "payroll:manage".into(),
                Permission::ViewTax => "tax:read".into(),
                Permission::ManageTax => "tax:manage".into(),
                Permission::ViewEsign => "esign:read".into(),
                Permission::ManageEsign => "esign:manage".into(),
                Permission::Matrix { .. } => unreachable!(),
            },
        }
    }
}

impl std::fmt::Display for Permission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key())
    }
}

/// Built-in roles. Custom roles are arbitrary permission sets stored per org;
/// these ship as defaults so a new org works with zero configuration
/// (defaults-first doctrine). ADR 0004 (RB1): the presets are canonical
/// DATA — every org carries `roles` rows for them (seeded at creation,
/// backfilled by migration 0071) and their permission arrays are the same
/// matrix vocabulary custom roles use; orgs fork them into custom copies
/// and restore the canonical rows, never edit the preset in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BuiltinRole {
    Owner,
    Admin,
    Dispatcher,
    Technician,
    /// Escalation tier above Technician: full ticket + KB control (a
    /// senior tech closes and prunes without admin help), time-entry
    /// approval rights, and NO financial visibility — cost rates stay
    /// gated by `financial:read` (ADR 0004 RB2).
    SeniorTech,
    /// Money-focused preset: full invoicing control plus contract/catalog
    /// price visibility through `financial:read`. Deliberately narrow
    /// elsewhere — a bookkeeper does not work tickets.
    Bookkeeper,
    /// Compliance preset: read everything (the full view matrix) plus the
    /// audit trail. Writes nothing, sees the trail. (The read_only preset
    /// stays untouched: a plain viewer holds no audit access.)
    Auditor,
    ReadOnly,
}

impl BuiltinRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            BuiltinRole::Owner => "owner",
            BuiltinRole::Admin => "admin",
            BuiltinRole::Dispatcher => "dispatcher",
            BuiltinRole::Technician => "technician",
            BuiltinRole::SeniorTech => "senior_tech",
            BuiltinRole::Bookkeeper => "bookkeeper",
            BuiltinRole::Auditor => "auditor",
            BuiltinRole::ReadOnly => "read_only",
        }
    }

    /// Every shipped preset in roster order (the row the roles surface
    /// renders, in ADR 0004's listing order).
    pub const PRESETS: [BuiltinRole; 8] = [
        BuiltinRole::Owner,
        BuiltinRole::Admin,
        BuiltinRole::Dispatcher,
        BuiltinRole::SeniorTech,
        BuiltinRole::Technician,
        BuiltinRole::Bookkeeper,
        BuiltinRole::Auditor,
        BuiltinRole::ReadOnly,
    ];

    /// Parses a preset name (accepts the storage spellings plus common
    /// variants; mirrors the directory picker's tolerance for `read_only`).
    pub fn parse_preset(s: &str) -> Option<Self> {
        let normalized = s.trim().to_lowercase();
        match normalized.as_str() {
            "owner" => Some(BuiltinRole::Owner),
            "admin" => Some(BuiltinRole::Admin),
            "dispatcher" => Some(BuiltinRole::Dispatcher),
            "senior_tech" | "senior-tech" | "senior tech" => Some(BuiltinRole::SeniorTech),
            "technician" => Some(BuiltinRole::Technician),
            "bookkeeper" => Some(BuiltinRole::Bookkeeper),
            "auditor" => Some(BuiltinRole::Auditor),
            "read_only" | "readonly" | "read-only" => Some(BuiltinRole::ReadOnly),
            _ => None,
        }
    }

    /// The complete permission set for this role. Owner/Admin hold everything;
    /// the matrix below is the single source of truth.
    pub fn permissions(self) -> Vec<Permission> {
        let full_matrix = |modules: &[Module]| {
            modules
                .iter()
                .flat_map(|m| {
                    Action::ALL.iter().map(move |a| Permission::Matrix {
                        module: *m,
                        action: *a,
                    })
                })
                .collect::<Vec<_>>()
        };
        let specials = |ps: &[Permission]| ps.to_vec();
        match self {
            BuiltinRole::Owner | BuiltinRole::Admin => {
                let mut p = full_matrix(&Module::ALL);
                p.extend(specials(&[
                    Permission::ManageUsers,
                    Permission::ManageRoles,
                    Permission::ManageBoards,
                    Permission::ApproveTime,
                    Permission::ViewFinancials,
                    Permission::ManageBilling,
                    Permission::ManagePlugins,
                    Permission::ManageApiKeys,
                    Permission::ViewAuditLog,
                    Permission::PortalAdmin,
                    Permission::MoveStock,
                    Permission::ViewPayrollExports,
                    Permission::ManagePayrollExports,
                    Permission::ViewTax,
                    Permission::ManageTax,
                    Permission::ViewEsign,
                    Permission::ManageEsign,
                ]));
                p
            }
            BuiltinRole::Dispatcher => {
                let mut p = full_matrix(&[Module::Tickets, Module::Scheduling, Module::Clients]);
                p.extend(
                    full_matrix(&[
                        Module::Time,
                        Module::Projects,
                        Module::Commercial,
                        Module::Kb,
                        Module::Reporting,
                    ])
                    .into_iter()
                    .filter(|perm| {
                        matches!(
                            perm,
                            Permission::Matrix {
                                action: Action::View | Action::Edit,
                                ..
                            }
                        )
                    }),
                );
                p.extend([
                    Permission::Matrix {
                        module: Module::Passwords,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Secrets,
                        action: Action::View,
                    },
                ]);
                p.extend(specials(&[Permission::ManageBoards, Permission::MoveStock]));
                p
            }
            BuiltinRole::Technician => {
                let mut p = full_matrix(&[Module::Tickets, Module::Kb]);
                p.extend(
                    full_matrix(&[Module::Passwords, Module::Secrets])
                        .into_iter()
                        .filter(|perm| {
                            matches!(
                                perm,
                                Permission::Matrix {
                                    action: Action::View | Action::Create | Action::Edit,
                                    ..
                                }
                            )
                        }),
                );
                p.extend([
                    Permission::Matrix {
                        module: Module::Clients,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::Create,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::Edit,
                    },
                    Permission::Matrix {
                        module: Module::Scheduling,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Scheduling,
                        action: Action::Edit,
                    },
                    Permission::Matrix {
                        module: Module::Reporting,
                        action: Action::View,
                    },
                ]);
                p.extend(specials(&[Permission::MoveStock]));
                p
            }
            // Senior Tech: everything a Technician holds, escalated — the
            // full ticket + KB matrix (close/prune authority), time-entry
            // approval (special:approve_time), and still NO financial:read.
            // Cost visibility is not a seniority perk (ADR 0004 RB2).
            BuiltinRole::SeniorTech => {
                let mut p = full_matrix(&[Module::Tickets, Module::Kb]);
                p.extend(
                    full_matrix(&[Module::Passwords, Module::Secrets])
                        .into_iter()
                        .filter(|perm| {
                            matches!(
                                perm,
                                Permission::Matrix {
                                    action: Action::View | Action::Create | Action::Edit,
                                    ..
                                }
                            )
                        }),
                );
                p.extend([
                    Permission::Matrix {
                        module: Module::Clients,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::Create,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::Edit,
                    },
                    Permission::Matrix {
                        module: Module::Scheduling,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Scheduling,
                        action: Action::Edit,
                    },
                    Permission::Matrix {
                        module: Module::Reporting,
                        action: Action::View,
                    },
                ]);
                p.extend(specials(&[Permission::ApproveTime, Permission::MoveStock]));
                p
            }
            // Bookkeeper: the money role. Full invoicing control (invoice
            // runs, voids, payments, credit-note work), commercial price
            // visibility, time reads (to cross-check billed hours), report
            // views + exports (the month-end pack), and the two financial
            // specials: `financial:read` + `special:manage_billing`. No
            // ticket-working grants at all.
            BuiltinRole::Bookkeeper => {
                let mut p = full_matrix(&[Module::Invoicing]);
                p.extend([
                    Permission::Matrix {
                        module: Module::Clients,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Commercial,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Time,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Reporting,
                        action: Action::View,
                    },
                    Permission::Matrix {
                        module: Module::Reporting,
                        action: Action::Export,
                    },
                ]);
                p.extend(specials(&[
                    Permission::ViewFinancials,
                    Permission::ManageBilling,
                    Permission::ViewTax,
                ]));
                p
            }
            // Auditor: the whole view matrix (every module) plus the audit
            // trail, and nothing else — write nothing, see the trail.
            BuiltinRole::Auditor => {
                let mut p = Module::ALL
                    .iter()
                    .map(|m| Permission::Matrix {
                        module: *m,
                        action: Action::View,
                    })
                    .collect::<Vec<_>>();
                p.extend(specials(&[Permission::ViewAuditLog, Permission::ViewTax]));
                p
            }
            BuiltinRole::ReadOnly => Module::ALL
                .iter()
                .map(|m| Permission::Matrix {
                    module: *m,
                    action: Action::View,
                })
                .collect(),
        }
    }
}

/// Per-board role tier stored on `board_members` rows (migration 0019,
/// the private build tracker 2.11). Board roles sit BESIDE the org matrix and can only
/// narrow it — see `authorize_board_scoped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BoardRole {
    Viewer,
    Member,
    Admin,
}

impl BoardRole {
    pub const ALL: [BoardRole; 3] = [BoardRole::Viewer, BoardRole::Member, BoardRole::Admin];

    pub const fn as_str(self) -> &'static str {
        match self {
            BoardRole::Viewer => "viewer",
            BoardRole::Member => "member",
            BoardRole::Admin => "admin",
        }
    }

    /// Parses the storage representation (`board_role` enum text).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "viewer" => Some(BoardRole::Viewer),
            "member" => Some(BoardRole::Member),
            "admin" => Some(BoardRole::Admin),
            _ => None,
        }
    }
}

/// The board-scoped operations gated by `BoardRole` (§6 board-level RBAC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoardOp {
    /// Read tickets, comments, and workflow state on this board.
    View,
    /// Open a new ticket on this board.
    CreateTicket,
    /// Mutate an existing ticket: patch fields, comment, checklist items,
    /// and status moves that do not close.
    WorkTicket,
    /// Move a ticket into a closed-category status.
    CloseTicket,
    /// Configure the board itself: statuses, transitions, checklist
    /// template, inbound address, group assignment.
    ConfigureBoard,
    /// Add, re-role, or remove board members.
    ManageMembers,
}

/// Whether a `BoardRole` permits `op` in isolation (ignoring org grants).
/// This is the single source of the role×operation matrix; the exhaustive
/// unit test below pins every cell of it.
pub const fn board_role_allows(role: BoardRole, op: BoardOp) -> bool {
    match role {
        BoardRole::Viewer => matches!(op, BoardOp::View),
        BoardRole::Member => matches!(
            op,
            BoardOp::View | BoardOp::CreateTicket | BoardOp::WorkTicket
        ),
        BoardRole::Admin => true,
    }
}

/// Composes the org-level verdict with the caller's optional board
/// membership for one board-scoped operation.
///
/// Composition rules (deny wins):
/// 1. No membership row ⇒ defaults-first passthrough: the org-level
///    verdict stands untouched (pre-RBAC behavior is preserved exactly).
/// 2. A membership row may only NARROW access: if the role denies `op`,
///    the operation is denied even when the org level would allow it.
/// 3. A membership row never EXPANDS access: an org-level denial stays a
///    denial regardless of role.
pub fn authorize_board_scoped(
    org_decision: PolicyDecision,
    role: Option<BoardRole>,
    op: BoardOp,
) -> PolicyDecision {
    let Some(role) = role else {
        return org_decision;
    };
    if !board_role_allows(role, op) {
        return PolicyDecision::Denied {
            reason: format!(
                "board role '{}' does not permit this operation",
                role.as_str()
            ),
        };
    }
    org_decision
}

/// The result of a policy check. Never a bare bool — denials carry a reason
/// for the audit log and the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum PolicyDecision {
    Allowed,
    Denied { reason: String },
}

impl PolicyDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    pub fn expect(self) -> Result<(), String> {
        match self {
            Self::Allowed => Ok(()),
            Self::Denied { reason } => Err(reason),
        }
    }
}

/// Resolves a user's effective permission set: the union of every role's
/// grants, expanded from builtin defaults where applicable.
///
/// Shared by the API request middleware, workflow runs and scheduled report
/// delivery so a recipient's permissions are evaluated by the same union
/// rules as an interactive caller's.
pub fn resolve_permissions(roles: &[Role]) -> Vec<Permission> {
    let mut out: Vec<Permission> = Vec::new();
    for role in roles {
        // A builtin role always carries its full default set (defends
        // against drifted seeds); custom grants layer on top.
        let grants = role
            .builtin
            .map(|b| b.permissions())
            .unwrap_or_else(|| role.permissions.clone());
        for p in grants {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    // Owner/Admin are superusers by definition.
    if roles.iter().any(|r| {
        matches!(
            r.builtin,
            Some(BuiltinRole::Owner) | Some(BuiltinRole::Admin)
        )
    }) {
        for m in Module::ALL {
            for a in Action::ALL {
                let p = Permission::Matrix {
                    module: m,
                    action: a,
                };
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// The single authorization entry point. `granted` is the caller's resolved
/// permission set (union of role grants); `required` is what the operation needs.
pub fn check(granted: &[Permission], required: Permission) -> PolicyDecision {
    if granted.contains(&required) {
        PolicyDecision::Allowed
    } else {
        PolicyDecision::Denied {
            reason: format!("missing permission: {}", required.key()),
        }
    }
}

/// Convenience: check any-of (a view action satisfiable by several grants).
pub fn check_any(granted: &[Permission], required: &[Permission]) -> PolicyDecision {
    if required.is_empty() {
        return PolicyDecision::Denied {
            reason: "no permission requirement configured".into(),
        };
    }
    if required.iter().any(|p| granted.contains(p)) {
        PolicyDecision::Allowed
    } else {
        PolicyDecision::Denied {
            reason: format!(
                "missing one of: {}",
                required
                    .iter()
                    .map(|p| p.key())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

// --- cross-entity link reads -------------------------------------------------
//
// A resolved link label is a read of the target (Wave 55 decision 3), so a
// link panel's authority is the target module's own `View` gate, plus the
// record-scoped layers that already narrow that gate (vault folder grants,
// board membership). One value carries every answer so the document,
// password and asset panels cannot ask a weaker question than the target's
// own route asks.

/// What the caller of a link list may read, derived once from the
/// principal. The module flags mirror the target route's own
/// `require_permission(.., Action::View)`; `user_id` and `role_ids` are the
/// inputs those record-scoped gates need (board membership, category
/// grants).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkViewScope {
    pub documents: bool,
    pub passwords: bool,
    pub clients: bool,
    pub tickets: bool,
    pub kb_articles: bool,
    pub assets: bool,
    pub secrets: bool,
    /// Quotes and contracts ride the Commercial view gate (issue #406).
    pub quotes: bool,
    pub contracts: bool,
    pub user_id: Uuid,
    pub role_ids: Vec<Uuid>,
}

impl LinkViewScope {
    /// The scope a principal's permissions entitle them to.
    pub fn for_principal(principal: &crate::entities::Principal) -> Self {
        Self::from_permissions(
            &principal.permissions,
            principal.user.id,
            principal.roles.iter().map(|r| r.id).collect(),
        )
    }

    pub fn from_permissions(
        permissions: &[Permission],
        user_id: Uuid,
        role_ids: Vec<Uuid>,
    ) -> Self {
        let may_view = |module: Module| {
            check(
                permissions,
                Permission::Matrix {
                    module,
                    action: Action::View,
                },
            )
            .is_allowed()
        };
        Self {
            documents: may_view(Module::Documents),
            passwords: may_view(Module::Passwords),
            clients: may_view(Module::Clients),
            tickets: may_view(Module::Tickets),
            kb_articles: may_view(Module::Kb),
            // Assets ride the Clients matrix (`routes/assets.rs`), so the
            // asset kind answers to the same gate the asset route asks.
            assets: may_view(Module::Clients),
            secrets: may_view(Module::Secrets),
            quotes: may_view(Module::Commercial),
            contracts: may_view(Module::Commercial),
            user_id,
            role_ids,
        }
    }

    /// The module answer for one link kind. Every kind has a flag — a new
    /// kind cannot be added without deciding its gate here.
    pub const fn may_view_module(&self, kind: crate::entities::LinkKind) -> bool {
        use crate::entities::LinkKind;
        match kind {
            LinkKind::Document => self.documents,
            LinkKind::Password => self.passwords,
            LinkKind::Client => self.clients,
            LinkKind::Ticket => self.tickets,
            LinkKind::KbArticle => self.kb_articles,
            LinkKind::Asset => self.assets,
            LinkKind::Secret => self.secrets,
            LinkKind::Quote => self.quotes,
            LinkKind::Contract => self.contracts,
        }
    }
}

// --- portal v1 role policy ---------------------------------------------------
//
// Portal authorization is deliberately NOT the staff permission matrix:
// portal users are client personnel whose entire grant is "their own
// client's tickets on exposed boards". These checks are the single
// authorization entry point for /api/portal/* — unit-tested, exhaustive.

/// Everything a portal session may attempt. There is no create/close/
/// assign/etc.: v1 portal is strictly view + reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortalAction {
    /// List/read tickets of the caller's own client on exposed boards.
    ViewTickets,
    /// Reply to a ticket of the caller's own client. The reply is ALWAYS
    /// created as a `client_visible` note regardless of tier.
    PostReply,
    /// Read `in_house_update` notes. Allowed ONLY for the it_manager tier;
    /// the notes whitelist still hard-excludes `internal` for every tier
    /// (see `notes::visible_kinds` — this action widens by one kind, never
    /// two).
    ViewInHouseUpdates,
    /// List/read the caller's client's invoices (Portal v2). Void and
    /// draft documents stay staff-internal; the query layer hides them.
    ViewInvoices,
    /// Record a payment against the caller's client's invoice through the
    /// `PaymentProvider` seam (Portal v2). With the built-in none-mode
    /// provider this is LEDGER-ONLY: no card processor is charged, the
    /// receipt records that the client settled the amount.
    PayInvoice,
    /// Browse/search client-facing KB articles and categories (Portal
    /// v2). The effective gate is published AND article flag AND category
    /// flag — the query layer owns it, this decides the tier may ask.
    ViewKb,
    /// Request an appointment slot against published availability and
    /// cancel own pending requests (Portal v2). Staff approve/decline is
    /// a STAFF action outside this matrix.
    RequestAppointment,
    /// List/read the caller's client's quotes (Portal v2 / Wave 34).
    /// Drafts stay staff-internal; the query layer hides them.
    ViewQuotes,
    /// Approve (accept) or decline a SENT quote of the caller's own
    /// client. Binds the SAME lifecycle legs as the staff quote flow —
    /// sent → accepted | declined — via the same transition guard; the
    /// conversion-to-invoice seam stays a staff action.
    DecideQuotes,
}

impl PortalAction {
    /// Wire key for the portal-tier preset registry (roles surface).
    pub const fn as_str(self) -> &'static str {
        match self {
            PortalAction::ViewTickets => "view_tickets",
            PortalAction::PostReply => "post_reply",
            PortalAction::ViewInHouseUpdates => "view_in_house_updates",
            PortalAction::ViewInvoices => "view_invoices",
            PortalAction::PayInvoice => "pay_invoice",
            PortalAction::ViewKb => "view_kb",
            PortalAction::RequestAppointment => "request_appointment",
            PortalAction::ViewQuotes => "view_quotes",
            PortalAction::DecideQuotes => "decide_quotes",
        }
    }

    /// Every portal capability, stable order for the registry.
    pub const ALL: [PortalAction; 9] = [
        PortalAction::ViewTickets,
        PortalAction::PostReply,
        PortalAction::ViewInHouseUpdates,
        PortalAction::ViewInvoices,
        PortalAction::PayInvoice,
        PortalAction::ViewKb,
        PortalAction::RequestAppointment,
        PortalAction::ViewQuotes,
        PortalAction::DecideQuotes,
    ];
}

/// The tier×capability matrix in isolation. Single source of truth: the
/// portal tier presets in the roles surface (RB1, ADR 0004) render their
/// capability lists from this table, and `check_portal` enforces it — the
/// rendered roster and the enforced rules cannot drift apart.
pub const fn portal_tier_allows(role: crate::entities::PortalRole, action: PortalAction) -> bool {
    use crate::entities::PortalRole;
    match action {
        PortalAction::ViewTickets
        | PortalAction::PostReply
        | PortalAction::ViewInvoices
        | PortalAction::PayInvoice
        | PortalAction::ViewKb
        | PortalAction::RequestAppointment
        | PortalAction::ViewQuotes
        | PortalAction::DecideQuotes => true,
        PortalAction::ViewInHouseUpdates => matches!(role, PortalRole::ItManager),
    }
}

/// The single portal authorization entry point. Denials carry the reason
/// for audit + API error surfaces. Note that client/board scoping is NOT
/// decided here — callers must additionally constrain queries to the
/// authenticated portal user's client_id and exposed boards; this function
/// decides what the TIER may do, the query layer decides WHICH rows exist.
pub fn check_portal(role: crate::entities::PortalRole, action: PortalAction) -> PolicyDecision {
    if portal_tier_allows(role, action) {
        PolicyDecision::Allowed
    } else {
        PolicyDecision::Denied {
            reason: format!(
                "portal tier '{}' does not include this capability",
                role.as_str()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::PortalRole;

    /// The link read scope is the target modules' own view gates: a role
    /// without `documents:view` still resolves ticket labels, and the asset
    /// kind answers to Clients because the asset route does.
    #[test]
    fn link_view_scope_mirrors_each_target_modules_view_gate() {
        use crate::entities::LinkKind;
        let nil = Uuid::nil();

        let tech =
            LinkViewScope::from_permissions(&BuiltinRole::Technician.permissions(), nil, vec![]);
        assert!(
            !tech.documents,
            "technicians hold no documents grant, so a document label is not theirs"
        );
        assert!(tech.tickets);
        assert!(tech.kb_articles);
        assert!(tech.passwords);
        assert!(tech.secrets);
        assert!(tech.clients);
        assert!(tech.assets, "assets answer to the Clients matrix");

        let readonly =
            LinkViewScope::from_permissions(&BuiltinRole::ReadOnly.permissions(), nil, vec![]);
        for kind in [
            LinkKind::Document,
            LinkKind::Password,
            LinkKind::Client,
            LinkKind::Ticket,
            LinkKind::KbArticle,
            LinkKind::Asset,
            LinkKind::Secret,
        ] {
            assert!(
                readonly.may_view_module(kind),
                "read_only holds every view, {kind:?} included"
            );
        }

        let docs_only = LinkViewScope::from_permissions(
            &[Permission::Matrix {
                module: Module::Documents,
                action: Action::View,
            }],
            nil,
            vec![],
        );
        assert!(docs_only.may_view_module(LinkKind::Document));
        for kind in [
            LinkKind::Password,
            LinkKind::Client,
            LinkKind::Ticket,
            LinkKind::KbArticle,
            LinkKind::Asset,
            LinkKind::Secret,
        ] {
            assert!(
                !docs_only.may_view_module(kind),
                "{kind:?} must stay behind its own gate"
            );
        }
    }

    #[test]
    fn every_portal_tier_may_view_and_reply() {
        for role in [
            PortalRole::Contact,
            PortalRole::Approver,
            PortalRole::ItManager,
        ] {
            assert!(check_portal(role, PortalAction::ViewTickets).is_allowed());
            assert!(check_portal(role, PortalAction::PostReply).is_allowed());
            // Portal v2: invoices (view + pay), KB self-service, and
            // appointment requests are client-wide abilities — every
            // tier holds them, query scoping does the rest.
            assert!(check_portal(role, PortalAction::ViewInvoices).is_allowed());
            assert!(check_portal(role, PortalAction::PayInvoice).is_allowed());
            assert!(check_portal(role, PortalAction::ViewKb).is_allowed());
            assert!(check_portal(role, PortalAction::RequestAppointment).is_allowed());
        }
    }

    #[test]
    fn only_it_manager_reads_in_house_updates() {
        assert!(check_portal(PortalRole::ItManager, PortalAction::ViewInHouseUpdates).is_allowed());
        for role in [PortalRole::Contact, PortalRole::Approver] {
            let decision = check_portal(role, PortalAction::ViewInHouseUpdates);
            assert!(decision.is_allowed().not(), "{role:?} must be denied");
        }
    }

    /// The binding v1 rule: the IT-manager tier widens visibility to
    /// in-house updates and NEVER to internal notes. Pinned at the policy
    /// layer (in addition to `notes`) so both enforcement surfaces must
    /// agree before a regression can ship.
    #[test]
    fn it_manager_widening_stops_at_internal() {
        use crate::notes::{visible_kinds, visible_to, NoteAudience};
        let kinds = visible_kinds(NoteAudience::PortalItManager);
        assert!(kinds.contains(&crate::status::NoteKind::InHouseUpdate));
        assert!(kinds.contains(&crate::status::NoteKind::ClientVisible));
        assert!(kinds
            .iter()
            .all(|k| *k != crate::status::NoteKind::Internal));
        assert!(visible_to(
            crate::status::NoteKind::Internal,
            NoteAudience::PortalItManager
        )
        .not());
    }

    #[test]
    fn technician_can_create_tickets_but_not_delete_clients() {
        let tech = BuiltinRole::Technician.permissions();
        assert!(check(
            &tech,
            Permission::Matrix {
                module: Module::Tickets,
                action: Action::Create
            }
        )
        .is_allowed());
        assert!(check(
            &tech,
            Permission::Matrix {
                module: Module::Clients,
                action: Action::Delete
            }
        )
        .is_allowed()
        .not());
    }

    #[test]
    fn owner_holds_every_matrix_permission() {
        let owner = BuiltinRole::Owner.permissions();
        for m in Module::ALL {
            for a in Action::ALL {
                assert!(check(
                    &owner,
                    Permission::Matrix {
                        module: m,
                        action: a
                    }
                )
                .is_allowed());
            }
        }
        assert!(check(&owner, Permission::ManageUsers).is_allowed());
    }

    #[test]
    fn read_only_cannot_edit_anything() {
        let ro = BuiltinRole::ReadOnly.permissions();
        for m in Module::ALL {
            for a in [Action::Create, Action::Edit, Action::Delete, Action::Export] {
                assert!(
                    check(
                        &ro,
                        Permission::Matrix {
                            module: m,
                            action: a
                        }
                    )
                    .is_allowed()
                    .not(),
                    "{m:?}:{a:?} should be denied"
                );
            }
        }
    }

    // --- RB1 preset roster (ADR 0004, Wave 13 lane 6) ---------------------

    /// The audit preset: full view matrix + the audit trail special, and
    /// every write action denied. Reveal-style edits (passwords) stay out
    /// because edit is never granted.
    #[test]
    fn auditor_sees_everything_including_audit_trail_but_writes_nothing() {
        let auditor = BuiltinRole::Auditor.permissions();
        for m in Module::ALL {
            assert!(
                check(
                    &auditor,
                    Permission::Matrix {
                        module: m,
                        action: Action::View
                    }
                )
                .is_allowed(),
                "{m:?}:view should be granted"
            );
            for a in [Action::Create, Action::Edit, Action::Delete, Action::Export] {
                assert!(
                    check(
                        &auditor,
                        Permission::Matrix {
                            module: m,
                            action: a
                        }
                    )
                    .is_allowed()
                    .not(),
                    "{m:?}:{a:?} should be denied for auditor"
                );
            }
        }
        assert!(check(&auditor, Permission::ViewAuditLog).is_allowed());
        assert!(check(&auditor, Permission::ViewFinancials)
            .is_allowed()
            .not());
    }

    /// A plain read-only viewer holds NO audit-trail access — that is what
    /// distinguishes the auditor preset from read_only.
    #[test]
    fn read_only_holds_no_audit_trail_access() {
        assert!(check(
            &BuiltinRole::ReadOnly.permissions(),
            Permission::ViewAuditLog
        )
        .is_allowed()
        .not());
    }

    /// The bookkeeper preset: full invoicing control + the two financial
    /// specials, and no ticket-working grants.
    #[test]
    fn bookkeeper_runs_invoicing_and_sees_financials_but_never_works_tickets() {
        let bookkeeper = BuiltinRole::Bookkeeper.permissions();
        assert!(check(&bookkeeper, Permission::ViewFinancials).is_allowed());
        assert!(check(&bookkeeper, Permission::ManageBilling).is_allowed());
        for a in Action::ALL {
            assert!(
                check(
                    &bookkeeper,
                    Permission::Matrix {
                        module: Module::Invoicing,
                        action: a
                    }
                )
                .is_allowed(),
                "invoicing:{a:?} should be granted"
            );
        }
        assert!(check(
            &bookkeeper,
            Permission::Matrix {
                module: Module::Tickets,
                action: Action::Create
            }
        )
        .is_allowed()
        .not());
        assert!(check(
            &bookkeeper,
            Permission::Matrix {
                module: Module::Tickets,
                action: Action::Edit
            }
        )
        .is_allowed()
        .not());
    }

    /// The senior-tech preset: a strict super-set of Technician (minus new
    /// grants the technician never had), with ticket close authority and
    /// time approvals — but deliberately NO financial visibility.
    #[test]
    fn senior_tech_escalates_tickets_and_time_but_not_financials() {
        let tech = BuiltinRole::Technician.permissions();
        let senior = BuiltinRole::SeniorTech.permissions();
        for p in &tech {
            assert!(
                senior.contains(p),
                "senior tech must hold every technician grant ({})",
                p.key()
            );
        }
        assert!(check(
            &senior,
            Permission::Matrix {
                module: Module::Tickets,
                action: Action::Delete
            }
        )
        .is_allowed());
        assert!(check(
            &senior,
            Permission::Matrix {
                module: Module::Tickets,
                action: Action::Export
            }
        )
        .is_allowed());
        assert!(check(&senior, Permission::ApproveTime).is_allowed());
        // The RB2 headline: no preset below owner/admin carries financial:read
        // unless it is the bookkeeper.
        assert!(check(&senior, Permission::ViewFinancials)
            .is_allowed()
            .not());
        assert!(check(&tech, Permission::ViewFinancials).is_allowed().not());
        assert!(check(
            &BuiltinRole::Dispatcher.permissions(),
            Permission::ViewFinancials
        )
        .is_allowed()
        .not());
    }

    /// Stock movements are their own grant, `stock:move`: the technician runs
    /// the on-site parts workflow and holds it, the back-office presets that
    /// moved stock before keep it, and no read-only or financial-only preset
    /// does — a viewer cannot drain a shelf with a matrix read grant.
    #[test]
    fn technician_holds_move_stock_and_a_read_only_preset_does_not() {
        assert_eq!(Permission::MoveStock.key(), "stock:move");
        for role in [
            BuiltinRole::Owner,
            BuiltinRole::Admin,
            BuiltinRole::Dispatcher,
            BuiltinRole::SeniorTech,
            BuiltinRole::Technician,
        ] {
            assert!(
                check(&role.permissions(), Permission::MoveStock).is_allowed(),
                "{role:?} must move stock"
            );
        }
        for role in [
            BuiltinRole::Bookkeeper,
            BuiltinRole::Auditor,
            BuiltinRole::ReadOnly,
        ] {
            assert!(
                check(&role.permissions(), Permission::MoveStock)
                    .is_allowed()
                    .not(),
                "{role:?} must not move stock"
            );
        }
        // The technician's parts workflow is not a commercial-edit grant.
        assert!(check(
            &BuiltinRole::Technician.permissions(),
            Permission::Matrix {
                module: Module::Commercial,
                action: Action::Edit
            }
        )
        .is_allowed()
        .not());
    }

    /// The shipped preset roster is exactly the eight ADR-0004 roles and
    /// every one parses from its storage spelling (round-trip).
    #[test]
    fn preset_roster_is_pinned_and_round_trips() {
        assert_eq!(BuiltinRole::PRESETS.len(), 8);
        for role in BuiltinRole::PRESETS {
            assert_eq!(BuiltinRole::parse_preset(role.as_str()), Some(role));
        }
        assert_eq!(
            BuiltinRole::parse_preset("Senior Tech"),
            Some(BuiltinRole::SeniorTech)
        );
        assert_eq!(BuiltinRole::parse_preset("nope"), None);
    }

    /// `financial:read` is its own wire key (ADR 0004 RB2) — not a
    /// `special:` name, so custom roles address it like a matrix grant.
    #[test]
    fn financial_permission_carries_the_financial_read_key() {
        assert_eq!(Permission::ViewFinancials.key(), "financial:read");
    }

    /// Payroll is people's hours and identifiers. Its pair carries its own
    /// wire keys, is held by Owner/Admin by default (documented presets) and
    /// is NOT widened onto any other shipped preset — a technician,
    /// dispatcher, bookkeeper, auditor or read-only member does not gain
    /// payroll access on upgrade without someone deciding to grant it.
    #[test]
    fn tax_permissions_are_explicit_and_scoped() {
        assert_eq!(Permission::ViewTax.key(), "tax:read");
        assert_eq!(Permission::ManageTax.key(), "tax:manage");
        for role in [BuiltinRole::Owner, BuiltinRole::Admin] {
            assert!(check(&role.permissions(), Permission::ViewTax).is_allowed());
            assert!(check(&role.permissions(), Permission::ManageTax).is_allowed());
        }
        for role in [BuiltinRole::Bookkeeper, BuiltinRole::Auditor] {
            assert!(check(&role.permissions(), Permission::ViewTax).is_allowed());
            assert!(!check(&role.permissions(), Permission::ManageTax).is_allowed());
        }
        for role in [
            BuiltinRole::Dispatcher,
            BuiltinRole::Technician,
            BuiltinRole::SeniorTech,
            BuiltinRole::ReadOnly,
        ] {
            assert!(!check(&role.permissions(), Permission::ViewTax).is_allowed());
            assert!(!check(&role.permissions(), Permission::ManageTax).is_allowed());
        }
    }

    #[test]
    fn esign_permissions_are_explicit_and_not_widened_across_presets() {
        assert_eq!(Permission::ViewEsign.key(), "esign:read");
        assert_eq!(Permission::ManageEsign.key(), "esign:manage");
        assert_ne!(Permission::ViewEsign, Permission::ManageEsign);
        for role in [BuiltinRole::Owner, BuiltinRole::Admin] {
            for perm in [Permission::ViewEsign, Permission::ManageEsign] {
                assert!(
                    check(&role.permissions(), perm).is_allowed(),
                    "{role:?} must hold {} by default",
                    perm.key()
                );
            }
        }
        for role in [
            BuiltinRole::Dispatcher,
            BuiltinRole::SeniorTech,
            BuiltinRole::Technician,
            BuiltinRole::Bookkeeper,
            BuiltinRole::Auditor,
            BuiltinRole::ReadOnly,
        ] {
            for perm in [Permission::ViewEsign, Permission::ManageEsign] {
                assert!(
                    !check(&role.permissions(), perm).is_allowed(),
                    "{role:?} must not carry {} by default",
                    perm.key()
                );
            }
        }
    }

    #[test]
    fn payroll_permissions_are_explicit_and_not_widened_across_presets() {
        assert_eq!(Permission::ViewPayrollExports.key(), "payroll:read");
        assert_eq!(Permission::ManagePayrollExports.key(), "payroll:manage");
        assert_ne!(
            Permission::ViewPayrollExports,
            Permission::ManagePayrollExports
        );
        for role in [BuiltinRole::Owner, BuiltinRole::Admin] {
            for perm in [
                Permission::ViewPayrollExports,
                Permission::ManagePayrollExports,
            ] {
                assert!(
                    check(&role.permissions(), perm).is_allowed(),
                    "{role:?} must hold {} by default",
                    perm.key()
                );
            }
        }
        for role in [
            BuiltinRole::Dispatcher,
            BuiltinRole::SeniorTech,
            BuiltinRole::Technician,
            BuiltinRole::Bookkeeper,
            BuiltinRole::Auditor,
            BuiltinRole::ReadOnly,
        ] {
            for perm in [
                Permission::ViewPayrollExports,
                Permission::ManagePayrollExports,
            ] {
                assert!(
                    !check(&role.permissions(), perm).is_allowed(),
                    "{role:?} must not carry {} by default",
                    perm.key()
                );
            }
        }
    }

    /// Wave 47 lane A6: org usage is read by org members through their own
    /// membership (the endpoint needs no permission for a human), so the
    /// `org_usage:read` permission exists for SERVICE ACCOUNTS and custom
    /// roles — which is exactly why no shipped preset carries it. An owner
    /// or admin reads usage as a member like everyone else. Pinned because
    /// a preset grant here would read as "humans need a special grant to
    /// see their own usage", and the next lane copying the pattern from a
    /// preset would make that true.
    #[test]
    fn org_usage_read_is_a_machine_grant_no_preset_carries_it() {
        assert_eq!(Permission::ViewOrgUsage.key(), "org_usage:read");
        for role in BuiltinRole::PRESETS {
            assert!(
                !role.permissions().contains(&Permission::ViewOrgUsage),
                "{role:?} must not carry org_usage:read by default"
            );
        }
    }

    /// Wave 47 lane A8: the same shape as A6 — a human owner/admin manages a
    /// custom domain through the Admin matrix (`admin:edit`), and a human
    /// member reads it by membership. The two operational grants exist for
    /// SERVICE ACCOUNTS and custom roles, so no shipped preset carries them;
    /// a preset grant would read as "humans need a special permission to
    /// manage their own domain", and the next lane copying the pattern would
    /// make it so.
    #[test]
    fn org_custom_domain_grants_are_machine_only_no_preset_carries_them() {
        assert_eq!(
            Permission::ViewOrgCustomDomain.key(),
            "org_custom_domain:read"
        );
        assert_eq!(
            Permission::ManageOrgCustomDomain.key(),
            "org_custom_domain:manage"
        );
        for role in BuiltinRole::PRESETS {
            for perm in [
                Permission::ViewOrgCustomDomain,
                Permission::ManageOrgCustomDomain,
            ] {
                assert!(
                    !role.permissions().contains(&perm),
                    "{role:?} must not carry {} by default",
                    perm.key()
                );
            }
        }
    }

    /// Wave 52 lane R12: the observability reader follows the A6/A8 precedent —
    /// a module-namespaced read grant that exists for machine principals and
    /// custom roles, carried by no shipped preset (a human auditor already
    /// reads the trail through `special:view_audit_log`, and a preset grant
    /// would read as "humans need a permission to see their own audit log").
    #[test]
    fn observability_read_is_a_machine_grant_no_preset_carries_it() {
        assert_eq!(Permission::ViewObservability.key(), "observability:read");
        for role in BuiltinRole::PRESETS {
            assert!(
                !role.permissions().contains(&Permission::ViewObservability),
                "{role:?} must not carry observability:read by default"
            );
        }
    }

    /// Wave 52 lane R16: the directory pair is the same shape as R12's
    /// observability reader, with a write half. Both wire keys are module
    /// namespaced, both exist for machine principals and custom roles, and no
    /// shipped preset carries either one — a human manager reads the roster
    /// through `special:manage_users` and writes it through
    /// `special:manage_roles`, exactly as before this lane.
    ///
    /// The negative half is the point: if a preset carried the write grant,
    /// every org in the product would be delegating role assignment on the day
    /// it upgraded, without anyone deciding to.
    #[test]
    fn directory_group_grants_are_machine_grants_that_no_preset_carries() {
        assert_eq!(
            Permission::ViewDirectoryGroups.key(),
            "directory_groups:read"
        );
        assert_eq!(
            Permission::ManageDirectoryGroups.key(),
            "directory_groups:write"
        );
        assert_ne!(
            Permission::ViewDirectoryGroups,
            Permission::ManageDirectoryGroups
        );
        // Neither is any admin special, by identity rather than by name: the
        // specials are their own variants and a plugin vocabulary that named
        // one would be the fork this lane exists to avoid.
        for special in [
            Permission::ManageUsers,
            Permission::ManageRoles,
            Permission::ManagePlugins,
            Permission::ManageApiKeys,
        ] {
            assert_ne!(Permission::ViewDirectoryGroups, special);
            assert_ne!(Permission::ManageDirectoryGroups, special);
        }
        for role in BuiltinRole::PRESETS {
            for grant in [
                Permission::ViewDirectoryGroups,
                Permission::ManageDirectoryGroups,
            ] {
                assert!(
                    !role.permissions().contains(&grant),
                    "{role:?} must not carry {} by default",
                    grant.key()
                );
            }
        }
    }

    // --- RB1 portal tier roster -------------------------------------------

    /// Wave 47 lane A7: the same shape as A6/A8. A human member reads the
    /// suspension notice state through their own membership, and an owner or
    /// admin manages it through the Admin matrix (`admin:edit` — the gate org
    /// settings use), so the one operational grant exists for SERVICE
    /// ACCOUNTS and custom roles. A preset grant here would read as "humans
    /// need a special permission to see a notice about their own org", and
    /// the next lane copying the pattern would make it true.
    #[test]
    fn org_suspension_read_is_a_machine_grant_no_preset_carries_it() {
        assert_eq!(Permission::ViewOrgSuspension.key(), "org_suspension:read");
        for role in BuiltinRole::PRESETS {
            assert!(
                !role.permissions().contains(&Permission::ViewOrgSuspension),
                "{role:?} must not carry org_suspension:read by default"
            );
        }
    }

    /// The portal tier matrix rendered by the roles surface must agree
    /// with the enforcement entry point for EVERY tier × capability cell.
    #[test]
    fn portal_tier_registry_agrees_with_enforcement() {
        use crate::entities::PortalRole;
        for tier in [
            PortalRole::Contact,
            PortalRole::Approver,
            PortalRole::ItManager,
        ] {
            for action in PortalAction::ALL {
                let enforced = check_portal(tier, action).is_allowed();
                let registry = portal_tier_allows(tier, action);
                assert_eq!(
                    enforced, registry,
                    "portal registry drift: {tier:?} × {action:?}"
                );
            }
        }
    }

    /// The two lower tiers never widen to in-house updates, whatever the
    /// registry refactor does (pinning the v1 invariant at the matrix).
    #[test]
    fn portal_it_manager_widening_stays_exact() {
        use crate::entities::PortalRole;
        assert!(portal_tier_allows(
            PortalRole::ItManager,
            PortalAction::ViewInHouseUpdates
        ));
        assert!(portal_tier_allows(PortalRole::Contact, PortalAction::ViewInHouseUpdates).not());
        assert!(portal_tier_allows(PortalRole::Approver, PortalAction::ViewInHouseUpdates).not());
    }

    trait Not {
        fn not(self) -> Self;
    }
    impl Not for bool {
        fn not(self) -> Self {
            !self
        }
    }

    // --- board-level RBAC matrix --------------------------

    use BoardOp as Op;
    use BoardRole as Role;

    fn org(verdict: bool) -> PolicyDecision {
        if verdict {
            PolicyDecision::Allowed
        } else {
            PolicyDecision::Denied {
                reason: "org-level denial".into(),
            }
        }
    }

    /// The complete expected role×operation matrix in isolation. Every cell
    /// is spelled out — no computed shortcuts — so a semantic change to any
    /// single cell fails this table loudly.
    fn expected_role_allows(role: Role, op: Op) -> bool {
        match (role, op) {
            (Role::Viewer, Op::View) => true,
            (Role::Viewer, Op::CreateTicket) => false,
            (Role::Viewer, Op::WorkTicket) => false,
            (Role::Viewer, Op::CloseTicket) => false,
            (Role::Viewer, Op::ConfigureBoard) => false,
            (Role::Viewer, Op::ManageMembers) => false,
            (Role::Member, Op::View) => true,
            (Role::Member, Op::CreateTicket) => true,
            (Role::Member, Op::WorkTicket) => true,
            (Role::Member, Op::CloseTicket) => false,
            (Role::Member, Op::ConfigureBoard) => false,
            (Role::Member, Op::ManageMembers) => false,
            (Role::Admin, Op::View) => true,
            (Role::Admin, Op::CreateTicket) => true,
            (Role::Admin, Op::WorkTicket) => true,
            (Role::Admin, Op::CloseTicket) => true,
            (Role::Admin, Op::ConfigureBoard) => true,
            (Role::Admin, Op::ManageMembers) => true,
        }
    }

    /// Exhaustive: 3 roles × 6 operations in isolation.
    #[test]
    fn board_role_operation_matrix_is_exhaustive_and_pinned() {
        for role in Role::ALL {
            for op in [
                Op::View,
                Op::CreateTicket,
                Op::WorkTicket,
                Op::CloseTicket,
                Op::ConfigureBoard,
                Op::ManageMembers,
            ] {
                assert_eq!(
                    board_role_allows(role, op),
                    expected_role_allows(role, op),
                    "{role:?} × {op:?} deviates from the pinned matrix"
                );
            }
        }
    }

    /// Exhaustive: 4 membership states × 6 ops × 2 org verdicts = 48
    /// compositions. Pins all three composition rules: passthrough without
    /// membership, deny-wins narrowing with one, and never-expanding.
    #[test]
    fn board_scope_composition_matrix_is_exhaustive() {
        let memberships: [Option<Role>; 4] = [
            None,
            Some(Role::Viewer),
            Some(Role::Member),
            Some(Role::Admin),
        ];
        for role in memberships {
            for op in [
                Op::View,
                Op::CreateTicket,
                Op::WorkTicket,
                Op::CloseTicket,
                Op::ConfigureBoard,
                Op::ManageMembers,
            ] {
                for org_allows in [true, false] {
                    let verdict = authorize_board_scoped(org(org_allows), role, op);
                    let expected = match role {
                        // Rule 1: no row ⇒ org verdict passes through.
                        None => org_allows,
                        // Rules 2+3: allowed only when BOTH layers allow.
                        Some(r) => org_allows && expected_role_allows(r, op),
                    };
                    assert_eq!(
                        verdict.is_allowed(),
                        expected,
                        "membership={role:?} op={op:?} org_allows={org_allows}"
                    );
                }
            }
        }
    }

    /// Deny wins even against an org superuser: an explicit viewer row on a
    /// board blocks ticket creation that the org matrix would grant.
    #[test]
    fn board_deny_beats_org_allow() {
        let verdict = authorize_board_scoped(
            PolicyDecision::Allowed,
            Some(Role::Viewer),
            Op::CreateTicket,
        );
        match verdict {
            PolicyDecision::Denied { reason } => assert!(reason.contains("viewer")),
            other => panic!("expected denial, got {other:?}"),
        }
    }

    /// A membership row never grants past an org-level denial.
    #[test]
    fn board_allow_never_expands_org_deny() {
        let verdict = authorize_board_scoped(
            PolicyDecision::Denied {
                reason: "missing permission".into(),
            },
            Some(Role::Admin),
            Op::View,
        );
        assert!(!verdict.is_allowed());
    }

    /// Round-trips through the storage representation.
    #[test]
    fn board_role_parse_round_trips_as_str() {
        for role in Role::ALL {
            assert_eq!(BoardRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(BoardRole::parse("superuser"), None);
    }
}
