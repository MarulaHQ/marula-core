//! OpenAPI document assembly + Scalar UI. The spec is generated from the
//! handlers — never hand-written (§2 tooling doctrine). The generated TS
//! SDK (packages/sdk) is produced from this same document.
//!
//! ## Versioning stance (the private build tracker U1, policy §2/§3)
//!
//! `/api/v1` is the CONTRACT: [`canonicalize_paths`] rewrites every
//! documented `/api/*` key onto its `/api/v1` twin at assembly time so the
//! served document and the committed SDK snapshot describe v1 exclusively.
//! Legacy aliases (see routes::mod) remain reachable at runtime but are
//! deliberately ABSENT from the spec — an alias is removed no earlier than
//! the next major version once its deprecation ships in release notes.
//!
//! Non-purpose: no multi-version documentation yet. When a second API
//! generation eventually exists, its paths must be listed alongside v1's
//! (never swapped); if any future handler ever annotates itself with a
//! versioned literal (`/api/vN/...`, N ≠ unset), it MUST be excluded here —
//! the rewrite therefore skips keys that already start with `/api/v`.

use crate::state::AppState;
use axum::{routing::get, Router};
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    // The document's version is the release it was built from, so a consumer
    // pinning a tag can compare the two. It used to be the literal "0.1.0",
    // which no release ever matched — utoipa's own default reads
    // CARGO_PKG_VERSION at macro-expansion time, which is utoipa's version,
    // so the version is always stated here explicitly.
    info(title = "Marula Core API", version = env!("CARGO_PKG_VERSION"),
         description = "The single write surface for Project Marula. \
                        All mutations flow through this API and emit domain events."),
    paths(
        crate::auth::handlers::register,
        crate::auth::handlers::login,
        crate::auth::handlers::refresh,
        crate::auth::handlers::logout,
        crate::auth::handlers::me,
        crate::routes::clients::list,
        crate::routes::clients::create,
        crate::routes::clients::get_one,
        crate::routes::clients::get_lifecycle,
        crate::routes::clients::change_lifecycle,
        crate::routes::clients::completeness,
        crate::routes::clients::list_sites,
        crate::routes::clients::create_site,
        crate::routes::clients::archive_site,
        crate::routes::clients::list_contacts,
        crate::routes::clients::contact_activity,
        crate::routes::clients::create_contact,
        crate::routes::clients::list_assets,
        crate::routes::clients::create_asset,
        crate::routes::boards::list,
        crate::routes::boards::create,
        crate::routes::board_access::nav,
        crate::routes::board_access::list_groups,
        crate::routes::board_access::create_group,
        crate::routes::board_access::update_group,
        crate::routes::board_access::delete_group,
        crate::routes::board_access::assign_group,
        crate::routes::board_access::list_members,
        crate::routes::board_access::upsert_member,
        crate::routes::board_access::remove_member,
        crate::routes::boards::list_statuses,
        crate::routes::boards::add_status,
        crate::routes::boards::update_status,
        crate::routes::boards::delete_status,
        crate::routes::boards::status_usage,
        crate::routes::boards::list_transitions,
        crate::routes::boards::set_transitions,
        crate::routes::boards::toggle_favorite,
        crate::routes::checklists::get_template,
        crate::routes::checklists::put_template,
        crate::routes::checklists::delete_template,
        crate::routes::custom_fields::list_defs,
        crate::routes::custom_fields::create_def,
        crate::routes::custom_fields::update_def,
        crate::routes::custom_fields::delete_def,
        crate::routes::custom_fields::set_ticket_value,
        crate::routes::custom_fields::clear_ticket_value,
        crate::routes::tickets::list,
        crate::routes::tickets::create,
        crate::routes::tickets::my_work,
        crate::routes::day_pack::day_pack_read,
        crate::routes::day_pack::list_picks,
        crate::routes::day_pack::create_pick,
        crate::routes::day_pack::delete_pick,
        crate::routes::day_pack::create_tick,
        crate::routes::day_pack::delete_tick,
        crate::routes::day_pack::list_rules,
        crate::routes::day_pack::create_rule,
        crate::routes::day_pack::patch_rule,
        crate::routes::day_pack::delete_rule,
        crate::routes::tickets::get_one,
        crate::routes::tickets::archive,
        crate::routes::tickets::patch,
        crate::routes::tickets::change_status,
        crate::routes::tickets::list_comments,
        crate::routes::tickets::add_comment,
        crate::routes::tickets::get_checklist,
        crate::routes::tickets::add_checklist_item,
        crate::routes::tickets::set_checklist_item,
        crate::routes::tickets::complete_all_checklist,
        crate::routes::tickets::get_note_draft,
        crate::routes::tickets::put_note_draft,
        crate::routes::tickets::delete_note_draft,
        crate::routes::tickets::refine_note,
        crate::routes::tickets::ticket_time_entries,
        // per-ticket email read (Wave 12 lane 6)
        crate::routes::ticket_emails::list_for_ticket,
        // workflow constructs (Wave 11 lane 9, migration 0056)
        crate::routes::tags::list_tags,
        crate::routes::tags::create_tag,
        crate::routes::tags::update_tag,
        crate::routes::tags::delete_tag,
        crate::routes::tags::list_ticket_tags,
        crate::routes::tags::apply_tag,
        crate::routes::tags::remove_tag,
        crate::routes::ticket_links::list_links,
        crate::routes::ticket_links::create_link,
        crate::routes::ticket_links::remove_link,
        crate::routes::ticket_links::get_rollup,
        crate::routes::ticket_links::merge,
        crate::routes::costs::list_cost_lines,
        crate::routes::costs::create_cost_line,
        crate::routes::costs::update_cost_line,
        crate::routes::costs::remove_cost_line,
        crate::routes::costs::list_expenses,
        crate::routes::costs::create_expense,
        crate::routes::costs::update_expense,
        crate::routes::costs::remove_expense,
        crate::routes::costs::list_candidates,
        crate::routes::costs::list_project_candidates,
        crate::routes::costs::bill_candidates,
        crate::routes::recurring::list,
        crate::routes::recurring::get_one,
        crate::routes::recurring::create,
        crate::routes::recurring::update,
        crate::routes::recurring::remove,
        crate::routes::recurring::list_runs,
        // per-client workflow overrides (Wave 12 lane 5, migration 0063)
        crate::routes::workflow_overrides::list_overrides,
        crate::routes::workflow_overrides::put_override,
        crate::routes::workflow_overrides::clear_override,
        crate::routes::workflow_overrides::get_registry,
        crate::routes::undo::undo_stack,
        crate::routes::undo::revert,
        crate::routes::timers::active,
        crate::routes::timers::working_set,
        crate::routes::timers::start,
        crate::routes::timers::pause,
        crate::routes::timers::resume,
        crate::routes::timers::stop,
        crate::routes::timers::list_entries,
        crate::routes::timers::create_entry,
        crate::routes::approvals::submit,
        crate::routes::approvals::decide,
        crate::routes::approvals::queue,
        crate::routes::approvals::history,
        crate::routes::approvals::reopen_entry,
        // Wave 41 lane 8: the one-click verdict fix.
        crate::routes::approvals::fix_entry,
        crate::routes::time::get_settings,
        crate::routes::time::put_settings,
        crate::routes::time::my_gaps,
        crate::routes::time::user_gaps,
        // Wave 39 time categories: org taxonomy + capture defaults +
        // billing-audit suggestion surfacing.
        crate::routes::time_categories::list_categories,
        crate::routes::time_categories::create_category,
        crate::routes::time_categories::update_category,
        crate::routes::time_categories::delete_category,
        crate::routes::time_categories::reorder_categories,
        crate::routes::time_categories::list_work_type_map,
        crate::routes::time_categories::upsert_work_type_map,
        crate::routes::time_categories::apply_work_type_map,
        crate::routes::time_categories::capture_defaults,
        crate::routes::time_categories::entry_suggestions,
        crate::routes::time_categories::bulk_entry_suggestions,
        // Billing verification workspace (Wave 39 lane 2, migration 0111).
        crate::routes::verification::workspace,
        crate::routes::verification::entry_action,
        crate::routes::verification::signoff,
        crate::routes::notifications::list,
        crate::routes::notifications::unread_count,
        crate::routes::notifications::mark_read,
        crate::routes::notifications::mark_read_bulk,
        crate::routes::notifications::mark_all_read,
        crate::routes::notifications::prefs_get,
        crate::routes::notifications::prefs_update,
        crate::routes::notifications::org_defaults_get,
        crate::routes::notifications::org_defaults_put,
        // Wave 34 lane 8 (p34-email-config-closeout): the mail admin surface.
        crate::email::list_inbound_holds,
        crate::email::decide_inbound_hold,
        crate::routes::email_admin::get_inbound_settings,
        crate::routes::email_admin::put_inbound_settings,
        crate::routes::email_admin::put_board_inbound_address,
        crate::routes::email_admin::get_mail_settings,
        crate::routes::email_admin::put_outbound_settings,
        crate::routes::email_admin::put_transport_credentials,
        crate::routes::email_admin::delete_transport_credentials,
        crate::routes::email_admin::get_delivery_ledger,
        crate::routes::email_admin::test_send,
        crate::routes::email_admin::put_board_identity,
        crate::routes::audit::list,
        // provenance read model (the private build tracker IF9): audit query API extended
        // with per-field write-trail provenance over migration 0043
        crate::routes::provenance::list,
        crate::routes::reports::report,
        crate::routes::dashboards::snapshot,
        // coaching scorecards (Wave 14 lane 3, R5)
        crate::routes::scorecards::me,
        crate::routes::scorecards::team,
        crate::routes::scorecards::get_user,
        crate::routes::scorecards::get_settings,
        crate::routes::scorecards::update_settings,
        crate::routes::scorecards::clients,
        crate::routes::report_defs::list,
        crate::routes::report_defs::create,
        crate::routes::report_defs::get_one,
        crate::routes::report_defs::update,
        crate::routes::report_defs::remove,
        // R6 builder: field catalog + stored-spec runs
        crate::routes::report_defs::catalog,
        crate::routes::report_defs::dataset_manifest,
        crate::routes::report_defs::run,
        crate::routes::report_defs::run_spec,
        // business-analytics reports over the #423 marts (#419-#422)
        crate::routes::analytics_reports::utilization,
        crate::routes::analytics_reports::utilization_entries,
        crate::routes::analytics_reports::mrr_variance,
        crate::routes::analytics_reports::profitability,
        crate::routes::analytics_reports::profitability_facts,
        crate::routes::analytics_reports::churn_cohorts,
        // BI analytics dataset API + connector admin (#424)
        crate::routes::analytics_datasets::list,
        crate::routes::analytics_datasets::schema,
        crate::routes::analytics_datasets::data,
        crate::routes::bi_connections::list,
        crate::routes::bi_connections::create,
        crate::routes::bi_connections::update,
        crate::routes::bi_connections::test_connection,
        crate::routes::bi_connections::rotate_credential,
        crate::routes::bi_connections::remove,
        // report authoring (Wave 46 lane 3): "describe it" → a validated draft
        crate::routes::report_authoring::author,
        // money authoring: "describe it" → a quote/contract draft
        crate::routes::money_authoring::author_quote,
        crate::routes::money_authoring::author_contract,
        crate::routes::money_authoring::extract_quote,
        crate::routes::money_authoring::extract_contract,
        crate::routes::money_authoring::change_quote,
        crate::routes::money_authoring::change_contract,
        crate::routes::money_authoring::list_clauses,
        crate::routes::money_authoring::upload_source,
        // scheduled report delivery (the private build tracker R4)
        crate::routes::report_schedules::list,
        crate::routes::report_schedules::create,
        crate::routes::report_schedules::get_one,
        crate::routes::report_schedules::update,
        crate::routes::report_schedules::remove,
        crate::routes::report_schedules::deliveries,
        // agent platform (the private build tracker Phase 3, IF8)
        crate::routes::agent_platform::capabilities_list,
        crate::routes::agent_platform::capabilities_put,
        crate::routes::agent_platform::capabilities_delete,
        crate::routes::agent_platform::skills_list,
        crate::routes::agent_platform::skills_get,
        crate::routes::agent_platform::skills_publish,
        crate::routes::agent_platform::proposals_list,
        crate::routes::agent_platform::proposals_get,
        crate::routes::agent_platform::proposals_create,
        crate::routes::agent_platform::proposals_approve,
        crate::routes::agent_platform::proposals_decline,
        crate::routes::agent_platform::proposals_withdraw,
        crate::auth::handlers::list_sessions,
        crate::auth::handlers::revoke_session,
        // Wave 19 lane 5 recovery flows (Scope B) + admin override.
        crate::auth::recovery::password_reset_request,
        crate::auth::recovery::password_reset_confirm,
        crate::auth::recovery::email_verification_request,
        crate::auth::recovery::email_verification_confirm,
        crate::auth::recovery::magic_link_request,
        crate::auth::recovery::magic_link_confirm,
        crate::routes::org_users::set_email_verified,
        crate::auth::mfa_handlers::totp_enroll_begin,
        crate::auth::mfa_handlers::totp_enroll_verify,
        crate::auth::mfa_handlers::totp_disable,
        crate::auth::mfa_handlers::regenerate_recovery_codes,
        crate::auth::mfa_handlers::step_up,
        crate::auth::mfa_handlers::admin_reset_user_factors,
        crate::auth::mfa_handlers::mfa_verify,
        crate::auth::mfa_handlers::webauthn_register_begin,
        crate::auth::mfa_handlers::webauthn_register_finish,
        crate::auth::mfa_handlers::webauthn_credentials_list,
        crate::auth::mfa_handlers::webauthn_credential_remove,
        crate::auth::mfa_handlers::webauthn_login_begin,
        crate::auth::mfa_handlers::webauthn_login_finish,
        crate::routes::oidc::providers_list,
        crate::routes::oidc::providers_upsert,
        crate::routes::oidc::providers_delete,
        crate::routes::oidc::providers_public,
        crate::routes::oidc::login_redirect,
        crate::routes::oidc::callback,
        crate::routes::oidc::link_begin,
        crate::routes::oidc::sso_exchange,
        crate::routes::edge::sources_list,
        crate::routes::edge::sources_upsert,
        crate::routes::edge::sources_delete,
        crate::routes::edge::links_list,
        crate::routes::edge::links_create,
        crate::routes::edge::links_delete,
        crate::routes::edge::exchange,
        crate::routes::oidc::presets_list,
        crate::routes::tickets::sla_status,
        crate::routes::tickets::sla_status_batch,
        crate::routes::workspace::bootstrap,
        crate::routes::sla_admin::list_calendars,
        crate::routes::sla_admin::create_calendar,
        crate::routes::sla_admin::update_calendar,
        crate::routes::sla_admin::delete_calendar,
        crate::routes::sla_admin::list_policies,
        crate::routes::sla_admin::get_ladder,
        crate::routes::sla_admin::replace_ladder,
        crate::routes::sla_admin::list_rules,
        crate::routes::sla_admin::create_rule,
        crate::routes::sla_admin::update_rule,
        crate::routes::sla_admin::delete_rule,
        crate::routes::sla_admin::test_run_rule,
        crate::routes::automation_authoring::draft_summary,
        crate::routes::manifest::get,
        crate::routes::internal::sla_verdict,
        crate::routes::internal::effects,
        crate::routes::settings::get_registry,
        crate::auth::handlers::patch_me,
        crate::routes::onboarding::get_summary,
        crate::routes::onboarding::org_step_complete,
        crate::routes::onboarding::org_step_skip,
        crate::routes::onboarding::user_step_complete,
        crate::routes::onboarding::user_step_skip,
        crate::routes::onboarding::org_reset,
        crate::routes::onboarding::user_reset,
        crate::routes::onboarding::disable,
        crate::routes::settings::org_values_get,
        // Restored: the PUT half of /api/settings/org was missing from this
        // list while the route stayed registered, so snapshots silently
        // lost it and generated SDK types rejected the settings-hub writes.
        crate::routes::settings::org_value_put,
        crate::routes::settings::user_values_get,
        crate::routes::settings::user_value_put,
        crate::routes::settings::user_email_envelope_get,
        crate::routes::settings::org_profile_get,
        crate::routes::settings::org_profile_patch,
        // labour cost rate (migration 0188): the write surface the client
        // margin report was missing
        crate::routes::user_cost_rates::get,
        crate::routes::user_cost_rates::patch,
        // org-scoped pod-visibility matrix (Wave 12 lane 6)
        crate::routes::org_config::pod_visibility_get,
        crate::routes::org_config::pod_visibility_put,
        // org resource usage + quotas (Wave 47 lane A6): read-only
        // monitoring reports. Registered on the CANONICAL generation only
        // — the `canonicalize_paths` pass rewrites their `/api/...`
        // literals onto the `/api/v1` twin, so the legacy alias mount
        // serves them without a second documented operation (the two-mount
        // rule lives in build_router).
        crate::routes::org_usage::get_org_usage,
        crate::routes::org_usage::get_org_quotas,
        crate::routes::entitlements::get_entitlement,
        crate::routes::entitlements::adopt_entitlement,
        // per-org custom domain + generic DNS verification (Wave 47 lane A8):
        // the domain-management API Core owns, vendor-agnostic by construction.
        crate::routes::org_custom_domain::get_custom_domain,
        crate::routes::org_custom_domain::set_custom_domain,
        crate::routes::org_custom_domain::verify_custom_domain,
        crate::routes::org_custom_domain::delete_custom_domain,
        // tenant suspension notice flag (Wave 47 lane A7): the informational
        // banner API for the hosted billing lifecycle. No enforcement lives
        // behind these two operations.
        crate::routes::org_suspension::get_suspension_status,
        crate::routes::org_suspension::set_suspension_status,
        // self-host services visibility (Wave 36 lane 3): owner/admin read
        // of the ops stack — health sweep, detections, link-out cards.
        crate::routes::self_host::get,
        // transport certificate lifecycle: owner/admin status + action, and
        // the tenant-scoped control-plane seam.
        crate::routes::certificates::get_settings_certificates,
        crate::routes::certificates::post_settings_certificate_action,
        crate::routes::certificates::get_org_certificates,
        crate::routes::certificates::post_org_certificate_action,
        // BYOK sealed credentials + completion seam (the private build tracker Phase 3
        // adapters lane): owner/admin-gated, instant-first write path.
        crate::routes::byok::get_ai_status,
        crate::routes::byok::put_byok_secret,
        crate::routes::byok::delete_byok_secret,
        crate::routes::byok::test_ai_connection,
        // AI availability matrix + usage ledger (Wave 18 lane 1)
        crate::routes::ai_policy::get_matrix,
        crate::routes::ai_policy::put_catalog,
        crate::routes::ai_policy::delete_catalog,
        crate::routes::ai_policy::put_org_credential,
        crate::routes::ai_policy::get_org_credentials,
        crate::routes::ai_policy::delete_org_credential,
        crate::routes::ai_policy::put_grant,
        crate::routes::ai_policy::delete_grant,
        crate::routes::ai_policy::put_cap,
        crate::routes::ai_policy::delete_cap,
        crate::routes::ai_policy::get_org_usage,
        // Decision-harness admin config (this lane)
        crate::routes::decision_config::get_decision_overview,
        crate::routes::decision_config::put_decision_features,
        crate::routes::decision_config::put_decision_config,
        crate::routes::decision_config::post_decision_preview,
        crate::routes::decision_config::get_decision_runs,
        // Plugin-surface HTTP registration (Wave 18 lane 2b)
        crate::routes::ai_policy::get_plugin_surfaces,
        crate::routes::ai_policy::put_plugin_surface,
        crate::routes::ai_policy::enable_plugin_surface,
        crate::routes::ai_policy::disable_plugin_surface,
        crate::routes::ai_policy::get_my_surfaces,
        crate::routes::ai_policy::authorize,
        crate::routes::ai_policy::put_my_credential,
        crate::routes::ai_policy::get_my_credentials,
        crate::routes::ai_policy::delete_my_credential,
        crate::routes::ai_policy::put_my_pick,
        crate::routes::ai_policy::delete_my_pick,
        crate::routes::ai_policy::put_org_pick,
        crate::routes::ai_policy::get_my_usage,
        // ChatRunner (Wave 18 lane 2)
        crate::routes::chat_runner::post_turn,
        // org user management (Wave 11 lane 2)
        crate::routes::org_users::list,
        crate::routes::org_users::invite,
        crate::routes::org_users::set_status,
        crate::routes::org_users::set_role,
        crate::routes::org_users::accept_invite,
        // role directory + preset lifecycle (Wave 13 lane 6, RB1)
        crate::routes::roles::list,
        crate::routes::roles::fork,
        crate::routes::roles::update,
        crate::routes::roles::restore,
        crate::routes::templates::list,
        crate::routes::templates::get,
        crate::routes::templates::create,
        crate::routes::templates::fork,
        crate::routes::templates::update,
        crate::routes::templates::restore,
        crate::routes::templates::delete,
        crate::routes::templates::render,
        // canned responses/snippets close-out (Wave 34 lane 3)
        crate::routes::reply_snippets::list,
        crate::routes::reply_snippets::get_by_id,
        crate::routes::reply_snippets::create,
        crate::routes::reply_snippets::fork,
        crate::routes::reply_snippets::update,
        crate::routes::reply_snippets::delete,
        crate::routes::reply_snippets::render,
        // ticket taxonomy (Wave 11 lane 3)
        crate::routes::taxonomy::list_types,
        crate::routes::taxonomy::create_type,
        crate::routes::taxonomy::update_type,
        crate::routes::taxonomy::retire_type,
        crate::routes::taxonomy::list_categories,
        crate::routes::taxonomy::create_category,
        crate::routes::taxonomy::update_category,
        crate::routes::taxonomy::reparent_category,
        crate::routes::taxonomy::retire_category,
        crate::routes::taxonomy::move_board,
        // scheduling links (Wave 11 lane 4)
        crate::routes::scheduling_links::list_groups,
        crate::routes::scheduling_links::create_group,
        crate::routes::scheduling_links::get_group,
        crate::routes::scheduling_links::update_group,
        crate::routes::scheduling_links::delete_group,
        crate::routes::scheduling_links::add_group_member,
        crate::routes::scheduling_links::remove_group_member,
        crate::routes::scheduling_links::list_meeting_types,
        crate::routes::scheduling_links::create_meeting_type,
        crate::routes::scheduling_links::update_meeting_type,
        crate::routes::scheduling_links::delete_meeting_type,
        crate::routes::scheduling_links::list_links,
        crate::routes::scheduling_links::create_link,
        crate::routes::scheduling_links::revoke_link,
        crate::routes::scheduling_links::list_link_bookings,
        crate::routes::scheduling_links::public_view,
        crate::routes::scheduling_links::public_book,
        // two-way calendar sync (Wave 14 lane 2)
        crate::routes::calendar_sync::list_connections,
        crate::routes::calendar_sync::create_connection,
        crate::routes::calendar_sync::update_connection,
        crate::routes::calendar_sync::delete_connection,
        crate::routes::calendar_sync::rotate_token,
        crate::routes::calendar_sync::run_sync,
        // delegated OAuth (Wave 34 claims close-out, claim 5)
        crate::routes::calendar_sync::authorize_start,
        crate::routes::calendar_sync::oauth_callback,
        crate::routes::calendar_sync::list_events,
        crate::routes::calendar_sync::public_feed,
        // plugin runtime v2 + marketplace registry (Wave 14 lane 5)
        crate::routes::plugins::list_catalog,
        crate::routes::plugins::get_catalog_entry,
        crate::routes::plugins::publish_catalog_entry,
        crate::routes::plugins::append_catalog_version,
        crate::routes::plugins::revoke_catalog_entry,
        crate::routes::plugins::list_installs,
        crate::routes::plugins::create_install,
        crate::routes::plugins::update_install,
        crate::routes::plugins::delete_install,
        // §4.6 plugin surface registry (Wave 34 lane 4)
        crate::routes::plugin_surface::list_widgets,
        crate::routes::plugin_surface::list_automation_actions,
        crate::routes::plugin_surface::list_report_renders,
        crate::routes::plugin_surface::list_field_validators,
        // ADR 0009 plugin & skill distribution (Wave 16 lane 7)
        crate::routes::plugin_distribution::stage_from_registry,
        crate::routes::plugin_distribution::stage_from_github,
        crate::routes::plugin_distribution::stage_from_zip,
        crate::routes::plugin_distribution::stage_from_skill,
        crate::routes::plugin_distribution::list_staged,
        crate::routes::plugin_distribution::get_staged_consent,
        crate::routes::plugin_distribution::approve_staged,
        crate::routes::plugin_distribution::refuse_staged,
        crate::routes::plugin_distribution::propose_update,
        crate::routes::plugin_distribution::get_update_proposal,
        crate::routes::plugin_distribution::consent_update,
        crate::routes::plugin_distribution::discard_update,
        crate::routes::plugin_distribution::rollback_install,
        crate::routes::plugin_distribution::revoke_install,
        crate::routes::plugin_distribution::get_install_settings,
        crate::routes::plugin_distribution::put_install_settings,
        crate::routes::plugin_distribution::list_install_provenance,
        crate::routes::plugin_distribution::list_theme_packs,
        crate::routes::plugin_distribution::delete_theme_pack,
        crate::routes::plugin_distribution::list_org_skills,
        crate::routes::plugin_distribution::set_skill_enabled,
        // Marketplace v2: verified publishers + ratings
        crate::routes::plugin_distribution::list_publishers,
        crate::routes::plugin_distribution::verify_publisher,
        crate::routes::plugin_distribution::revoke_publisher,
        crate::routes::plugin_distribution::list_ratings,
        crate::routes::plugin_distribution::put_rating,
        // Installed identity bundles (Wave 62 lane `p62-identity-lifecycle`)
        crate::routes::plugin_distribution::list_identity_bundles,
        crate::routes::plugin_distribution::enable_identity_bundle,
        crate::routes::plugin_distribution::disable_identity_bundle,
        crate::routes::plugin_distribution::revoke_identity_bundle,
        crate::routes::plugin_distribution::mint_identity_bundle_credential,
        // Stripe webhook receiver
        crate::routes::stripe_webhook::receive,
        // Transcription edge over the registered surface
        crate::routes::transcription::transcribe_attachment,
        // Ecosystem connectors + pricing feeds
        crate::routes::integrations::index,
        crate::routes::integrations::install,
        crate::routes::integrations::remove,
        crate::routes::integrations::test,
        crate::routes::integrations::voip_ingest,
        crate::routes::integrations::create_feed,
        crate::routes::integrations::apply_feed,
        // Connector read surfaces (ADR 0032/0033): the resolver every
        // contextual surface reads, and the installation-first roster.
        crate::routes::connector_actions::external_actions,
        crate::routes::connector_actions::roster,
        // Connector write surfaces (migration 0186): connection, destination
        // and capability-default mutations. Paths frozen by the contract.
        crate::routes::connector_actions::connections_create,
        crate::routes::connector_actions::connections_update,
        crate::routes::connector_actions::connections_delete,
        crate::routes::connector_actions::bindings_list,
        crate::routes::connector_actions::bindings_create,
        crate::routes::connector_actions::bindings_update,
        crate::routes::connector_actions::bindings_delete,
        crate::routes::connector_actions::capability_default_put,
        crate::routes::connector_actions::capability_default_delete,

        // Connector callbacks and the ticket share (G7/G8/G9). The four
        // callbacks are unauthenticated transport endpoints — the vendor
        // signature is the credential — and the share is a staff surface.
        crate::routes::connector_inbound::slack_interactive,
        crate::routes::connector_inbound::slack_command,
        crate::routes::connector_inbound::teams_interactive,
        crate::routes::connector_inbound::teams_messages,
        crate::routes::connector_inbound::share_ticket,
        crate::routes::portal::login,
        crate::routes::portal::refresh,
        crate::routes::portal::magic_link_request,
        crate::routes::portal::magic_link_confirm,
        crate::routes::portal::me,
        crate::routes::portal::list_tickets,
        crate::routes::portal::get_ticket,
        crate::routes::portal::reply,
        crate::routes::portal::csat_view,
        crate::routes::portal::csat_submit,
        crate::routes::portal_admin::list_portal_users,
        crate::routes::portal_admin::create_portal_user,
        crate::routes::portal_admin::patch_portal_user,
        crate::routes::portal_admin::delete_portal_user,
        crate::routes::portal_admin::list_board_exposures,
        crate::routes::portal_admin::put_board_exposure,
        crate::routes::webhook_admin::list,
        crate::routes::webhook_admin::create,
        crate::routes::webhook_admin::update,
        crate::routes::webhook_admin::remove,
        crate::routes::webhook_admin::deliveries,
        crate::routes::webhook_admin::test_fire,
        // the workflow node registry (Wave 43 lane 13)
        crate::routes::workflow_nodes::list_nodes,
        crate::routes::workflow_nodes::get_node,
        crate::routes::workflow_nodes::list_plugin_nodes,
        // the workflow run ledger (Wave 43 lane 14)
        crate::routes::backup_verification::queue,
        crate::routes::backup_verification::client_history,
        crate::routes::workflow_runs::list,
        crate::routes::workflow_runs::get,
        crate::routes::workflow_runs::list_steps,
        crate::routes::workflow_runs::retry,
        // workflow document authoring (Wave 43 lane 16)
        crate::routes::workflow_documents::list,
        crate::routes::workflow_documents::get,
        crate::routes::workflow_documents::create,
        crate::routes::workflow_documents::update,
        // workflow engine expansion: run now, simulation, schedules, tasks
        crate::routes::workflow_execution::run_manual,
        crate::routes::workflow_execution::simulate,
        crate::routes::workflow_execution::applicable,
        crate::routes::workflow_schedules::list,
        crate::routes::workflow_schedules::get,
        crate::routes::workflow_schedules::create,
        crate::routes::workflow_schedules::update,
        crate::routes::workflow_schedules::delete,
        crate::routes::workflow_schedules::list_runs,
        crate::routes::workflow_tasks::inbox,
        crate::routes::workflow_tasks::get_task,
        crate::routes::workflow_tasks::complete_task,
        crate::routes::workflow_tasks::waive_task,
        // "describe it" → a workflow draft (Wave 43 lane 17)
        crate::routes::workflow_authoring::author,
        crate::routes::workflow_authoring::authoring_skills,
        crate::routes::workflow_authoring::authoring_skill_topic,
        crate::routes::workflow_authoring::validate_workflow,
        // workflow studio templates and lifecycle (#539)
        crate::routes::workflow_templates::capabilities,
        crate::routes::workflow_templates::list,
        crate::routes::workflow_templates::get,
        crate::routes::workflow_templates::use_template,
        crate::routes::workflow_templates::fork,
        crate::routes::workflow_templates::archive,
        crate::routes::workflow_templates::restore,
        crate::routes::workflow_templates::confirm_setup,
        crate::routes::workflow_templates::update_preview,
        crate::routes::workflow_templates::update_apply,
        crate::routes::workflow_templates::update_dismiss,
        crate::routes::api_keys::list,
        crate::routes::api_keys::create,
        crate::routes::api_keys::revoke,
        // service accounts + client-certificate auth (Wave 47 lane A9)
        crate::routes::service_accounts::list,
        crate::routes::service_accounts::create,
        crate::routes::service_accounts::update,
        crate::routes::service_accounts::remove,
        crate::routes::scheduling::create_appointment,
        crate::routes::scheduling::get_appointment,
        crate::routes::scheduling::patch_appointment,
        crate::routes::scheduling::move_appointment,
        crate::routes::scheduling::cancel_appointment,
        crate::routes::scheduling::conflict_check,
        crate::routes::calendar::calendar_day,
        crate::routes::calendar::calendar_week,
        crate::routes::calendar::calendar_team,
        crate::routes::calendar::deadlines,
        crate::routes::dispatch::dispatch_day,
        crate::routes::dispatch::bulk_move,
        crate::routes::dispatch::assign,
        // dispatch v2: resource planning + travel/mileage drafts (Wave 9 lane 9)
        crate::routes::dispatch::capacity,
        crate::routes::dispatch::queue_list,
        // curated per-technician work-next queues (Wave 34 claims
        // close-out, claim 2)
        crate::routes::dispatch::work_next_list,
        crate::routes::dispatch::work_next_add,
        crate::routes::dispatch::work_next_reorder,
        crate::routes::dispatch::work_next_remove,
        // resource planning across project phases (claim 1)
        crate::routes::dispatch::phase_allocations_list,
        crate::routes::dispatch::phase_allocation_upsert,
        crate::routes::dispatch::phase_allocation_delete,
        crate::routes::dispatch::capacity_forecast,
        crate::routes::dispatch::queue_set,
        crate::routes::dispatch::queue_clear,
        crate::routes::dispatch::skills_catalog,
        crate::routes::dispatch::user_skills_replace,
        crate::routes::dispatch::match_queue,
        crate::routes::dispatch::ticket_skills_replace,
        crate::routes::dispatch::travel_draft_create,
        crate::routes::dispatch::travel_draft_list,
        crate::routes::dispatch::travel_draft_patch,
        crate::routes::dispatch::travel_draft_delete,
        crate::routes::dispatch::travel_draft_submit,
        // dispatch v3 — routing
        crate::routes::routing::routing_day,
        crate::routes::routing::journey_start_get,
        crate::routes::routing::journey_start_set,
        crate::routes::routing::reconciliation,
        crate::routes::routing::travel_draft_expense,
        // dispatch connector (Wave 9 lane 9): scoped machine surface
        crate::routes::dispatch_connector::schedule,
        crate::routes::dispatch_connector::technicians,
        crate::routes::dispatch_connector::push_status,
        crate::routes::availability::list_availability,
        crate::routes::availability::create_availability,
        crate::routes::availability::delete_availability,
        crate::routes::availability::list_on_call,
        crate::routes::availability::create_on_call,
        crate::routes::availability::delete_on_call,
        crate::routes::availability::list_exclusions,
        crate::routes::availability::create_exclusion,
        crate::routes::availability::delete_exclusion,
        crate::routes::search::search,
        crate::routes::search::pins_list,
        crate::routes::search::pins_create,
        crate::routes::search::pins_delete,
        // contracts + recurring billing rules (Wave 8b billing lane)
        crate::routes::billing::create,
        crate::routes::billing::list,
        crate::routes::billing::get_one,
        crate::routes::billing::patch,
        crate::routes::billing::remove,
        crate::routes::billing::preview_contract,
        crate::routes::billing::preview_org,
        crate::routes::billing::create_change_order,
        crate::routes::billing::transition_change_order,
        crate::routes::billing::create_sla_credit,
        crate::routes::billing::cancel_sla_credit,
        crate::routes::invoices::create_run,
        crate::routes::invoices::list_runs,
        crate::routes::invoices::get_run,
        crate::routes::invoices::list_invoices,
        crate::routes::invoices::get_invoice,
        crate::routes::invoices::get_document,
        crate::routes::invoices::issue_invoice,
        crate::routes::invoices::void_invoice,
        crate::routes::invoices::record_payment,
        crate::routes::invoices::list_payments,
        crate::routes::invoices::transition_dunning,
        crate::routes::invoices::send_statement,
        // credit notes (the private build tracker Money+docs backend gap)
        crate::routes::credit_notes::issue,
        crate::routes::credit_notes::issue_physical,
        crate::routes::credit_notes::list,
        crate::routes::credit_notes::get_one,
        crate::routes::credit_notes::apply,
        crate::routes::credit_notes::refund,
        crate::routes::credit_notes::void,
        // accounting export (claims-gaps G1–G3)
        crate::routes::accounting_export::export_invoice,
        crate::routes::accounting_export::export_credit_note,
        crate::routes::accounting_export::list_runs,
        crate::routes::accounting_export::list_class_accounts,
        crate::routes::accounting_export::set_class_account,
        crate::routes::accounting_export::accounting_package,
        crate::routes::accounting_export::accounting_package_csv,
        crate::routes::accounting_export::get_run,
        crate::routes::accounting_export::read_ledger,
        crate::routes::accounting_export::list_tax_mappings,
        crate::routes::accounting_export::upsert_tax_mapping,
        crate::routes::accounting_export::delete_tax_mapping,
        // quote builder + catalog + sales pipeline (Wave 12 lane 2)
        crate::routes::catalog::create,
        crate::routes::catalog::list,
        crate::routes::catalog::get_one,
        crate::routes::catalog::update,
        crate::routes::catalog::archive,
        // stock + consumables (Wave 32 lane 1, migration 0102)
        crate::routes::stock::list_items,
        crate::routes::stock::create_item,
        crate::routes::stock::get_item,
        crate::routes::stock::update_item,
        crate::routes::stock::archive_item,
        crate::routes::stock::custody_summary,
        crate::routes::stock::class_movements,
        crate::routes::stock::item_movements,
        crate::routes::stock::ticket_movements,
        crate::routes::stock::item_serials,
        crate::routes::stock::list_locations,
        crate::routes::stock::create_location,
        crate::routes::stock::get_location,
        crate::routes::stock::update_location,
        crate::routes::stock::set_thresholds_route,
        crate::routes::stock::receive,
        crate::routes::stock::consume,
        crate::routes::stock::reverse_consume,
        crate::routes::stock::reverse_consume_recorded,
        crate::routes::stock::adjust,
        crate::routes::stock::transfer,
        crate::routes::stock::ship_out,
        crate::routes::stock::on_hand,
        crate::routes::stock::consumption_velocity_route,
        crate::routes::stock::list_pool,
        crate::routes::stock::commission_pool,
        crate::routes::stock::decommission_pool,
        // purchasing + vendors (Wave 32 lane 2, migration 0103)
        crate::routes::purchasing::list_vendors,
        crate::routes::purchasing::create_vendor,
        crate::routes::purchasing::get_vendor,
        crate::routes::purchasing::update_vendor,
        crate::routes::purchasing::list_vendor_contacts,
        crate::routes::purchasing::replace_vendor_contacts_route,
        crate::routes::purchasing::list_vendor_links,
        crate::routes::purchasing::create_vendor_link,
        crate::routes::purchasing::list_orders,
        crate::routes::purchasing::create_order,
        crate::routes::purchasing::get_order,
        crate::routes::purchasing::update_order,
        crate::routes::purchasing::add_order_line,
        crate::routes::purchasing::update_order_line,
        crate::routes::purchasing::delete_order_line,
        crate::routes::purchasing::place_order,
        crate::routes::purchasing::receive_order,
        crate::routes::purchasing::close_order_route,
        crate::routes::purchasing::cancel_order_route,
        crate::routes::purchasing::list_order_links,
        crate::routes::purchasing::create_order_link,
        crate::routes::purchasing::order_deeplinks,
        crate::routes::purchasing::order_recharges,
        crate::routes::purchasing::get_order_bill,
        crate::routes::purchasing::record_order_bill,
        crate::routes::purchasing::post_order_bill,
        crate::routes::purchasing::delete_external_link_route,
        crate::routes::purchasing::project_cost_rollup_route,
        // tools checkout + toolboxes + client loans (Wave 32 lane 3, migration 0104)
        crate::routes::tools::list_kits,
        crate::routes::tools::create_kit,
        crate::routes::tools::get_kit,
        crate::routes::tools::update_kit,
        crate::routes::tools::add_kit_member,
        crate::routes::tools::remove_kit_member,
        crate::routes::tools::kit_availability,
        crate::routes::tools::list_checkouts,
        crate::routes::tools::create_checkout,
        crate::routes::tools::get_checkout,
        crate::routes::tools::checkin,
        crate::routes::tools::tool_serials,
        crate::routes::tools::tool_availability,
        crate::routes::loans::issue_loan,
        crate::routes::loans::return_loan,
        crate::routes::loans::list_loans,
        crate::routes::loans::get_loan,
        crate::routes::loans::list_charges,
        crate::routes::loans::create_vendor_rental,
        crate::routes::loans::list_vendor_rentals,
        crate::routes::loans::get_vendor_rental,
        crate::routes::loans::return_vendor_rental,
        // e-waste custody (ADR 0035 decision 5, migration 0238)
        crate::routes::ewaste::list,
        crate::routes::ewaste::create,
        crate::routes::ewaste::get_one,
        crate::routes::ewaste::add_line,
        crate::routes::ewaste::record_event,
        crate::routes::ewaste::set_destruction,
        crate::routes::ewaste::record_disposition,
        crate::routes::ewaste::close_intake,
        crate::routes::ewaste::list_dispositions,
        // acquisition cost layers (ADR 0035 decision 3, migration 0258)
        crate::routes::acquisition_costs::list_for_receipt,
        crate::routes::acquisition_costs::create,
        crate::routes::acquisition_costs::get_one,
        crate::routes::acquisition_costs::reverse,
        crate::routes::acquisition_costs::receipt_valuation,
        crate::routes::acquisition_costs::class_rollup,
        // label templates + label rendering + scan resolution (Wave 32 lane 5)
        crate::routes::labels::list,
        crate::routes::labels::get_one,
        crate::routes::labels::create,
        crate::routes::labels::patch,
        crate::routes::labels::archive,
        crate::routes::labels::preview,
        crate::routes::labels::render,
        crate::routes::scan::resolve,
        crate::routes::quotes::create,
        crate::routes::quotes::list,
        crate::routes::quotes::get_one,
        crate::routes::fx::list_rates,
        crate::routes::fx::record_rate,
        crate::routes::fx::resolve_rate,
        crate::routes::fx::reconciliation,
        crate::routes::quotes::update,
        crate::routes::quotes::send,
        crate::routes::quotes::accept,
        crate::routes::quotes::decline,
        crate::routes::quotes::expire,
        crate::routes::quotes::convert,
        crate::routes::pipeline::list_stages,
        crate::routes::pipeline::create_stage,
        crate::routes::pipeline::update_stage,
        crate::routes::pipeline::list_deals,
        crate::routes::pipeline::create_deal,
        crate::routes::pipeline::get_one,
        crate::routes::pipeline::update_deal,
        crate::routes::pipeline::move_stage,
        crate::routes::imports::dry_run,
        crate::routes::imports::create_batch,
        crate::routes::imports::post_chunk,
        crate::routes::imports::finish_batch,
        crate::routes::imports::get_batch,
        crate::routes::imports::list_batches,
        crate::routes::imports::create_template,
        crate::routes::imports::list_templates,
        crate::routes::imports::get_template,
        crate::routes::imports::update_template,
        crate::routes::imports::delete_template,
        crate::routes::imports::stage_chunk,
        crate::routes::imports::run_batch,
        // migration connector (the private build tracker D3)
        crate::routes::connector::create_session,
        crate::routes::connector::get_session,
        crate::routes::connector::post_chunk,
        crate::routes::connector::finish_session,
        crate::routes::connector::pull,
        crate::routes::export::create,
        crate::routes::export::list,
        crate::routes::export::archive,
        crate::routes::export::download_link,
        crate::routes::export::download,
        crate::routes::attachments::upload,
        crate::routes::attachments::list_for_ticket,
        crate::routes::attachments::list_for_comment,
        crate::routes::attachments::download,
        crate::routes::attachments::remove,
        // Wave 52 lane P6c: the quarantine admin surface over the scan gate's
        // held objects (list, inspect, release override, delete).
        crate::routes::quarantine_admin::list,
        crate::routes::quarantine_admin::get_one,
        crate::routes::quarantine_admin::release,
        crate::routes::quarantine_admin::remove,
        // Wave 52 lane R3: dead work from every ledger that can abandon it,
        // the two operator decisions over one row, and the pause/resume pair
        // for a webhook destination.
        crate::routes::dead_work::list,
        crate::routes::dead_work::redrive,
        crate::routes::dead_work::cancel,
        crate::routes::dead_work::destinations,
        crate::routes::dead_work::resume_destination,
        // Wave 67 lane `w67-read-surfaces`: the object-integrity finding ledger,
        // the event-type registry read, and one inbound source's ingest log.
        crate::routes::object_integrity_admin::list_findings,
        crate::routes::event_registry::list,
        crate::routes::ingest_log::ingest_log,
        // Wave 52 lane R10 (migration 0148): directory groups, their members
        // and the roles a group carries.
        crate::routes::directory_groups::list,
        crate::routes::directory_groups::create,
        crate::routes::directory_groups::detail_handler,
        crate::routes::directory_groups::update,
        crate::routes::directory_groups::remove,
        crate::routes::directory_groups::add_member,
        crate::routes::directory_groups::remove_member,
        crate::routes::directory_groups::map_role,
        crate::routes::directory_groups::unmap_role,
        // Wave 43 track 2 lane 12 (migration 0127): sign-off capture, its
        // revocation trail, payload download, and consent-version control.
        crate::routes::sign_offs::create,
        crate::routes::sign_offs::list,
        crate::routes::sign_offs::revoke,
        crate::routes::sign_offs::payload,
        crate::routes::sign_offs::current_consent,
        crate::routes::sign_offs::create_consent,
        crate::routes::portal::list_attachments,
        crate::routes::portal::download_attachment,
        // portal v2 (the private build tracker Phase 3): invoices, KB, appointment requests
        crate::routes::portal_v2::list_invoices,
        crate::routes::portal_v2::get_invoice,
        crate::routes::portal_v2::invoice_document,
        crate::routes::portal_v2::pay_invoice,
        crate::routes::portal_v2::kb_categories,
        crate::routes::portal_v2::kb_articles,
        crate::routes::portal_v2::kb_article,
        crate::routes::portal_v2::kb_search,
        crate::routes::portal_v2::schedule_slots,
        crate::routes::portal_v2::list_appointment_requests,
        crate::routes::portal_v2::create_appointment_request,
        crate::routes::portal_v2::cancel_appointment_request,
        crate::routes::portal_v2::list_quotes,
        crate::routes::portal_v2::get_quote,
        crate::routes::portal_v2::approve_quote,
        crate::routes::portal_v2::decline_quote,
        crate::routes::portal_v2::quote_signed_copy,
        // staff-side appointment-request decisions (Portal v2)
        crate::routes::appointment_requests::list,
        crate::routes::appointment_requests::approve,
        crate::routes::appointment_requests::decline,
        // knowledge base (the private build tracker Phase 3 native KB v1)
        crate::routes::kb::list_categories,
        crate::routes::kb::create_category,
        crate::routes::kb::update_category,
        crate::routes::kb::delete_category,
        crate::routes::kb::list_articles,
        crate::routes::kb::create_article,
        crate::routes::kb::get_article,
        crate::routes::kb::update_article,
        crate::routes::kb::delete_article,
        // KB rich content (Wave 13 lane 4, KB1/KB2)
        crate::routes::kb_rich::list_providers,
        crate::routes::kb_rich::create_provider,
        crate::routes::kb_rich::update_provider,
        crate::routes::kb_rich::delete_provider,
        crate::routes::kb_rich::resolve_embed,
        crate::routes::kb_rich::list_embeds,
        crate::routes::kb_rich::create_embed,
        crate::routes::kb_rich::delete_embed,
        crate::routes::kb_rich::list_external_documents,
        crate::routes::kb_rich::get_external_document,
        crate::routes::kb_rich::create_external_document,
        crate::routes::kb_rich::update_external_document,
        crate::routes::kb_rich::delete_external_document,
        crate::routes::kb_rich::link_check_external_document,
        // documents with immutable versions (the private build tracker D4)
        crate::routes::documents::list,
        crate::routes::documents::create,
        crate::routes::documents::get_one,
        crate::routes::documents::archive,
        crate::routes::documents::update,
        crate::routes::documents::list_versions,
        crate::routes::documents::get_version,
        crate::routes::documents::restore,
        // docs-platform v1 (Wave 11 lane 7, 0053)
        crate::routes::documents::list_layouts,
        crate::routes::documents::create_layout,
        crate::routes::documents::update_layout,
        crate::routes::documents::delete_layout,
        crate::routes::documents::list_links,
        crate::routes::documents::add_link,
        crate::routes::documents::delete_link,
        crate::routes::document_attachments::list,
        crate::routes::document_attachments::upload,
        crate::routes::document_attachments::delete,
        crate::routes::document_attachments::download,
        crate::routes::passwords::list,
        crate::routes::passwords::get_one,
        crate::routes::passwords::create,
        crate::routes::passwords::update,
        crate::routes::passwords::reveal,
        crate::routes::passwords::delete,
        crate::routes::passwords::history,
        crate::routes::passwords::list_links,
        crate::routes::passwords::add_link,
        crate::routes::secret_share::list_password_share_links,
        crate::routes::secret_share::create_password_share_link,
        crate::routes::secret_share::delete_password_share_link,
        // Native secrets vault (ADR 0006, Wave 16 lane 3, 0078)
        crate::routes::secrets::list_folders,
        crate::routes::secrets::create_folder,
        crate::routes::secrets::update_folder,
        crate::routes::secrets::delete_folder,
        crate::routes::secrets::fork_folder,
        crate::routes::secrets::list_records,
        crate::routes::secrets::get_record,
        crate::routes::secrets::create_record,
        crate::routes::secrets::update_record,
        crate::routes::secrets::delete_record,
        crate::routes::secrets::reveal_record,
        crate::routes::secrets::put_record_file,
        crate::routes::secrets::get_record_file,
        crate::routes::secrets::bulk_ingest,
        crate::routes::secrets::list_record_links,
        crate::routes::secrets::add_record_link,
        crate::routes::secret_share::list_record_share_links,
        crate::routes::secret_share::create_record_share_link,
        crate::routes::secret_share::delete_record_share_link,
        crate::routes::secret_share::claim_share_link,
        crate::routes::secrets::list_grants,
        crate::routes::secrets::set_grant,
        crate::routes::secrets::delete_grant,
        // asset taxonomy on the docs-platform (Wave 11 lane 5, 0054)
        crate::routes::assets::list,
        crate::routes::assets::create,
        crate::routes::assets::get_one,
        crate::routes::assets::update,
        crate::routes::assets::remove,
        crate::routes::assets::list_links,
        crate::routes::assets::add_link,
        crate::routes::assets::list_vault,
        crate::routes::assets::integration_links,
        // configuration identity (ADR 0003, Wave 12 lane 3, 0061)
        crate::routes::config_items::list,
        crate::routes::config_items::get_one,
        crate::routes::config_items::curate,
        crate::routes::config_items::feed_upsert,
        crate::routes::config_items::accept_observed,
        crate::routes::config_items::list_candidates,
        crate::routes::config_items::accept_candidate,
        crate::routes::config_items::reject_candidate,
        crate::routes::config_items::defer_candidate,
        crate::routes::config_items::restore_candidate,
        crate::routes::config_items::candidate_workbench,
        crate::routes::config_items::batch_candidates,
        crate::routes::config_items::merge,
        crate::routes::config_items::split,
        crate::routes::config_items::list_merges,
        crate::routes::config_items::add_interface,
        crate::routes::config_items::delete_interface,
        crate::routes::config_items::list_precedence,
        crate::routes::config_items::upsert_precedence,
        crate::routes::config_items::get_settings,
        crate::routes::config_items::put_settings,
        crate::routes::entity_dedupe::list_candidates,
        crate::routes::entity_dedupe::candidate_workbench,
        crate::routes::entity_dedupe::accept_candidate,
        crate::routes::entity_dedupe::reject_candidate,
        crate::routes::entity_dedupe::defer_candidate,
        crate::routes::entity_dedupe::restore_candidate,
        crate::routes::entity_dedupe::batch_candidates,
        crate::routes::entity_dedupe::split_merge,
        crate::routes::entity_dedupe::contacts_feed_upsert,
        crate::routes::entity_dedupe::org_reconcile,
        crate::routes::entity_dedupe::list_org_map,
        crate::routes::dedupe::get_workflow,
        crate::routes::dedupe::put_workflow,
        crate::routes::dedupe::run_workflow,
        // projects line (the private build tracker Phase 3)
        crate::routes::knowledge_home::home,
        crate::routes::knowledge_home::client_hub,
        crate::routes::knowledge_home::expirations,
        crate::routes::knowledge_home::search,
        crate::routes::knowledge_home::list_racks,
        crate::routes::knowledge_home::get_rack,
        crate::routes::knowledge_home::create_rack,
        crate::routes::knowledge_home::update_rack,
        crate::routes::knowledge_home::delete_rack,
        crate::routes::knowledge_home::add_rack_device,
        crate::routes::knowledge_home::update_rack_device,
        crate::routes::knowledge_home::delete_rack_device,
        crate::routes::knowledge_home::list_networks,
        crate::routes::knowledge_home::get_network,
        crate::routes::knowledge_home::create_network,
        crate::routes::knowledge_home::update_network,
        crate::routes::knowledge_home::delete_network,
        crate::routes::knowledge_home::add_subnet,
        crate::routes::knowledge_home::delete_subnet,
        crate::routes::knowledge_home::add_reservation,
        crate::routes::knowledge_home::delete_reservation,
        crate::routes::knowledge_home::list_domains,
        crate::routes::knowledge_home::create_domain,
        crate::routes::knowledge_home::update_domain,
        crate::routes::knowledge_home::delete_domain,
        crate::routes::knowledge_home::list_procedures,
        crate::routes::knowledge_home::get_procedure,
        crate::routes::knowledge_home::create_procedure,
        crate::routes::knowledge_home::update_procedure,
        crate::routes::knowledge_home::delete_procedure,
        crate::routes::knowledge_home::list_links,
        crate::routes::knowledge_home::create_link,
        crate::routes::knowledge_home::delete_link,
        crate::routes::knowledge_home::get_client_settings,
        crate::routes::knowledge_home::put_client_settings,
        crate::routes::knowledge_home::put_document_visibility,
        crate::routes::knowledge_home::list_templates,
        crate::routes::knowledge_home::create_template,
        crate::routes::knowledge_home::update_template,
        crate::routes::knowledge_home::portal_documents,
        crate::routes::knowledge_home::portal_knowledge_documents,
        crate::routes::knowledge_home::get_totp_state,
        crate::routes::knowledge_home::attach_totp,
        crate::routes::knowledge_home::read_totp_code,
        crate::routes::knowledge_home::delete_totp,
        crate::routes::project_delivery::templates::gallery,
        crate::routes::project_delivery::templates::card,
        crate::routes::project_delivery::templates::archive,
        crate::routes::project_delivery::templates::set_meta,
        crate::routes::project_delivery::templates::preview,
        crate::routes::project_delivery::templates::validate,
        crate::routes::project_delivery::templates::list_lessons,
        crate::routes::project_delivery::templates::create_lesson,
        crate::routes::project_delivery::templates::decide_lesson,
        crate::routes::project_delivery::templates::create_from_template,
        crate::routes::project_delivery::change_orders::list,
        crate::routes::project_delivery::change_orders::create,
        crate::routes::project_delivery::change_orders::get_one,
        crate::routes::project_delivery::change_orders::patch,
        crate::routes::project_delivery::change_orders::submit,
        crate::routes::project_delivery::change_orders::approve,
        crate::routes::project_delivery::change_orders::reject,
        crate::routes::project_delivery::change_orders::apply,
        crate::routes::project_delivery::change_orders::bill,
        crate::routes::project_delivery::client_updates::list,
        crate::routes::project_delivery::client_updates::draft,
        crate::routes::project_delivery::client_updates::edit,
        crate::routes::project_delivery::client_updates::approve,
        crate::routes::project_delivery::client_updates::send,
        crate::routes::project_delivery::client_updates::withhold,
        crate::routes::project_delivery::pods::set_blocker,
        crate::routes::project_delivery::pods::clear_blocker,
        crate::routes::project_delivery::pods::promote_task,
        crate::routes::project_delivery::pods::settings,
        crate::routes::project_delivery::pods::put_settings,
        crate::routes::project_delivery::pods::prefs,
        crate::routes::project_delivery::pods::put_prefs,
        crate::routes::project_delivery::pods::my_work,
        crate::routes::project_delivery::portfolio::quarter,
        crate::routes::project_delivery::portfolio::share,
        crate::routes::project_delivery::portfolio::shared,
        crate::routes::project_delivery::portal_projects::list,
        crate::routes::project_delivery::portal_projects::get_one,
        crate::routes::project_delivery::portal_projects::acknowledge,
        crate::routes::projects::list,
        crate::routes::projects::create,
        crate::routes::projects::get_one,
        crate::routes::projects::patch,
        crate::routes::projects::list_phases,
        crate::routes::projects::gantt,
        crate::routes::projects::get_calendar,
        crate::routes::projects::set_calendar,
        crate::routes::projects::clear_calendar,
        crate::routes::projects::capture_baseline,
        crate::routes::projects::get_baseline,
        crate::routes::projects::risk,
        crate::routes::projects::list_zones,
        crate::routes::projects::create_zone,
        crate::routes::projects::delete_zone,
        crate::routes::projects::schedule_preview,
        crate::routes::projects::schedule_apply,
        crate::routes::projects::schedule_revert,
        crate::routes::projects::schedule_scale,
        crate::routes::projects::reorder,
        crate::routes::projects::create_phase,
        crate::routes::projects::patch_phase,
        crate::routes::projects::complete_phase,
        crate::routes::projects::phase_burn,
        crate::routes::projects::list_billing_releases,
        crate::routes::projects::cancel_billing_release,
        crate::routes::projects::list_tasks,
        crate::routes::projects::create_task,
        crate::routes::projects::patch_task,
        crate::routes::projects::complete_task,
        crate::routes::projects::get_deps,
        crate::routes::projects::set_deps,
        crate::routes::projects::list_views,
        crate::routes::projects::create_view,
        crate::routes::projects::patch_view,
        crate::routes::projects::delete_view,
        crate::routes::projects::list_templates,
        crate::routes::projects::create_template,
        crate::routes::projects::patch_template,
        crate::routes::projects::delete_template,
        crate::routes::projects::list_versions,
        crate::routes::projects::append_version,
        crate::routes::projects::publish_version,
        crate::routes::projects::fork_template,
        crate::routes::projects::instantiate,
        // alert ingestor (the private build tracker Phase 3): HMAC webhook ingest →
        // dedup/correlation → incident tickets
        crate::routes::alerts::ingest,
        crate::routes::alerts::sources_list,
        crate::routes::alerts::sources_create,
        crate::routes::alerts::sources_patch,
        crate::routes::alerts::list,
        crate::routes::alerts::acknowledge,
        crate::routes::alerts::resolve,
        // decision workbench suggestion card (Wave 23 lane 3)
        crate::routes::decision_suggestions::list,
        // decision search rerank — similar tickets (Wave 23 lane 4)
        crate::routes::similar_tickets::similar_tickets,
        // live delivery + ephemeral presence (Wave 12 lane 12)
        crate::routes::events::stream,
        crate::routes::presence::heartbeat,
        crate::routes::presence::ticket_presence,
        // RAG and media vector namespace (ADR 0020; Wave 45 lane 1, migration 0134)
        crate::routes::rag::ingest_chunks,
        crate::routes::rag::query_namespace,
        crate::routes::rag::delete_source_post,
        crate::routes::rag::delete_source_path,
        crate::routes::rag::list_deletion_receipts,
        crate::routes::rag::get_deletion_receipt,
        // payroll export foundation (issue #526)
        crate::routes::payroll::list_providers,
        crate::routes::payroll::list_connections,
        crate::routes::payroll::create_connection,
        crate::routes::payroll::update_connection,
        crate::routes::payroll::delete_connection,
        crate::routes::payroll::test_connection,
        crate::routes::payroll::list_worker_mappings,
        crate::routes::payroll::put_worker_mapping,
        crate::routes::payroll::delete_worker_mapping,
        crate::routes::payroll::list_pay_code_mappings,
        crate::routes::payroll::put_pay_code_mapping,
        crate::routes::payroll::delete_pay_code_mapping,
        crate::routes::payroll::mapping_health,
        crate::routes::payroll::preview,
        crate::routes::payroll::list_runs,
        crate::routes::payroll::create_run,
        crate::routes::payroll::get_run,
        crate::routes::payroll::submit_run,
        crate::routes::payroll::retry_run,
        crate::routes::payroll::download_artifact,
        // tax foundation (issue #426)
        crate::routes::tax::get_org_profile,
        crate::routes::tax::update_org_profile,
        crate::routes::tax::list_registrations,
        crate::routes::tax::upsert_registration,
        crate::routes::tax::list_nexus,
        crate::routes::tax::upsert_nexus,
        crate::routes::tax::get_client_profile,
        crate::routes::tax::put_client_profile,
        crate::routes::tax::get_vendor_profile,
        crate::routes::tax::put_vendor_profile,
        crate::routes::tax::list_exemptions,
        crate::routes::tax::create_exemption,
        crate::routes::tax::verify_exemption,
        crate::routes::tax::void_exemption,
        crate::routes::tax::upload_exemption_attachment,
        crate::routes::tax::download_exemption_attachment,
        crate::routes::tax::list_tax_codes,
        crate::routes::tax::upsert_tax_code,
        crate::routes::tax::list_starter_codes,
        crate::routes::tax::list_code_mappings,
        crate::routes::tax::put_code_mapping,
        crate::routes::tax::retire_tax_code,
        crate::routes::tax::copy_starter_code,
        crate::routes::tax::list_starter_releases,
        crate::routes::tax::list_releases,
        crate::routes::tax::get_release,
        crate::routes::tax::create_release,
        crate::routes::tax::update_release_draft,
        crate::routes::tax::copy_starter_release,
        crate::routes::tax::publish_release,
        crate::routes::tax::activate_release,
        crate::routes::tax::retire_release,
        crate::routes::tax::deactivate_release,
        crate::routes::tax::calculate,
        crate::routes::tax::validate_tax_id,
        crate::routes::tax::validate_code,
        crate::routes::tax::validate_profile,
        // e-signature provider adapter (issue #406)
        crate::routes::esign::list_providers,
        crate::routes::esign::list_connections,
        crate::routes::esign::create_connection,
        crate::routes::esign::update_connection,
        crate::routes::esign::delete_connection,
        crate::routes::esign::test_connection,
        crate::routes::esign::enable_connection,
        crate::routes::esign::disable_connection,
        crate::routes::esign::rotate_webhook_token,
        crate::routes::esign::upload_temp_pdf,
        crate::routes::esign::create_request,
        crate::routes::esign::list_requests,
        crate::routes::esign::get_request,
        crate::routes::esign::void_request,
        crate::routes::esign::resend_request,
        crate::routes::esign::sync_request,
        crate::routes::esign::download_file,
        crate::routes::esign::esign_webhook,
        crate::routes::esign::get_export_setting,
        crate::routes::esign::update_export_setting,
    ),
    components(schemas(
        // payroll export foundation (issue #526)
        crate::routes::payroll::ProviderCatalogResponse,
        crate::routes::payroll::PayrollProviderView,
        crate::routes::payroll::PayrollPayTypeView,
        crate::routes::payroll::PayrollConnectionView,
        crate::routes::payroll::PayrollCreateConnectionRequest,
        crate::routes::payroll::PayrollUpdateConnectionRequest,
        crate::routes::payroll::PayrollTestConnectionResponse,
        crate::routes::payroll::WorkerView,
        crate::routes::payroll::WorkerMappingListResponse,
        crate::routes::payroll::WorkerMappingQuery,
        crate::routes::payroll::UpsertWorkerMappingRequest,
        crate::routes::payroll::WorkerMappingMutation,
        crate::routes::payroll::PayCodeMappingView,
        crate::routes::payroll::PayCodeMappingListResponse,
        crate::routes::payroll::UpsertPayCodeMappingRequest,
        crate::routes::payroll::PayCodeMappingMutation,
        crate::routes::payroll::StaffLiteView,
        crate::routes::payroll::PayCodeOptionView,
        crate::routes::payroll::MappingHealthResponse,
        crate::routes::payroll::ExcludedStatusView,
        crate::routes::payroll::ExcludedCountsView,
        crate::routes::payroll::PreviewEntryView,
        crate::routes::payroll::WorkerTotalView,
        crate::routes::payroll::PayCodeTotalView,
        crate::routes::payroll::UnmappedWorkerView,
        crate::routes::payroll::UnmappedPayCodeView,
        crate::routes::payroll::MappingRefusalView,
        crate::routes::payroll::DatasetView,
        crate::routes::payroll::EntryChangeView,
        crate::routes::payroll::DatasetDiffView,
        crate::routes::payroll::MappingSnapshotView,
        crate::routes::payroll::PreviewResponse,
        crate::routes::payroll::PayrollPreviewQuery,
        crate::routes::payroll::CreateRunRequest,
        crate::routes::payroll::SubmitRunRequest,
        crate::routes::payroll::RunSummaryView,
        crate::routes::payroll::PayrollRunDetailView,
        crate::routes::payroll::RunMutationResponse,
        crate::routes::payroll::PayrollRunListQuery,
        crate::routes::payroll::PayrollRunListResponse,
        // tax foundation (issue #426)
        crate::routes::tax::UpdateOrgTaxProfileRequest,
        crate::routes::tax::RegistrationRequest,
        crate::routes::tax::NexusRequest,
        crate::routes::tax::ClientTaxProfileRequest,
        crate::routes::tax::VendorTaxProfileRequest,
        crate::routes::tax::NewExemptionRequest,
        crate::routes::tax::ExemptionActionRequest,
        crate::routes::tax::ExemptionListQuery,
        crate::routes::tax::TaxCodeRequest,
        crate::routes::tax::StarterCodeRequest,
        crate::routes::tax::CodeMappingRequest,
        crate::routes::tax::ReleaseRequest,
        crate::routes::tax::FromStarterRequest,
        crate::routes::tax::CalculateLineRequest,
        crate::routes::tax::CalculateRequest,
        crate::routes::tax::ValidateTaxIdRequest,
        crate::routes::tax::ValidateCodeRequest,
        crate::routes::tax::ValidateProfileRequest,
        core_domain::tax::TaxAssessment,
        core_domain::tax::TaxLineAssessment,
        core_domain::tax::TaxJurisdictionTotal,
        core_domain::tax::TaxMissingFact,
        core_domain::tax::TaxIdValidation,
        core_domain::tax::TaxRule,
        core_domain::tax::TaxRateComponent,
        core_domain::tax::TaxJurisdiction,
        core_domain::tax::TaxLocation,
        // e-signature provider adapter (issue #406)
        crate::routes::esign::EsignProviderCatalogResponse,
        crate::routes::esign::EsignSecretFieldView,
        crate::routes::esign::EsignProviderView,
        crate::routes::esign::EsignConnectionView,
        crate::routes::esign::EsignConnectionTestResultView,
        crate::routes::esign::EsignConnectionTestResponse,
        crate::routes::esign::EsignWebhookTokenResponse,
        crate::routes::esign::EsignSecretFieldInput,
        crate::routes::esign::EsignCreateConnectionRequest,
        crate::routes::esign::EsignUpdateConnectionRequest,
        crate::routes::esign::EsignTempUploadView,
        crate::routes::esign::EsignRecipientInput,
        crate::routes::esign::EsignSourceInput,
        crate::routes::esign::EsignCreateRequest,
        crate::routes::esign::EsignRecipientView,
        crate::routes::esign::EsignFileView,
        crate::routes::esign::EsignEventView,
        crate::routes::esign::EsignRequestSummary,
        crate::routes::esign::EsignRequestDetail,
        crate::routes::esign::EsignRequestList,
        crate::routes::esign::EsignListRequestsQuery,
        crate::routes::esign::EsignVoidRequest,
        crate::routes::esign::EsignExportSettingView,
        crate::routes::esign::EsignExportSettingUpdate,
        // import framework (the private build tracker D2)
        // Wave 43 track 2 lane 12: sign-off request bodies.
        crate::routes::sign_offs::CreateSignOffRequest,
        crate::routes::sign_offs::RevokeSignOffRequest,
        crate::routes::sign_offs::CreateConsentRequest,
        crate::routes::imports::DryRunRequest,
        crate::routes::imports::CreateBatchRequest,
        crate::routes::imports::ChunkRequest,
        crate::routes::imports::RowsPayload,
        crate::routes::imports::RunReportResponse,
        crate::routes::imports::ChunkSummaryWire,
        crate::routes::imports::BatchCreatedResponse,
        crate::routes::imports::BatchViewResponse,
        core_domain::import_core::RowReport,
        core_domain::import_core::RowOutcome,
        core_domain::import_core::EntityKind,
        core_domain::import_core::ConflictPolicy,
        core_domain::import_core::RowFormat,
        // D2 remainder: saved field-mapping templates + async batches
        crate::routes::imports::CreateImportTemplateRequest,
        crate::routes::imports::UpdateTemplateRequest,
        crate::routes::imports::TemplateViewResponse,
        crate::routes::imports::TemplateListQuery,
        crate::routes::imports::StageChunkRequest,
        crate::routes::imports::StageChunkResponse,
        crate::routes::imports::RunBatchResponse,
        // migration connector (the private build tracker D3)
        crate::routes::connector::PushCheckpoint,
        crate::routes::connector::CreatePushSessionRequest,
        crate::routes::connector::PushSessionCreated,
        crate::routes::connector::CommittedChunkRef,
        crate::routes::connector::PushSessionView,
        crate::routes::connector::PushChunkSummary,
        crate::routes::connector::PushChunkReport,
        crate::routes::connector::PushChunkRequest,
        crate::routes::connector::PushChunkResponse,
        crate::routes::connector::PushSessionFinishedResponse,
        crate::routes::connector::PullQuery,
        crate::routes::connector::PullItem,
        crate::routes::connector::PullPage,
        // org-data export (the private build tracker D1, generalizes the U5 manifest)
        crate::routes::export::ExportCreatedResponse,
        core_domain::entities::export::ExportBundle,
        core_domain::entities::export::ExportSections,
        core_domain::entities::export::ExportOrg,
        core_domain::entities::export::ExportClient,
        core_domain::entities::export::ExportSite,
        core_domain::entities::export::ExportContact,
        core_domain::entities::export::ExportTicket,
        core_domain::entities::export::ExportComment,
        core_domain::entities::export::ExportTimeEntry,
        core_domain::entities::export::ExportFieldValue,
        // G13 coverage: the money documents, assets, knowledge base, docs
        // platform, audit stream and plugin/connector state the bundle
        // carries so a move does not silently drop them.
        core_domain::entities::export::ExportContract,
        core_domain::entities::export::ExportInvoiceRun,
        core_domain::entities::export::ExportInvoice,
        core_domain::entities::export::ExportInvoiceLine,
        core_domain::entities::export::ExportInvoicePayment,
        core_domain::entities::export::ExportCreditNote,
        core_domain::entities::export::ExportCreditNoteApplication,
        core_domain::entities::export::ExportAsset,
        core_domain::entities::export::ExportKbCategory,
        core_domain::entities::export::ExportKbArticle,
        core_domain::entities::export::ExportBoardOperational,
        core_domain::entities::export::ExportBoardDetails,
        core_domain::entities::export::ExportBoardStatusDetails,
        core_domain::entities::export::ExportAuditEvent,
        core_domain::entities::export::ExportPluginInstall,
        core_domain::entities::export::ExportConnectorConnection,
        core_domain::entities::export::ExportConnectorBinding,
        core_domain::entities::export::ExportCapabilityDefault,
        core_domain::entities::export::ExportExternalRef,
        core_domain::entities::export::ExportRecordLink,
        core_domain::entities::export::ExportDocument,
        core_domain::entities::export::ExportDocumentVersion,
        core_domain::entities::export::ExportDocumentLink,
        core_domain::entities::export::ExportTag,
        core_domain::entities::export::ExportTicketTag,
        core_domain::entities::export::ExportAttachment,
        crate::auth::handlers::RegisterRequest,
        crate::auth::handlers::LoginRequest,
        // Wave 19 lane 5 recovery-flow DTOs (Scope B) + admin override.
        crate::auth::recovery::PasswordResetRequest,
        crate::auth::recovery::PasswordResetConfirm,
        crate::auth::recovery::UniformOk,
        crate::auth::recovery::EmailVerifyRequest,
        crate::auth::recovery::TokenRequest,
        crate::auth::recovery::VerifyStatus,
        crate::auth::recovery::MagicLinkConfirm,
        crate::routes::org_users::SetEmailVerifiedRequest,
        crate::routes::org_users::EmailVerifiedResponse,
        crate::auth::handlers::RefreshRequest,
        crate::auth::handlers::MeResponse,
        crate::routes::openapi::TokenPair,
        crate::routes::openapi::HealthResponse,
        crate::routes::clients::CreateClientRequest,
        crate::routes::clients::ClientLifecycleRequest,
        crate::routes::clients::ClientLifecycleHistory,
        core_domain::entities::ClientLifecycleState,
        core_domain::entities::ClientLifecycleEvent,
        core_domain::entities::ContractRevenueVersion,
        core_domain::revenue::MovementKind,
        crate::routes::clients::CreateSiteRequest,
        crate::routes::clients::ArchiveSiteRequest,
        crate::routes::clients::SiteListQuery,
        crate::routes::clients::CreateContactRequest,
        crate::routes::clients::CreateAssetRequest,
        crate::routes::clients::ContactActivityView,
        crate::routes::clients::ContactActivityEventView,
        crate::routes::boards::CreateBoardRequest,
        crate::routes::boards::CreateStatusRequest,
        crate::routes::boards::UpdateStatusRequest,
        crate::routes::boards::SetTransitionsRequest,
        crate::routes::boards::BoardTransitionsResponse,
        crate::routes::boards::BoardStatusUsage,
        crate::routes::boards::DeleteStatusResult,
        crate::routes::boards::FavoriteRequest,
        crate::routes::board_access::BoardNavEntry,
        crate::routes::board_access::BoardMemberView,
        crate::routes::board_access::CreateGroupRequest,
        crate::routes::board_access::UpdateGroupRequest,
        crate::routes::board_access::AssignGroupRequest,
        crate::routes::board_access::UpsertMemberRequest,
        crate::routes::tickets::CreateTicketRequest,
        crate::routes::tickets::PatchTicketRequest,
        crate::routes::tickets::ChangeStatusRequest,
        crate::routes::tickets::AddCommentRequest,
        crate::routes::tickets::EmailEnvelopeOverride,
        crate::routes::tickets::AddChecklistItemRequest,
        crate::routes::tickets::SetChecklistItemRequest,
        crate::routes::tickets::TaskGateItem,
        crate::routes::tickets::CompleteAllRequest,
        crate::routes::tickets::NoteDraftBody,
        crate::routes::tickets::NoteDraftResponse,
        crate::routes::tickets::PutNoteDraftRequest,
        crate::routes::tickets::RefineNoteRequest,
        crate::routes::tickets::RefineNoteResponse,
        crate::routes::tickets::TicketListQuery,
        crate::routes::tickets::TicketSummary,
        crate::routes::tickets::TicketListRow,
        crate::routes::tickets::CommentListQuery,
        crate::routes::tickets::TicketChecklistView,
        crate::routes::tickets::MyWorkItem,
        crate::routes::custom_fields::FieldDefView,
        crate::routes::custom_fields::CreateFieldDefRequest,
        crate::routes::custom_fields::UpdateFieldDefRequest,
        crate::routes::custom_fields::FieldKindWire,
        crate::routes::custom_fields::SetTicketFieldValueRequest,
        crate::routes::custom_fields::TicketFieldInput,
        crate::routes::custom_fields::TicketCustomFieldValue,
        crate::routes::custom_fields::TicketWithFields,
        crate::routes::checklists::ChecklistTemplateView,
        crate::routes::checklists::PutChecklistTemplateRequest,
        crate::routes::timers::StartTimerRequest,
        crate::routes::timers::PauseTimerRequest,
        crate::routes::timers::StopTimerRequest,
        crate::routes::timers::CreateTimeEntryRequest,
        crate::routes::timers::ListEntriesQuery,
        crate::routes::approvals::SubmitEntryRequest,
        crate::routes::approvals::SubmitResponse,
        crate::routes::approvals::BulkDecisionRequest,
        crate::routes::approvals::BulkDecisionItem,
        crate::routes::approvals::BulkDecisionResponse,
        // Wave 41 lane 8: the one-click verdict fix + the verdict vocabulary
        // its buttons carry.
        crate::routes::approvals::FixEntryRequest,
        crate::routes::approvals::FixEntryResponse,
        core_domain::entities::TimeVerdict,
        core_domain::entities::TimeVerdictKind,
        core_domain::entities::TimeVerdictFix,
        core_domain::entities::TimeVerdictFixKind,
        crate::routes::approvals::QueueQuery,
        crate::routes::time::TimeSettingsResponse,
        crate::routes::time::UpdateTimeSettingsRequest,
        crate::routes::time::GapReportResponse,
        crate::routes::time::GapDayView,
        crate::routes::time::GapReportQuery,
        core_domain::entities::Ticket,
        crate::routes::tickets::ArchiveTicketRequest,
        // workflow constructs (Wave 11 lane 9, migration 0056)
        core_domain::entities::Tag,
        core_domain::entities::TicketRollup,
        core_domain::entities::TicketCostLine,
        core_domain::entities::TicketExpense,
        core_domain::entities::PmSchedule,
        core_domain::entities::PmRun,
        crate::routes::tags::TagView,
        crate::routes::tags::TagMutationResponse,
        crate::routes::tags::CreateTagRequest,
        crate::routes::tags::UpdateTagRequest,
        crate::routes::tags::ApplyTagRequest,
        crate::routes::ticket_links::LinksView,
        crate::routes::ticket_links::CreateTicketLinkRequest,
        crate::routes::ticket_links::MergeRequest,
        crate::routes::ticket_links::MergeResponse,
        crate::routes::ticket_links::MergeConflictEntry,
        crate::routes::costs::CostLineMutationResponse,
        crate::routes::costs::CreateCostLineRequest,
        crate::routes::costs::UpdateCostLineRequest,
        crate::routes::costs::ExpenseMutationResponse,
        crate::routes::costs::CreateExpenseRequest,
        crate::routes::costs::UpdateExpenseRequest,
        crate::routes::costs::InvoiceCandidateView,
        crate::routes::costs::ProjectInvoiceCandidateView,
        crate::routes::costs::BillCandidatesRequest,
        crate::routes::costs::BilledCandidatesResponse,
        crate::routes::recurring::ScheduleMutationResponse,
        crate::routes::recurring::CreateScheduleRequest,
        crate::routes::recurring::UpdateScheduleRequest,
        crate::routes::recurring::CadenceSpec,
        core_domain::entities::TicketComment,
        core_domain::entities::ChecklistItem,
        core_domain::entities::ChecklistProgress,
        core_domain::entities::ChecklistTemplate,
        core_domain::entities::ChecklistTemplateItem,
        core_domain::entities::Client,
        core_domain::entities::Site,
        core_domain::entities::Contact,
        core_domain::entities::DeviceAsset,
        core_domain::entities::Board,
        core_domain::entities::BoardStatus,
        core_domain::entities::BoardGroup,
        core_domain::entities::BoardMember,
        core_domain::policy::BoardRole,
        core_domain::entities::TimerSession,
        core_domain::entities::TimerSegment,
        core_domain::entities::TimeEntry,
        core_domain::entities::ApprovalStatus,
        core_domain::entities::TimeRejectionReason,
        core_domain::entities::UnbillableReason,
        core_domain::entities::TimeCategory,
        core_domain::entities::TimeEntryQueueItem,
        // Wave 39 time categories: taxonomy + capture + suggestion schemas.
        crate::routes::time_categories::TimeCategoryMutationResponse,
        crate::routes::time_categories::TimeCategoryView,
        crate::routes::time_categories::TimeCategoryCreateRequest,
        crate::routes::time_categories::TimeCategoryUpdateRequest,
        crate::routes::time_categories::ReorderCategoriesRequest,
        crate::routes::time_categories::WorkTypeMapRowWire,
        crate::routes::time_categories::UpsertWorkTypeMapRequest,
        crate::routes::time_categories::ApplyWorkTypeMapRequest,
        crate::routes::time_categories::ApplyWorkTypeMapResponse,
        crate::routes::time_categories::CaptureDefaultsResponse,
        crate::routes::time_categories::EntrySuggestionsResponse,
        crate::routes::time_categories::EntrySuggestion,
        crate::routes::time_categories::BulkEntrySuggestionsResponse,
        // Wave 39 lane 2: the verification workspace + its actions.
        core_domain::entities::DispositionStatus,
        core_domain::entities::TimeEntryAdjustment,
        core_domain::entities::InvoiceRunSignoff,
        crate::routes::verification::VerificationWorkspace,
        crate::routes::verification::VerificationEntryView,
        crate::routes::verification::VerificationGroupView,
        crate::routes::verification::VerificationCounters,
        crate::routes::verification::BlockPanelView,
        crate::routes::verification::BlockDrawView,
        crate::routes::verification::RunWindowView,
        crate::routes::verification::SignoffView,
        crate::routes::verification::EntryActionRequest,
        crate::routes::verification::EntryActionResponse,
        crate::routes::verification::SignoffRequest,
        crate::routes::verification::SignoffResponse,
        core_domain::entities::TimeEntryApprovalRecord,
        core_domain::entities::Notification,
        core_domain::entities::NotificationKind,
        crate::routes::notifications::NotificationPage,
        crate::routes::notifications::UnreadCount,
        crate::routes::notifications::MarkReadBulkRequest,
        crate::routes::notifications::MarkReadResult,
        crate::routes::notifications::PreferenceView,
        crate::routes::notifications::UpdatePreferenceRequest,
        core_domain::entities::AuditEvent,
        core_domain::entities::Actor,
        // instant-first write-path contract (the private build tracker IF1–IF3)
        crate::instant::MutationParams,
        crate::instant::MutationMeta,
        // unit-aware mass (shared contract across stock, purchasing and e-waste)
        core_domain::mass::WeightUnit,
        core_domain::mass::MassView,
        core_domain::mass::MassInput,
        // stock + consumables (Wave 32 lane 1)
        crate::routes::stock::StockItemView,
        crate::routes::stock::CustodyClassView,
        crate::routes::stock::ClassMovementView,
        crate::routes::stock::StockItemMutationResponse,
        crate::routes::stock::CreateStockItemRequest,
        crate::routes::stock::UpdateStockItemRequest,
        crate::routes::stock::ArchiveStockItemRequest,
        crate::routes::stock::StockItemListQuery,
        crate::routes::stock::StockLocationView,
        crate::routes::stock::StockLocationMutationResponse,
        crate::routes::stock::CreateStockLocationRequest,
        crate::routes::stock::UpdateStockLocationRequest,
        crate::routes::stock::LocationListQuery,
        crate::routes::stock::StockLevelView,
        crate::routes::stock::ThresholdsRequest,
        crate::routes::stock::ReceiveRequest,
        crate::routes::stock::ConsumeRequest,
        crate::routes::stock::AdjustRequest,
        crate::routes::stock::TransferRequest,
        crate::routes::stock::ShipOutRequest,
        crate::routes::stock::MovementMutationResponse,
        crate::routes::stock::StockMovementView,
        crate::routes::stock::MovementListQuery,
        crate::routes::stock::SerialListQuery,
        crate::routes::stock::StockSerialView,
        crate::routes::stock::OnHandRow,
        crate::routes::stock::OnHandQuery,
        crate::routes::stock::VelocityMutationless,
        crate::routes::stock::VelocityQuery,
        // rental pool (ADR 0035 decision 4, migration 0237)
        crate::routes::stock::PoolMoveRequest,
        crate::routes::stock::PoolMoveView,
        crate::routes::stock::PoolMutationResponse,
        crate::routes::stock::PoolUnitView,
        crate::routes::stock::PoolListQuery,
        // purchasing + vendors (Wave 32 lane 2, migration 0103)
        core_domain::entities::Vendor,
        core_domain::entities::VendorContact,
        core_domain::entities::ExternalLink,
        core_domain::entities::ExternalLinkKind,
        core_domain::entities::ExternalLinkSubject,
        core_domain::entities::PurchaseOrder,
        core_domain::entities::PurchaseOrderStatus,
        core_domain::entities::PurchaseOrderLine,
        core_domain::entities::PurchaseOrderRollup,
        core_domain::entities::ReceiptState,
        core_domain::entities::CloseKind,
        core_domain::entities::PurchaseReceipt,
        core_domain::entities::PurchaseReceiptLine,
        core_domain::entities::PurchaseBill,
        crate::routes::purchasing::PurchaseOrderSummary,
        crate::routes::purchasing::ListVendorsQuery,        crate::routes::purchasing::CreateVendorRequest,
        crate::routes::purchasing::UpdateVendorRequest,
        crate::routes::purchasing::VendorMutationResponse,
        crate::routes::purchasing::VendorDetail,
        crate::routes::purchasing::VendorContactInput,
        crate::routes::purchasing::ReplaceContactsRequest,
        crate::routes::purchasing::ContactsMutationResponse,
        crate::routes::purchasing::CreateExternalLinkRequest,
        crate::routes::purchasing::LinkMutationResponse,
        crate::routes::purchasing::ListOrdersQuery,
        crate::routes::purchasing::OrderLineInput,
        crate::routes::purchasing::AddOrderLineRequest,
        crate::routes::purchasing::DeleteOrderLineRequest,
        crate::routes::purchasing::CreateOrderRequest,
        crate::routes::purchasing::UpdateOrderRequest,
        crate::routes::purchasing::OrderLinePatch,
        crate::routes::purchasing::UpdateOrderLineRequest,
        crate::routes::purchasing::PurchaseOrderLineView,
        crate::routes::purchasing::PurchaseOrderIntentView,
        crate::routes::purchasing::ReceiptLineView,
        crate::routes::purchasing::PurchaseRechargeView,
        crate::routes::purchasing::RechargeFxView,
        crate::routes::purchasing::PurchaseReceiptView,
        crate::routes::purchasing::PurchaseOrderDetail,
        crate::routes::purchasing::OrderMutationResponse,
        crate::routes::purchasing::ReceiveLineInput,
        crate::routes::purchasing::ReceiveOrderRequest,
        crate::routes::purchasing::ReceiptMutationResponse,
        crate::routes::purchasing::CloseOrderRequest,
        crate::routes::purchasing::CancelOrderRequest,
        crate::routes::purchasing::RecordBillRequest,
        crate::routes::purchasing::BillMutationResponse,
        crate::routes::purchasing::DeeplinkEntry,
        crate::routes::purchasing::DeeplinkVendor,
        crate::routes::purchasing::PurchaseOrderDeeplinks,
        crate::routes::purchasing::RollupBillView,
        crate::routes::purchasing::ProjectCostRollupView,
        // tools checkout + toolboxes + client loans (Wave 32 lane 3)
        crate::routes::tools::CreateKitRequest,
        crate::routes::tools::UpdateKitRequest,
        crate::routes::tools::AddKitMemberRequest,
        crate::routes::tools::KitListQuery,
        crate::routes::tools::KitAvailabilityQuery,
        crate::routes::tools::ToolKitView,
        crate::routes::tools::KitMemberView,
        crate::routes::tools::ToolKitMutationResponse,
        crate::routes::tools::KitDetailResponse,
        crate::routes::tools::KitMutationWithMembersResponse,
        crate::routes::tools::KitAvailabilityMemberView,
        crate::routes::tools::KitAvailabilityResponse,
        crate::routes::tools::CreateCheckoutRequest,
        crate::routes::tools::CheckoutItemRequest,
        crate::routes::tools::CheckinRequest,
        crate::routes::tools::CheckinLineRequest,
        crate::routes::tools::ToolCheckoutView,
        crate::routes::tools::ToolCheckoutLineView,
        crate::routes::tools::ToolCheckoutMutationResponse,
        crate::routes::tools::ToolCheckoutDetailResponse,
        crate::routes::tools::CheckoutListQuery,
        crate::routes::tools::ToolSerialsQuery,
        crate::routes::tools::ToolSerialWhereaboutsView,
        crate::routes::tools::ToolAvailabilityQuery,
        crate::routes::tools::ToolAvailabilityView,
        crate::routes::loans::IssueLoanRequest,
        crate::routes::loans::LoanItemRequest,
        crate::routes::loans::ReturnLoanRequest,
        crate::routes::loans::LoanReturnLineRequest,
        crate::routes::loans::LoanListQuery,
        crate::routes::loans::ClientLoanView,
        crate::routes::loans::ClientLoanLineView,
        crate::routes::loans::ClientLoanMutationResponse,
        crate::routes::loans::ClientLoanDetailResponse,
        crate::routes::loans::RentalChargeView,
        crate::routes::loans::CreateVendorRentalRequest,
        crate::routes::loans::VendorRentalAssetRequest,
        crate::routes::loans::VendorRentalView,
        crate::routes::loans::VendorRentalMutationResponse,
        crate::routes::loans::VendorRentalListQuery,
        crate::routes::loans::VendorRentalReturnRequest,
        // e-waste custody (ADR 0035 decision 5, migration 0238)
        crate::routes::ewaste::IntakeLineRequest,
        crate::routes::ewaste::CreateIntakeRequest,
        crate::routes::ewaste::AddLineRequest,
        crate::routes::ewaste::RecordEventRequest,
        crate::routes::ewaste::SetDestructionRequest,
        crate::routes::ewaste::CloseIntakeRequest,
        crate::routes::ewaste::RecordDispositionRequest,
        crate::routes::ewaste::ListIntakesQuery,
        crate::routes::ewaste::ListDispositionsQuery,
        crate::routes::ewaste::IntakeDetailResponse,
        crate::routes::ewaste::IntakeMutationResponse,
        core_db::ewaste::EwasteIntake,
        core_db::ewaste::EwasteEvent,
        crate::routes::ewaste::EwasteIntakeLineView,
        crate::routes::ewaste::EwasteDispositionView,
        crate::routes::ewaste::PathwayWeightView,
        crate::routes::ewaste::WeightBalanceView,
        crate::routes::ewaste::IntakeSummaryView,
        // acquisition cost layers (ADR 0035 decision 3, migration 0258)
        crate::routes::acquisition_costs::CreateAcquisitionCostRequest,
        crate::routes::acquisition_costs::ReverseAcquisitionCostRequest,
        crate::routes::acquisition_costs::CostRollupQuery,
        crate::routes::acquisition_costs::AcquisitionCostMutationResponse,
        core_db::acquisition_costs::AcquisitionCost,
        core_db::acquisition_costs::AcquisitionCostAllocation,
        core_db::acquisition_costs::AcquisitionCostDetail,
        core_db::acquisition_costs::CostClassTotal,
        core_db::acquisition_costs::ReceiptLineValuation,
        core_db::acquisition_costs::ReceiptValuation,
        // label templates + rendering + scan resolution (Wave 32 lane 5)
        crate::routes::labels::LabelTemplateView,
        crate::routes::day_pack::DayPackView,
        crate::routes::day_pack::DayPackCounts,
        crate::routes::day_pack::DayPackTripView,
        crate::routes::day_pack::DayPackStopView,
        crate::routes::day_pack::DayPackLineView,
        crate::routes::day_pack::DayPackSourceView,
        crate::routes::day_pack::DayPackAvailabilityView,
        crate::routes::day_pack::DayPackHolderView,
        crate::routes::day_pack::DayPackKitView,
        crate::routes::day_pack::DayPackReminderView,
        crate::routes::day_pack::DayPackTickView,
        crate::routes::day_pack::DayPackTomorrowView,
        crate::routes::day_pack::DayPackQuery,
        crate::routes::day_pack::TicketPickView,
        crate::routes::day_pack::TicketPickRowView,
        crate::routes::day_pack::PickMutationResponse,
        crate::routes::day_pack::CreatePickRequest,
        crate::routes::day_pack::TicketPicksQuery,
        crate::routes::day_pack::TickMutationResponse,
        crate::routes::day_pack::CreateTickRequest,
        crate::routes::day_pack::DeleteTickQuery,
        crate::routes::day_pack::PackRuleView,
        crate::routes::day_pack::RuleMutationResponse,
        crate::routes::day_pack::CreateRuleRequest,
        crate::routes::day_pack::PatchRuleRequest,
        crate::routes::labels::LabelTemplateMutationResponse,
        crate::routes::labels::CreateLabelTemplateRequest,
        crate::routes::labels::UpdateLabelTemplateRequest,
        crate::routes::labels::TemplateListQuery,
        crate::routes::labels::PreviewLabelRequest,
        crate::routes::labels::RenderLabelRequest,
        crate::routes::labels::LabelEntityView,
        crate::routes::labels::LabelRenderResponse,
        crate::routes::scan::ScanResolveRequest,
        crate::routes::scan::ScanResolutionView,
        crate::routes::scan::ScanCandidateView,
        crate::routes::tickets::TicketMutationResponse,
        crate::routes::tickets::TicketStatusMutationResponse,
        crate::routes::tickets::TicketCommentMutationResponse,
        crate::routes::tickets::TicketChecklistMutationResponse,
        crate::routes::tickets::TicketChecklistBatchResponse,
        // undo as a core capability (the private build tracker IF7)
        crate::routes::undo::UndoStackQuery,
        crate::routes::undo::UndoMode,
        crate::routes::undo::UndoStep,
        crate::routes::undo::UndoFieldStep,
        crate::routes::undo::UndoStackResponse,
        crate::routes::undo::RevertTicketRequest,
        crate::routes::undo::RevertDetail,
        crate::routes::undo::TicketRevertResponse,
        crate::routes::clients::ClientMutationResponse,
        crate::routes::timers::TimerMutationResponse,
        crate::routes::timers::TimeEntryMutationResponse,
        core_domain::entities::TicketSlaState,
        core_domain::entities::SlaCalendar,
        core_domain::entities::BusinessCalendar,
        core_domain::entities::MaintenanceWindow,
        core_domain::entities::EscalationStep,
        core_domain::status::TicketStatusCategory,
        core_domain::status::Priority,
        core_domain::status::NoteKind,
        core_domain::workflow::TransitionEdge,
        crate::auth::handlers::LoginResponse,
        crate::auth::handlers::SessionInfo,
        crate::auth::mfa_handlers::TotpEnrollBeginResponse,
        crate::auth::mfa_handlers::RecoveryCodesResponse,
        crate::auth::mfa_handlers::TotpEnrollVerifyRequest,
        crate::auth::mfa_handlers::TotpDisableRequest,
        crate::auth::mfa_handlers::RegenerateRecoveryRequest,
        crate::auth::mfa_handlers::MfaVerifyRequest,
        crate::auth::mfa_handlers::MfaTokenRequest,
        crate::auth::mfa_handlers::WebauthnBeginResponse,
        crate::auth::mfa_handlers::WebauthnCredentialInfo,
        crate::routes::oidc::OidcProviderInfo,
        crate::routes::oidc::UpsertProviderRequest,
        crate::routes::oidc::PublicProvider,
        crate::routes::oidc::LinkBeginResponse,
        crate::routes::oidc::SsoExchangeRequest,
        crate::routes::oidc::SsoExchangeResponse,
        crate::routes::oidc::OidcPresetInfo,
        crate::routes::edge::EdgeSourceInfo,
        crate::routes::edge::UpsertEdgeSourceRequest,
        crate::routes::edge::EdgeLinkInfo,
        crate::routes::edge::CreateEdgeLinkRequest,
        crate::routes::edge::EdgeExchangeResponse,
        crate::routes::audit::AuditPage,
        crate::routes::provenance::ProvenancePage,
        crate::routes::provenance::ProvenanceEvent,
        core_domain::automations::AutomationCondition,
        core_domain::automations::AutomationAction,
        crate::routes::tickets::TicketSlaStatus,
        crate::routes::tickets::BatchTicketSlaEntry,
        crate::routes::tickets::BatchTicketSlaResponse,
        crate::routes::workspace::WorkspaceBootstrapResponse,
        crate::routes::workspace::WorkspaceBrand,
        crate::routes::workspace::WorkspaceStaffEntry,
        crate::routes::workspace::WorkspaceStaffDirectory,
        crate::routes::workspace::WorkspaceClientEntry,
        crate::routes::workspace::WorkspaceClientDirectory,
        crate::routes::workspace::WorkspaceCounters,
        crate::routes::workspace::WorkspaceBootstrapQuery,
        crate::routes::sla_admin::CreateCalendarRequest,
        crate::routes::sla_admin::UpdateCalendarRequest,
        crate::routes::sla_admin::PolicyView,
        crate::routes::sla_admin::LadderStepSpec,
        crate::routes::sla_admin::ReplaceLadderRequest,
        crate::routes::sla_admin::CreateRuleRequest,
        crate::routes::sla_admin::UpdateRuleRequest,
        crate::routes::internal::SlaVerdictRequest,
        crate::routes::internal::VerdictResponse,
        crate::routes::internal::EffectsRequest,
        crate::routes::settings::RegistryResponse,
        crate::routes::settings::DeclarationView,
        crate::routes::settings::ValueView,
        crate::routes::settings::UpdateSettingRequest,
        crate::routes::settings::EmailEnvelopeView,
        crate::routes::settings::EmailTokenView,
        crate::routes::settings::OrgProfileResponse,
        crate::routes::settings::PatchOrgRequest,
        crate::routes::user_cost_rates::UserCostRateResponse,
        crate::routes::user_cost_rates::PatchUserCostRateRequest,
        crate::routes::email_admin::InboundSettingsResponse,
        crate::routes::email_admin::PutInboundSettingsRequest,
        crate::routes::email_admin::PutBoardAddressRequest,
        crate::routes::email_admin::BoardAddressResponse,
        crate::routes::email_admin::MailSettingsResponse,
        crate::routes::email_admin::OutboundSettingsView,
        crate::routes::email_admin::BoardRouteView,
        crate::routes::email_admin::BoardIdentityView,
        crate::routes::email_admin::PutBoardIdentityRequest,
        crate::routes::email_admin::ReplyByEmailView,
        crate::routes::email_admin::CredentialsView,
        crate::routes::email_admin::CredentialView,
        crate::routes::email_admin::PutTransportCredentialsRequest,
        crate::routes::email_admin::PutOutboundSettingsRequest,
        crate::routes::email_admin::DeliveryLedgerResponse,
        crate::routes::email_admin::DeliveryLedgerRow,
        crate::routes::email_admin::EmailSourceView,
        crate::routes::email_admin::DeliveryCounts,
        crate::routes::email_admin::TestSendRequest,
        crate::routes::email_admin::TestSendResponse,
        crate::routes::notifications::OrgDefaultView,
        crate::routes::notifications::OrgDefaultsResponse,
        crate::routes::notifications::UpdateOrgDefaultRequest,
        // org-scoped pod-visibility matrix (Wave 12 lane 6)
        crate::routes::org_config::PodVisibilityView,
        crate::routes::org_config::PutPodVisibilityRequest,
        // self-host services visibility (Wave 36 lane 3)
        crate::routes::self_host::SelfHostView,
        crate::routes::self_host::ScanView,
        crate::routes::self_host::DetectionView,
        crate::routes::self_host::DetectionFile,
        crate::routes::self_host::ServiceView,
        crate::routes::self_host::DsnRow,
        crate::routes::self_host::SelfHostLinksView,
        crate::routes::self_host::GarageView,
        // transport certificate lifecycle view + action seam
        crate::routes::certificates::CertificateLifecycleView,
        crate::routes::certificates::CertificateIssuerView,
        crate::routes::certificates::CertificateAuthorityView,
        crate::routes::certificates::CertificateBundleView,
        crate::routes::certificates::CertificateLeafView,
        crate::routes::certificates::CertificateRolloverView,
        crate::routes::certificates::CertificateScheduleView,
        crate::routes::certificates::CertificateRenewalView,
        crate::routes::certificates::CertificateApplyStateView,
        crate::routes::certificates::CertificateRecommendedAction,
        crate::routes::certificates::CertificateActionKind,
        crate::routes::certificates::CertificateActionRequest,
        crate::routes::certificates::CertificateActionResponse,
        // per-ticket email read (Wave 12 lane 6)
        crate::routes::ticket_emails::TicketEmailsView,
        crate::routes::ticket_emails::TicketEmailRow,
        crate::routes::ticket_emails::EmailDeliveryView,
        crate::routes::byok::PutByokSecretRequest,
        crate::routes::byok::ByokSecretMutationResponse,
        crate::routes::byok::TestConnectionRequest,
        crate::routes::byok::TestConnectionResponse,
        crate::routes::byok::ByokOverviewResponse,
        // AI availability matrix + ledger DTOs (Wave 18 lane 1)
        crate::routes::ai_policy::AiSurfaceDto,
        crate::routes::ai_policy::AiGrantDto,
        crate::routes::ai_policy::AiCatalogDto,
        crate::routes::ai_policy::AiCapDto,
        crate::routes::ai_policy::AiCredentialDto,
        crate::routes::ai_policy::AiMatrixResponse,
        crate::routes::decision_config::DecisionSurfaceOverview,
        crate::routes::decision_config::DecisionOverviewResponse,
        crate::routes::decision_config::DecisionFeatureMutationResponse,
        crate::routes::decision_config::DecisionConfigMutationResponse,
        crate::routes::decision_config::DecisionRunsResponse,
        crate::routes::decision_config::DecisionRunView,
        crate::routes::decision_config::DecisionRunAnswer,
        crate::routes::decision_config::DecisionRunSummary,
        crate::routes::decision_config::PutDecisionFeaturesRequest,
        crate::routes::decision_config::PutDecisionConfigRequest,
        crate::routes::decision_config::DecisionPreviewRequest,
        crate::routes::ai_policy::PutAiCatalogRequest,
        crate::routes::ai_policy::AiCatalogMutationResponse,
        crate::routes::ai_policy::PutAiGrantRequest,
        crate::routes::ai_policy::AiGrantMutationResponse,
        crate::routes::ai_policy::PutAiCapRequest,
        crate::routes::ai_policy::AiCapMutationResponse,
        crate::routes::ai_policy::PutAiCredentialRequest,
        crate::routes::ai_policy::AiCredentialMutationResponse,
        crate::routes::ai_policy::PutAiPickRequest,
        crate::routes::ai_policy::AiPickMutationResponse,
        crate::routes::ai_policy::AiSurfaceAccessDto,
        crate::routes::ai_policy::AiMySurfacesResponse,
        crate::routes::ai_policy::AiAuthorizeRequest,
        crate::routes::ai_policy::AiAuthorizedCredential,
        crate::routes::ai_policy::AiCapState,
        crate::routes::ai_policy::AiAuthorizeResponse,
        crate::routes::ai_policy::AiMyUsageResponse,
        // Plugin-surface HTTP registration (Wave 18 lane 2b)
        crate::routes::ai_policy::AiPluginSurfacesResponse,
        crate::routes::ai_policy::PutAiPluginSurfaceRequest,
        crate::routes::ai_policy::AiPluginSurfaceMutationResponse,
        // ChatRunner (Wave 18 lane 2)
        crate::routes::chat_runner::ChatTurnRequest,
        crate::routes::chat_runner::LoopMessage,
        crate::routes::ai_policy::AiOrgUsageResponse,
        // org user management (Wave 11 lane 2)
        crate::routes::org_users::OrgUser,
        crate::routes::org_users::OrgUserListResponse,
        crate::routes::org_users::ListOrgUsersQuery,
        crate::routes::org_users::InviteUserRequest,
        crate::routes::org_users::InviteInfo,
        crate::routes::org_users::OrgUserMutationResponse,
        crate::routes::org_users::SetUserStatusRequest,
        crate::routes::org_users::SetUserRoleRequest,
        crate::routes::org_users::AcceptInviteRequest,
        // role directory + preset lifecycle (Wave 13 lane 6, RB1)
        crate::routes::roles::RoleView,
        crate::routes::roles::PresetView,
        crate::routes::roles::PortalTierView,
        crate::routes::templates::TemplateView,
        crate::routes::templates::TemplateVariableView,
        crate::routes::templates::TemplatesListResponse,
        crate::routes::templates::TemplateKindVocabulary,
        crate::routes::templates::CreateTemplateRequest,
        crate::routes::templates::ForkTemplateRequest,
        crate::routes::templates::UpdateTemplateRequest,
        crate::routes::templates::RestoreTemplateRequest,
        crate::routes::templates::TemplateMutationResponse,
        crate::routes::templates::RenderTemplateRequest,
        crate::routes::templates::RenderedTemplate,
        // canned responses/snippets close-out (Wave 34 lane 3)
        crate::routes::reply_snippets::ReplySnippetView,
        crate::routes::reply_snippets::ReplySnippetsListResponse,
        crate::routes::reply_snippets::CreateReplySnippetRequest,
        crate::routes::reply_snippets::ForkReplySnippetRequest,
        crate::routes::reply_snippets::UpdateReplySnippetRequest,
        crate::routes::reply_snippets::ReplySnippetMutationResponse,
        crate::routes::reply_snippets::RenderReplySnippetRequest,
        crate::routes::reply_snippets::RenderedReplySnippet,
        crate::routes::roles::RolesListResponse,
        crate::routes::roles::ForkRoleRequest,
        crate::routes::roles::RestoreRoleRequest,
        crate::routes::roles::RoleMutationResponse,
        // directory groups (Wave 52 lane R10, migration 0148)
        crate::routes::directory_groups::DirectoryGroupView,
        crate::routes::directory_groups::DirectoryGroupMemberView,
        crate::routes::directory_groups::DirectoryGroupRoleView,
        crate::routes::directory_groups::DirectoryGroupsListResponse,
        crate::routes::directory_groups::DirectoryGroupDetailResponse,
        crate::routes::directory_groups::DirectoryGroupMutationResponse,
        crate::routes::directory_groups::CreateDirectoryGroupRequest,
        crate::routes::directory_groups::UpdateDirectoryGroupRequest,
        // ticket taxonomy (Wave 11 lane 3)
        crate::routes::taxonomy::TaxonomyNodeView,
        crate::routes::taxonomy::ListTaxonomyQuery,
        crate::routes::taxonomy::TargetStatusOption,
        crate::routes::taxonomy::CreateTaxonomyNodeRequest,
        crate::routes::taxonomy::UpdateTaxonomyNodeRequest,
        crate::routes::taxonomy::ReparentCategoryRequest,
        crate::routes::taxonomy::RetireTaxonomyNodeRequest,
        crate::routes::taxonomy::TaxonomyMutationResponse,
        crate::routes::taxonomy::MoveBoardRequest,
        crate::routes::taxonomy::TicketBoardMoveResponse,
        core_domain::settings::SettingKind,
        core_domain::settings::SettingValue,
        // customization manifest (the private build tracker U5, policy §5)
        core_domain::entities::manifest::CustomizationManifest,
        core_domain::entities::manifest::ManifestSections,
        core_domain::entities::manifest::ManifestSla,
        core_domain::entities::manifest::ManifestCustomField,
        core_domain::entities::manifest::ManifestBoard,
        core_domain::entities::manifest::ManifestBoardStatus,
        core_domain::entities::manifest::ManifestTransition,
        core_domain::entities::manifest::ManifestAutomationRule,
        core_domain::entities::manifest::ManifestWebhook,
        core_domain::entities::manifest::ManifestApiKey,
        core_domain::entities::manifest::ManifestSetting,
        core_domain::entities::manifest::ManifestSlaCalendar,
        core_domain::entities::manifest::ManifestSlaPolicy,
        core_domain::entities::manifest::ManifestEscalationStep,
        core_domain::entities::manifest::ManifestClientWorkflowOverride,
        // per-client workflow overrides (Wave 12 lane 5, migration 0063)
        core_domain::workflow_overrides::OverrideValueKind,
        core_domain::workflow_overrides::Resolution,
        core_domain::workflow_overrides::ResolutionSource,
        core_domain::workflow_overrides::ResolvedDetail,
        core_domain::workflow_overrides::ClientOverrideRow,
        core_domain::workflow_overrides::OverrideEntry,
        core_domain::workflow_overrides::ClientWorkflowResolution,
        crate::routes::workflow_overrides::OverrideDeclarationView,
        crate::routes::workflow_overrides::OverrideRegistryResponse,
        crate::routes::workflow_overrides::PutOverrideRequest,
        crate::routes::workflow_overrides::OverrideMutationResponse,
        // report definitions as data (the private build tracker R3; ADR 0001)
        core_reports::ReportSpec,
        core_reports::SpecFilter,
        core_reports::FilterValue,
        core_reports::MeasureSpec,
        core_reports::Aggregate,
        core_reports::VizHint,
        // The card contract: one vocabulary for report and
        // dashboard cards, and the shape catalogue the authoring agent reads.
        // Only the types the wire references are registered — the refusal's
        // shape/failure classes travel as slugs on the error envelope.
        core_reports::CardSpec,
        core_reports::CardSize,
        core_reports::CardSpan,
        core_reports::CardHeight,
        core_reports::CardRefresh,
        // R6 builder catalog DTOs
        crate::routes::report_defs::ReportCatalog,
        crate::routes::report_defs::CatalogView,
        crate::routes::report_defs::CatalogColumn,
        crate::routes::report_defs::CatalogShape,
        crate::routes::report_defs::CatalogMeasure,
        crate::routes::report_defs::ReportDefinitionRunQuery,
        crate::routes::report_defs::RunSpecRequest,
        core_reports::ViewId,
        core_reports::AccessGate,
        core_reports::DatasetManifest,
        core_reports::manifest::Dataset,
        core_reports::manifest::DatasetTimeAnchor,
        core_reports::manifest::DatasetColumn,
        core_reports::manifest::DatasetMeasure,
        core_reports::manifest::MetricDefinition,
        core_reports::catalog::FilterOp,
        crate::routes::report_defs::DefinitionScope,
        crate::routes::report_defs::ReportDefinitionView,
        crate::routes::report_defs::ReportDefinitionList,
        crate::routes::report_defs::CreateReportDefinitionRequest,
        crate::routes::report_defs::UpdateReportDefinitionRequest,
        crate::routes::report_defs::ReportDefinitionMutationResponse,
        crate::routes::analytics_reports::UtilizationQuery,
        crate::routes::analytics_reports::UtilizationRow,
        crate::routes::analytics_reports::UtilizationSummary,
        crate::routes::analytics_reports::AvailabilityWarning,
        crate::routes::analytics_reports::UtilizationReport,
        crate::routes::analytics_reports::UtilizationEntriesQuery,
        crate::routes::analytics_reports::UtilizationEntryRow,
        crate::routes::analytics_reports::UtilizationEntriesReport,
        crate::routes::analytics_reports::MrrVarianceQuery,
        crate::routes::analytics_reports::MrrMovementBreakdown,
        crate::routes::analytics_reports::MrrVarianceMonth,
        crate::routes::analytics_reports::MrrVarianceSummary,
        crate::routes::analytics_reports::MrrVarianceReport,
        crate::routes::analytics_reports::ProfitabilityQuery,
        crate::routes::analytics_reports::ProfitabilityRow,
        crate::routes::analytics_reports::ProfitabilitySummary,
        crate::routes::analytics_reports::ProfitabilityReport,
        crate::routes::analytics_reports::ProfitabilityFactsQuery,
        crate::routes::analytics_reports::ProfitabilityFactRow,
        crate::routes::analytics_reports::ProfitabilityFactsReport,
        crate::routes::analytics_reports::ChurnCohortQuery,
        crate::routes::analytics_reports::CohortCell,
        crate::routes::analytics_reports::CohortRow,
        crate::routes::analytics_reports::CohortPeriodSummary,
        crate::routes::analytics_reports::CohortSummary,
        crate::routes::analytics_reports::ChurnCohortReport,
        crate::routes::analytics_datasets::DatasetDataQuery,
        crate::routes::analytics_datasets::DatasetDataResponse,
        crate::routes::bi_connections::BiTargetKind,
        crate::routes::bi_connections::CreateBiConnectionRequest,
        crate::routes::bi_connections::UpdateBiConnectionRequest,
        crate::routes::bi_connections::RotateBiCredentialRequest,
        crate::routes::bi_connections::BiConnectionView,
        crate::routes::bi_connections::BiConnectionList,
        crate::routes::bi_connections::BiConnectionCreatedResponse,
        crate::routes::bi_connections::BiTestCheck,
        crate::routes::bi_connections::BiConnectionTestResult,
        crate::routes::dashboards::DashboardSnapshot,
        crate::routes::dashboards::DashboardSnapshotQuery,
        // report authoring (Wave 46 lane 3)
        crate::routes::report_authoring::AuthorReportRequest,
        crate::routes::report_authoring::AuthorReportResponse,
        crate::routes::report_authoring::AuthorReportCatalogue,
        crate::routes::report_authoring::ReportAuthoringTarget,
        crate::routes::report_authoring::ReportDraft,
        crate::routes::report_authoring::DashboardDraft,
        crate::routes::report_authoring::DashboardCardDraft,
        crate::routes::report_authoring::DashboardPlacement,
        crate::routes::report_authoring::ArrangementAdjustment,
        crate::routes::report_authoring::ReportAuthoringIssue,
        crate::routes::report_authoring::ReportDiffEntry,
        // money authoring
        crate::routes::money_authoring::AuthorMoneyRequest,
        crate::routes::money_authoring::AuthorQuoteResponse,
        crate::routes::money_authoring::AuthorContractResponse,
        crate::routes::money_authoring::QuoteDraft,
        crate::routes::money_authoring::QuoteLineDraft,
        crate::routes::money_authoring::ContractDraft,
        crate::routes::money_authoring::MoneyAuthoringIssue,
        crate::routes::money_authoring::MoneyAuthorUsage,
        crate::routes::money_authoring::MoneyAuthorModel,
        // scheduled report delivery (the private build tracker R4)
        crate::routes::report_schedules::ScheduleCadence,
        crate::routes::report_schedules::ReportScheduleView,
        crate::routes::report_schedules::ReportSchedulePage,
        crate::routes::report_schedules::ScheduleListQuery,
        crate::routes::report_schedules::CreateReportScheduleRequest,
        crate::routes::report_schedules::UpdateReportScheduleRequest,
        crate::routes::report_schedules::ReportScheduleMutationResponse,
        crate::routes::report_schedules::ReportDeliveryView,
        crate::routes::report_schedules::ReportDeliveryPage,
        crate::routes::report_schedules::DeliveryListQuery,
        // credit notes (the private build tracker Money+docs backend gap)
        crate::routes::credit_notes::IssueCreditNoteRequest,
        crate::routes::credit_notes::CreditNoteDetail,
        crate::routes::credit_notes::CreditNoteListQuery,
        crate::routes::credit_notes::ApplyCreditNoteRequest,
        crate::routes::credit_notes::RefundCreditNoteRequest,
        crate::routes::credit_notes::VoidCreditNoteRequest,
        crate::routes::credit_notes::CreditNoteMutationResponse,
        crate::routes::credit_notes::CreditNoteAllocationResponse,
        // accounting export (claims-gaps G1–G3)
        crate::routes::accounting_export::ExportRequest,
        crate::routes::accounting_export::ExportRunView,
        crate::routes::accounting_export::ExportReceiptView,
        crate::routes::accounting_export::RunListQuery,
        crate::routes::accounting_export::LedgerView,
        crate::routes::accounting_export::LedgerAccountView,
        crate::routes::accounting_export::TaxCodeView,
        crate::routes::accounting_export::TaxMappingView,
        crate::routes::accounting_export::ClassAccountView,
        crate::routes::accounting_export::SetClassAccountRequest,
        crate::routes::accounting_export::PackageRecordView,
        crate::routes::accounting_export::AccountTotalView,
        crate::routes::accounting_export::KindTotalView,
        crate::routes::accounting_export::AccountingPackageView,
        crate::routes::accounting_export::UpsertTaxMappingRequest,
        crate::routes::accounting_export::TaxMappingListQuery,
        // quote builder + catalog + sales pipeline (Wave 12 lane 2)
        crate::routes::catalog::CreateCatalogItemRequest,
        crate::routes::catalog::UpdateCatalogItemRequest,
        crate::routes::catalog::ArchiveCatalogItemRequest,
        crate::routes::catalog::CatalogListQuery,
        crate::routes::catalog::CatalogItemMutationResponse,
        crate::routes::quotes::CreateQuoteRequest,
        crate::routes::quotes::UpdateQuoteRequest,
        crate::routes::quotes::QuoteLineInput,
        crate::routes::quotes::QuoteListQuery,
        crate::routes::quotes::QuoteLifecycleRequest,
        crate::routes::quotes::ConvertQuoteRequest,
        crate::routes::quotes::QuoteDetail,
        crate::routes::quotes::QuoteMutationResponse,
        crate::routes::quotes::ConvertQuoteResponse,
        crate::routes::fx::RecordRateRequest,
        crate::routes::fx::RateListQuery,
        crate::routes::fx::ResolveRateQuery,
        crate::routes::fx::RateMutationResponse,
        crate::routes::fx::ReconciliationQuery,
        core_domain::entities::FxRateEntry,
        core_domain::entities::FxReconciliationRow,
        // ephemeral presence (Wave 12 lane 12)
        crate::realtime::PresenceViewer,
        crate::routes::presence::HeartbeatRequest,
        crate::routes::presence::PresenceRoster,
        crate::routes::pipeline::CreateStageRequest,
        crate::routes::pipeline::UpdateStageRequest,
        crate::routes::pipeline::StageListQuery,
        crate::routes::pipeline::CreateDealRequest,
        crate::routes::pipeline::UpdateDealRequest,
        crate::routes::pipeline::MoveStageRequest,
        crate::routes::pipeline::DealListQuery,
        crate::routes::pipeline::DealDetail,
        crate::routes::pipeline::StageMutationResponse,
        crate::routes::pipeline::DealMutationResponse,
        crate::routes::invoices::SendStatementRequest,
        crate::routes::invoices::SendStatementResponse,
        crate::routes::portal::PortalLoginRequest,
        crate::routes::portal::PortalRefreshRequest,
        crate::routes::portal::PortalLoginResponse,
        crate::routes::portal::PortalProfile,
        crate::routes::portal::PortalTicketListQuery,
        crate::routes::portal::PortalTicketDetail,
        crate::routes::portal::PortalTicketView,
        crate::routes::portal::PortalReplyRequest,
        crate::routes::portal_admin::CreatePortalUserRequest,
        crate::routes::portal_admin::PatchPortalUserRequest,
        crate::routes::portal_admin::BoardExposureView,
        crate::routes::portal_admin::PutExposureRequest,
        core_domain::entities::PortalUser,
        core_domain::entities::PortalRole,
        core_domain::entities::PortalUserStatus,
        crate::routes::webhook_admin::WebhookView,
        crate::routes::webhook_admin::WebhookList,
        crate::routes::webhook_admin::WebhookSecretResponse,
        crate::routes::webhook_admin::CreateWebhookRequest,
        crate::routes::webhook_admin::UpdateWebhookRequest,
        crate::routes::webhook_admin::DeliveryAttemptView,
        crate::routes::webhook_admin::DeliveryPage,
        crate::routes::webhook_admin::DeliveryQuery,
        crate::routes::webhook_admin::TestFireResponse,
        crate::routes::api_keys::ApiKeyView,
        crate::routes::api_keys::ApiKeyList,
        crate::routes::api_keys::CreateApiKeyRequest,
        crate::routes::api_keys::ApiKeyCreatedResponse,
        // service accounts + client-certificate auth (Wave 47 lane A9)
        crate::routes::service_accounts::ServiceAccountView,
        crate::routes::service_accounts::ServiceAccountList,
        crate::routes::service_accounts::CreateServiceAccountRequest,
        crate::routes::service_accounts::UpdateServiceAccountRequest,
        // scheduling (the private build tracker 2.12)
        core_domain::entities::Appointment,
        core_domain::entities::AppointmentKind,
        core_domain::entities::AppointmentStatus,
        core_domain::entities::AvailabilityWindow,
        core_domain::entities::OnCallBlock,
        core_domain::entities::CalendarExclusion,
        crate::routes::scheduling::CreateAppointmentRequest,
        crate::routes::scheduling::PatchAppointmentRequest,
        crate::routes::scheduling::MoveAppointmentRequest,
        crate::routes::scheduling::ConflictCheckRequest,
        crate::routes::scheduling::ConflictCheckResponse,
        crate::routes::scheduling::ConflictView,
        // two-way calendar sync (Wave 14 lane 2)
        core_domain::entities::CalendarSyncDirection,
        core_domain::entities::CalendarSyncStatus,
        core_domain::entities::CalendarSyncEvent,
        crate::routes::calendar_sync::CalendarSyncConnectionView,
        crate::routes::calendar_sync::CreateConnectionRequest,
        crate::routes::calendar_sync::OAuthStartResponse,
        crate::routes::calendar_sync::OAuthCallbackQuery,
        crate::routes::calendar_sync::OAuthCallbackResult,
        crate::routes::calendar_sync::UpdateConnectionRequest,
        crate::routes::calendar_sync::ConnectionView,
        crate::routes::calendar_sync::SyncOutcomeResponse,
        crate::routes::calendar_sync::SyncOutcomeWire,
        crate::routes::calendar_sync::EventsListResponse,
        crate::routes::calendar_sync::SyncForceQuery,
        // plugin runtime v2 + marketplace registry (Wave 14 lane 5)
        core_domain::entities::PluginManifestV2,
        core_domain::entities::PluginInstallStatus,
        core_domain::entities::PluginCapability,
        crate::routes::plugins::CatalogEntryView,
        crate::routes::plugins::InstallView,
        crate::routes::plugins::PublishCatalogEntryRequest,
        crate::routes::plugins::PluginManifestBody,
        crate::routes::plugins::AppendVersionRequest,
        crate::routes::plugins::RevokeCatalogEntryRequest,
        crate::routes::plugins::InstallPluginRequest,
        crate::routes::plugins::UpdateInstallRequest,
        // Wave 53 lane 12: the credential-binding consent surface
        crate::routes::plugin_credentials::CredentialBindingInput,
        crate::routes::plugin_credentials::CredentialBindingView,
        // §4.6 plugin surface registry (Wave 34 lane 4)
        crate::routes::plugin_surface::SurfaceEntryView,
        crate::routes::plugin_surface::SurfaceEntryList,
        // the workflow node registry (Wave 43 lane 13)
        crate::routes::workflow_nodes::NodeView,
        crate::routes::workflow_nodes::NodeCatalogueView,
        crate::routes::workflow_nodes::PluginNodeView,
        crate::routes::workflow_nodes::PluginNodeListView,
        // the workflow run ledger (Wave 43 lane 14)
        crate::routes::backup_verification::VerificationPeriodView,
        crate::routes::backup_verification::VerificationFollowupView,
        crate::routes::backup_verification::ClientVerificationQuery,
        crate::routes::backup_verification::ClientVerificationView,
        crate::routes::backup_verification::VerificationQueueRow,
        crate::routes::backup_verification::VerificationQueueView,
        crate::routes::workflow_runs::RunView,
        crate::routes::workflow_runs::RunListResponse,
        crate::routes::workflow_runs::RunStepView,
        crate::routes::workflow_runs::RunStepListResponse,
        crate::routes::workflow_runs::RunDetailView,
        crate::routes::workflow_runs::RunListQuery,
        crate::routes::workflow_runs::RunStepListQuery,
        crate::routes::workflow_runs::RetryRunRequest,
        crate::routes::workflow_runs::RunRetryResponse,
        // workflow document authoring (Wave 43 lane 16)
        crate::routes::workflow_documents::WorkflowDocumentView,
        crate::routes::workflow_documents::WorkflowDocumentListView,
        crate::routes::workflow_documents::CreateWorkflowDocumentRequest,
        crate::routes::workflow_documents::UpdateWorkflowDocumentRequest,
        // workflow engine expansion
        crate::routes::workflow_execution::ManualRunRequest,
        crate::routes::workflow_execution::ManualRunResponse,
        crate::routes::workflow_execution::SimulateWorkflowRequest,
        crate::routes::workflow_execution::SimulationResponse,
        crate::routes::workflow_execution::ApplicableQuery,
        crate::routes::workflow_execution::ApplicableWorkflowView,
        crate::routes::workflow_execution::ApplicableWorkflowsResponse,
        crate::routes::workflow_schedules::ScheduleView,
        crate::routes::workflow_schedules::ScheduleListView,
        crate::routes::workflow_schedules::WorkflowScheduleMutationResponse,
        crate::routes::workflow_schedules::WorkflowScheduleListQuery,
        crate::routes::workflow_schedules::WorkflowScheduleCreateRequest,
        crate::routes::workflow_schedules::WorkflowScheduleUpdateRequest,
        crate::routes::workflow_schedules::ScheduleRunsQuery,
        crate::routes::workflow_schedules::ScheduleRunsResponse,
        crate::routes::workflow_tasks::TaskView,
        crate::routes::workflow_tasks::TaskInboxQuery,
        crate::routes::workflow_tasks::TaskInboxResponse,
        crate::routes::workflow_tasks::CompleteTaskRequest,
        crate::routes::workflow_tasks::WaiveTaskRequest,
        crate::routes::workflow_tasks::WorkflowTaskMutationResponse,
        // "describe it" → a workflow draft (Wave 43 lane 17)
        crate::routes::workflow_authoring::AuthorWorkflowRequest,
        crate::routes::workflow_authoring::AuthorWorkflowResponse,
        crate::routes::workflow_authoring::AuthorModelInfo,
        crate::routes::workflow_authoring::AuthorUsage,
        crate::routes::workflow_authoring::AuthorCatalogueInfo,
        crate::routes::workflow_authoring::AuthoringIssue,
        crate::routes::workflow_authoring::AuthoringToolCall,
        crate::routes::workflow_authoring::DiffEntry,
        crate::routes::workflow_authoring::WorkflowValidateView,
        crate::routes::workflow_authoring::CatalogueNode,
        crate::routes::workflow_templates::CapabilitiesView,
        crate::routes::workflow_templates::WorkflowTemplateView,
        crate::routes::workflow_templates::TemplateInstallSummary,
        crate::routes::workflow_templates::TemplateCatalogueView,
        crate::routes::workflow_templates::TemplateDetailView,
        crate::routes::workflow_templates::UseTemplateRequest,
        crate::routes::workflow_templates::ForkWorkflowRequest,
        crate::routes::workflow_templates::ConfirmSetupRequest,
        crate::routes::workflow_templates::TemplateUpdatePreview,
        crate::routes::workflow_templates::ApplyTemplateUpdateRequest,
        crate::routes::workflow_templates::DismissUpdateRequest,
        crate::routes::workflow_templates::DismissUpdateResponse,
        // ADR 0009 distribution lifecycle (Wave 16 lane 7) + Wave 24 theme packs
        crate::routes::plugin_distribution::ThemePackList,
        crate::routes::plugin_distribution::ThemePackView,
        crate::routes::plugin_distribution::StageFromRegistryRequest,
        crate::routes::plugin_distribution::StageFromGithubRequest,
        crate::routes::plugin_distribution::StageSkillRequest,
        crate::routes::plugin_distribution::StagedItemView,
        crate::routes::plugin_distribution::ConsentView,
        crate::routes::plugin_distribution::ApproveStagedRequest,
        crate::routes::plugin_distribution::RefuseStagedRequest,
        crate::routes::plugin_distribution::ProposeUpdateRequest,
        crate::routes::plugin_distribution::UpdateProposalView,
        crate::routes::plugin_distribution::ConsentDiffView,
        crate::routes::plugin_distribution::PutInstallSettingsRequest,
        crate::routes::plugin_distribution::InstallSettingsView,
        crate::routes::plugin_distribution::ProvenanceView,
        crate::routes::plugin_distribution::SetSkillEnabledRequest,
        crate::routes::plugin_distribution::SkillVersionView,
        // Installed identity bundles (Wave 62 lane `p62-identity-lifecycle`)
        crate::routes::plugin_distribution::RevokeIdentityBundleRequest,
        core_domain::entities::identity_bundle::IdentityBundleInstall,
        crate::routes::directory_groups::DirectoryGroupsListQuery,
        core_domain::entities::agent_skills::AgentSkillVersion,
        core_domain::entities::agent_skills::SkillManifest,
        core_domain::events::PluginStagedImportCreated,
        core_domain::events::PluginStagedImportApproved,
        core_domain::events::PluginStagedImportRefused,
        core_domain::events::PluginUpdatePending,
        core_domain::events::PluginSettingsUpdated,
        // Marketplace v2
        crate::routes::plugin_distribution::VerifyPublisherRequest,
        crate::routes::plugin_distribution::PublisherVerificationView,
        crate::routes::plugin_distribution::ListRatingsQuery,
        crate::routes::plugin_distribution::PutRatingRequest,
        crate::routes::plugin_distribution::RatingSummary,
        crate::routes::plugin_distribution::RatingMineView,
        crate::routes::plugin_distribution::RatingListView,
        crate::routes::transcription::TranscriptionResponse,
        // Ecosystem connectors schemas
        crate::routes::integrations::ConnectorInstallRequest,
        crate::routes::integrations::ConnectorIndexResponse,
        crate::routes::integrations::ConnectorInstallationView,
        crate::routes::integrations::TestResult,
        crate::routes::integrations::VoipCallLogRequest,
        crate::routes::integrations::VoipCallLogResponse,
        crate::routes::integrations::PricingFeedBatchRequest,
        crate::routes::integrations::PricingFeedEntryRequest,
        crate::routes::integrations::PricingFeedBatchResponse,
        crate::routes::integrations::PricingFeedApplyResponse,
        crate::routes::integrations::PricingFeedOutcomeView,
        // Connector read surfaces (ADR 0032/0033)
        crate::routes::connector_actions::ExternalActionsResponse,
        crate::routes::connector_actions::CapabilityView,
        crate::routes::connector_actions::ProviderView,
        crate::routes::connector_actions::ActionView,
        crate::routes::connector_actions::ConnectorRosterResponse,
        crate::routes::connector_actions::ConnectorRosterView,
        crate::routes::connector_actions::ConnectorConnectionView,
        // Connector write surfaces (migration 0186)
        crate::routes::connector_actions::ConnectorCreateConnectionRequest,
        crate::routes::connector_actions::ConnectorUpdateConnectionRequest,
        crate::routes::connector_actions::CreateBindingRequest,
        crate::routes::connector_actions::UpdateBindingRequest,
        crate::routes::connector_actions::BindingView,
        crate::routes::connector_actions::BindingListResponse,
        crate::routes::connector_actions::CapabilityDefaultRequest,
        crate::routes::connector_actions::CapabilityDefaultView,
        crate::routes::connector_actions::CapabilityScopeQuery,

        // Connector callbacks and the ticket share (G7/G8/G9)
        crate::routes::connector_inbound::ShareTicketRequest,
        crate::routes::connector_inbound::ShareTicketResponse,
        crate::routes::connector_inbound::SharedChannelView,
        crate::routes::roles::UpdateRoleRequest,
        core_domain::entities::PluginPublisherVerification,
        core_domain::entities::PluginRating,
        core_domain::events::PluginPublisherVerified,
        core_domain::events::PluginPublisherRevoked,
        core_domain::events::PluginRatingRecorded,
        // dispatch board (the private build tracker 2.19)
        crate::routes::dispatch::DispatchDayQuery,
        crate::routes::dispatch::DispatchDayView,
        crate::routes::dispatch::DispatchAppointment,
        crate::routes::dispatch::TechnicianView,
        crate::routes::dispatch::BulkMoveRequest,
        crate::routes::dispatch::MoveSpec,
        crate::routes::dispatch::BulkMoveResponse,
        crate::routes::dispatch::AssignRequest,
        // dispatch v2 schemas (Wave 9 lane 9)
        crate::routes::dispatch::CapacityQuery,
        crate::routes::dispatch::CapacityHorizonView,
        crate::routes::dispatch::TechnicianCapacity,
        crate::routes::dispatch::DayCapacity,
        crate::routes::dispatch::DispatchQueueQuery,
        crate::routes::dispatch::DispatchQueueView,
        crate::routes::dispatch::QueuedTicket,
        crate::routes::dispatch::SetQueueRankRequest,
        crate::routes::dispatch::QueueMutationResponse,
        crate::routes::dispatch::SkillsCatalogView,
        // work-next + resource planning schemas (Wave 34 claims close-out)
        crate::routes::dispatch::WorkNextQueueQuery,
        crate::routes::dispatch::WorkNextMutation,
        crate::routes::dispatch::WorkNextRemovalQuery,
        crate::routes::dispatch::WorkNextEntryView,
        crate::routes::dispatch::WorkNextQueueView,
        crate::routes::dispatch::PhaseAllocationQuery,
        crate::routes::dispatch::PhaseAllocationMutation,
        crate::routes::dispatch::PhaseAllocationView,
        crate::routes::dispatch::PhaseAllocationListView,
        crate::routes::dispatch::CapacityForecastView,
        crate::routes::dispatch::CapacityForecastEntryView,
        crate::routes::dispatch::SkillCatalogEntry,
        crate::routes::dispatch::ReplaceUserSkillsRequest,
        crate::routes::dispatch::SkillInput,
        crate::routes::dispatch::UserSkillsView,
        crate::routes::dispatch::UserSkillsMutationResponse,
        crate::routes::dispatch::MatchQuery,
        crate::routes::dispatch::MatchView,
        crate::routes::dispatch::TicketMatch,
        crate::routes::dispatch::MatchCandidate,
        crate::routes::dispatch::ReplaceTicketSkillsRequest,
        crate::routes::dispatch::TicketSkillsView,
        crate::routes::dispatch::TicketSkillsMutationResponse,
        crate::routes::dispatch::TravelDraftView,
        crate::routes::dispatch::TravelDraftMutationResponse,
        crate::routes::dispatch::CreateTravelDraftRequest,
        crate::routes::dispatch::PatchTravelDraftRequest,
        crate::routes::dispatch::ListTravelDraftsQuery,
        crate::routes::dispatch::SubmitTravelDraftRequest,
        crate::routes::dispatch::DispatchStatusShade,
        // dispatch v3 — routing schemas
        crate::routes::routing::RoutingDayQuery,
        crate::routes::routing::RoutingDayView,
        crate::routes::routing::RoutingProviderStatus,
        crate::routes::routing::TravelPlaceView,
        crate::routes::routing::TravelWarningView,
        crate::routes::routing::JourneyLegView,
        crate::routes::routing::JourneyStopView,
        crate::routes::routing::StartPointView,
        crate::routes::routing::TechnicianJourneyView,
        crate::routes::routing::TravelSuggestionView,
        crate::routes::routing::SuggestionSetView,
        crate::routes::routing::JourneyStartQuery,
        crate::routes::routing::JourneyStartView,
        crate::routes::routing::SetJourneyStartRequest,
        crate::routes::routing::JourneyStartMutationResponse,
        crate::routes::routing::ReconciliationQuery,
        crate::routes::routing::ReconciliationView,
        crate::routes::routing::ReconciliationRow,
        crate::routes::routing::CreateTravelExpenseRequest,
        // dispatch connector schemas
        crate::routes::dispatch_connector::ConnectorScheduleQuery,
        crate::routes::dispatch_connector::ConnectorScheduleView,
        crate::routes::dispatch_connector::ConnectorAppointment,
        crate::routes::dispatch_connector::ConnectorStatusView,
        crate::routes::dispatch_connector::ConnectorTechniciansView,
        crate::routes::dispatch_connector::ConnectorTechnician,
        crate::routes::dispatch_connector::PushStatusRequest,
        crate::routes::dispatch_connector::PushStatusResponse,
        crate::routes::dispatch_connector::PushStatusMutationResponse,
        crate::routes::calendar::CalendarViewResponse,
        crate::routes::calendar::CalendarItem,
        crate::routes::calendar::DayWeekQuery,
        crate::routes::calendar::TeamRangeQuery,
        crate::routes::availability::CreateAvailabilityRequest,
        crate::routes::availability::AvailabilityListResponse,
        crate::routes::availability::AvailabilityQuery,
        crate::routes::availability::CreateOnCallRequest,
        crate::routes::availability::CreateExclusionRequest,
        crate::routes::availability::RangeParams,
        crate::routes::availability::OwnedDeleteQuery,
        crate::routes::search::SearchQuery,
        crate::routes::search::SearchResponse,
        crate::routes::search::SearchResult,
        // contracts + recurring billing rules (Wave 8b billing lane)
        core_domain::entities::Contract,
        core_domain::entities::ContractRate,
        core_domain::entities::ContractFixedFee,
        core_domain::entities::ContractType,
        core_domain::entities::ContractStatus,
        core_domain::entities::BillingFrequency,
        core_domain::entities::BillingLineKind,
        core_domain::entities::BillingCandidateLine,
        core_domain::entities::BillingEvaluation,
        core_domain::entities::ContractBlock,
        core_domain::entities::ContractCap,
        core_domain::entities::ContractEscalator,
        core_domain::entities::ContractChangeOrder,
        core_domain::entities::ContractSlaCredit,
        core_domain::entities::CapReachedBehavior,
        core_domain::entities::UnitBasis,
        crate::routes::billing::RateSpec,
        crate::routes::billing::FeeSpec,
        crate::routes::billing::BlockSpec,
        crate::routes::billing::CapSpec,
        crate::routes::billing::EscalatorSpec,
        crate::routes::billing::CreateContractRequest,
        crate::routes::billing::PatchContractRequest,
        crate::routes::billing::ContractDetail,
        crate::routes::billing::ContractMutationResponse,
        crate::routes::billing::ContractListQuery,
        crate::routes::billing::PreviewQuery,
        crate::routes::billing::OrgBillingPreview,
        crate::routes::billing::CreateChangeOrderRequest,
        crate::routes::billing::TransitionChangeOrderRequest,
        crate::routes::billing::CreateSlaCreditRequest,
        core_domain::entities::Invoice,
        core_domain::entities::InvoiceLine,
        core_domain::entities::InvoicePayment,
        core_domain::entities::InvoiceRun,
        core_domain::entities::InvoiceStatus,
        core_domain::entities::DunningState,
        crate::routes::invoices::CreateInvoiceRunRequest,
        crate::routes::invoices::IssuedInvoice,
        crate::routes::invoices::InvoiceRunResponse,
        crate::routes::invoices::InvoiceListQuery,
        crate::routes::invoices::InvoiceDetail,
        crate::routes::invoices::IssueInvoiceRequest,
        crate::routes::invoices::IssueInvoiceResponse,
        crate::routes::invoices::VoidInvoiceRequest,
        crate::routes::invoices::RecordPaymentRequest,
        crate::routes::invoices::DunningTransitionRequest,
        crate::routes::invoices::InvoiceMutationResponse,
        crate::routes::invoices::PaymentMutationResponse,
        // attachments (the private build tracker 2.14)
        core_domain::entities::Attachment,
        core_domain::entities::AttachmentKind,
        // download ticket: the presigned alternative to the streamed bytes
        // (Wave 52 lane P7)
        crate::routes::attachments::AttachmentDownloadTicket,
        crate::routes::attachments::DownloadMode,
        crate::routes::attachments::DownloadTicketQuery,
        // Wave 43 track 2 lane 12: sign-off evidence + consent models.
        core_domain::entities::SignOff,
        core_domain::entities::SignOffConsent,
        core_domain::entities::SignOffRevocation,
        core_domain::entities::SignOffSignerKind,
        core_domain::entities::SignOffView,
        crate::routes::portal::PortalAttachmentView,
        // portal v2 (the private build tracker Phase 3): invoices, KB, appointment requests
        crate::routes::portal_v2::PortalInvoice,
        crate::routes::portal_v2::PortalInvoiceDetail,
        crate::routes::portal_v2::PortalQuote,
        crate::routes::portal_v2::PortalQuoteLine,
        crate::routes::portal_v2::PortalQuoteDetail,
        crate::routes::portal_v2::PortalQuoteEsign,
        crate::routes::portal_v2::PortalQuoteDecisionRequest,
        crate::routes::portal_v2::PortalQuoteDecisionResponse,
        crate::routes::portal_v2::PortalPaymentView,
        crate::routes::portal_v2::PortalPayRequest,
        crate::routes::portal_v2::PortalPayResponse,
        crate::routes::portal_v2::PortalKbSearchHit,
        crate::routes::portal_v2::PortalArticleListQuery,
        crate::routes::portal_v2::PortalKbSearchQuery,
        crate::routes::portal_v2::PortalSlotInterval,
        crate::routes::portal_v2::PortalStaffSlots,
        crate::routes::portal_v2::PortalSlotsQuery,
        crate::routes::portal_v2::PortalCreateAppointmentRequest,
        crate::routes::portal_v2::PortalCancelRequest,
        crate::routes::portal_v2::PortalAppointmentRequestMutationResponse,
        // staff-side appointment-request decisions (Portal v2)
        core_domain::entities::appointment_request::AppointmentRequest,
        core_domain::entities::appointment_request::AppointmentRequestStatus,
        crate::routes::appointment_requests::AppointmentRequestListQuery,
        crate::routes::appointment_requests::DecideAppointmentRequest,
        crate::routes::appointment_requests::DecideResponse,
        // knowledge base (the private build tracker Phase 3 native KB v1)
        core_domain::entities::kb::KbCategory,
        core_domain::entities::kb::KbArticle,
        core_domain::entities::kb::KbArticleStatus,
        crate::routes::kb::CreateCategoryRequest,
        crate::routes::kb::UpdateCategoryRequest,
        crate::routes::kb::CategoryMutationResponse,
        crate::routes::kb::CreateArticleRequest,
        crate::routes::kb::UpdateArticleRequest,
        crate::routes::kb::ArticleMutationResponse,
        crate::routes::kb::ArticleDetail,
        crate::routes::kb::ArticleListQuery,
        // KB rich content (Wave 13 lane 4, KB1/KB2); the ADR 0007 content
        // model (Wave 16 lane 2) rides the existing schemas — content_jsonb
        // sits on KbArticle/Create/Update, ArticleDetail adds the render.
        // KB rich content (Wave 13 lane 4, KB1/KB2)
        core_domain::entities::kb_rich::KbEmbedProvider,
        core_domain::entities::kb_rich::KbEmbed,
        core_domain::entities::kb_rich::KbExternalDocument,
        core_domain::entities::kb_rich::ExternalDocUrlKind,
        core_domain::entities::kb_rich::LinkCheckStatus,
        crate::routes::kb_rich::CreateProviderRequest,
        crate::routes::kb_rich::UpdateProviderRequest,
        crate::routes::kb_rich::ProviderMutationResponse,
        crate::routes::kb_rich::EmbedResolution,
        crate::routes::kb_rich::ResolveEmbedRequest,
        crate::routes::kb_rich::CreateEmbedRequest,
        crate::routes::kb_rich::EmbedMutationResponse,
        crate::routes::kb_rich::ExternalDocumentListQuery,
        crate::routes::kb_rich::CreateExternalDocumentRequest,
        crate::routes::kb_rich::UpdateExternalDocumentRequest,
        crate::routes::kb_rich::ExternalDocumentMutationResponse,
        crate::routes::kb_rich::LinkCheckResponse,
        // documents with immutable versions (the private build tracker D4)
        core_domain::entities::documents::Document,
        core_domain::entities::documents::DocumentVersion,
        crate::routes::documents::DocumentView,
        crate::routes::documents::DocumentMutationResponse,
        crate::routes::documents::CreateDocumentRequest,
        crate::routes::documents::UpdateDocumentRequest,
        crate::routes::documents::RestoreDocumentRequest,
        crate::routes::documents::DocumentListQuery,
        crate::routes::documents::ArchiveDocumentRequest,
        // docs-platform v1 (Wave 11 lane 7, 0053)
        core_domain::entities::DocumentLayout,
        core_domain::entities::LayoutField,
        core_domain::entities::DocumentLink,
        core_domain::entities::LinkKind,
        core_domain::entities::ResolvedLink,
        core_domain::entities::PasswordEntry,
        core_domain::entities::PasswordHistoryEntry,
        core_domain::entities::PasswordReveal,
        crate::routes::documents::LayoutMutationResponse,
        crate::routes::documents::CreateLayoutRequest,
        crate::routes::documents::UpdateLayoutRequest,
        crate::routes::documents::CreateLinkRequest,
        crate::routes::passwords::PasswordMutationResponse,
        // Native secrets vault entities (ADR 0006, 0078)
        core_domain::entities::SecretFolder,
        core_domain::entities::SecretFolderKind,
        core_domain::entities::SecretRecord,
        core_domain::entities::SecretRecordKind,
        core_domain::entities::SecretReveal,
        core_domain::entities::SecretRevealField,
        core_domain::entities::SecretCategoryGrant,
        // asset taxonomy on the docs-platform (Wave 11 lane 5, 0054)
        crate::routes::assets::AssetMutationResponse,
        crate::routes::assets::CreateAssetRequest,
        crate::routes::assets::UpdateAssetRequest,
        crate::routes::assets::AssetLifecycleInput,
        crate::routes::assets::CreateAssetLinkRequest,
        crate::routes::assets::VaultEntryView,
        crate::routes::assets::IntegrationLinkStatus,
        // configuration identity (ADR 0003, Wave 12 lane 3, 0061)
        crate::routes::config_items::ConfigItemView,
        crate::routes::config_items::ConfigItemMutationResponse,
        crate::routes::config_items::CurateFieldsRequest,
        crate::routes::config_items::AcceptObservedRequest,
        crate::routes::config_items::FeedUpsertRequest,
        crate::routes::config_items::FeedUpsertResponse,
        crate::routes::config_items::CandidateView,
        crate::routes::config_items::ListCandidatesQuery,
        crate::routes::config_items::BatchCandidateRequest,
        crate::routes::config_items::BatchCandidateOutcome,
        crate::routes::config_items::BatchCandidateResponse,
        crate::routes::config_items::WorkbenchSide,
        crate::routes::config_items::WorkbenchFieldRow,
        crate::routes::config_items::WorkbenchDecision,
        crate::routes::config_items::MergeWorkbenchView,
        crate::routes::entity_dedupe::EntityCandidateView,
        crate::routes::entity_dedupe::ListEntityCandidatesQuery,
        crate::routes::entity_dedupe::EntityWorkbenchSide,
        crate::routes::entity_dedupe::EntityWorkbenchFieldRow,
        crate::routes::entity_dedupe::EntityWorkbenchDecision,
        crate::routes::entity_dedupe::EntityWorkbenchView,
        crate::routes::entity_dedupe::ContactFeedUpsertRequest,
        crate::routes::entity_dedupe::ContactFeedUpsertResponse,
        crate::routes::entity_dedupe::OrgReconcileRequest,
        crate::routes::entity_dedupe::OrgReconcileResponse,
        crate::routes::entity_dedupe::EntityBatchRequest,
        crate::routes::entity_dedupe::EntityBatchOutcome,
        crate::routes::entity_dedupe::EntityBatchResponse,
        crate::routes::dedupe::DedupeWorkflowView,
        crate::routes::dedupe::DedupeWorkflowRequest,
        crate::routes::dedupe::DedupeRunRequest,
        crate::routes::dedupe::DedupeRunResponse,
        crate::routes::config_items::ListConfigItemsQuery,
        crate::routes::config_items::MergeRequest,
        crate::routes::config_items::CreateInterfaceRequest,
        crate::routes::config_items::UpsertPrecedenceRequest,
        crate::routes::config_items::UpdateSettingsRequest,
        crate::routes::config_items::CiSettingsView,
        core_domain::entities::ConfigSourceLink,
        core_domain::entities::CiInterface,
        core_domain::entities::CiMerge,
        core_domain::entities::CiMergeCandidate,
        core_domain::entities::CiFieldPrecedence,
        crate::routes::passwords::CreatePasswordRequest,
        crate::routes::secrets::CreateSecretFolderRequest,
        crate::routes::secrets::UpdateSecretFolderRequest,
        crate::routes::secrets::ForkSecretFolderRequest,
        crate::routes::secrets::CreateSecretRecordRequest,
        crate::routes::secrets::UpdateSecretRecordRequest,
        crate::routes::secrets::SecretFieldValue,
        crate::routes::secrets::SecretFieldValuePatch,
        crate::routes::secrets::SecretRecordMutationResponse,
        // A2 bulk ingestion wire shapes (Wave 16 lane 9)
        crate::routes::secrets::BulkSecretIngestRequest,
        crate::routes::secrets::BulkSecretRecord,
        crate::routes::secrets::BulkSecretIngestResponse,
        crate::routes::secrets::BulkRowResult,
        crate::routes::secrets::BulkRowOutcome,
        crate::routes::secrets::SetSecretGrantRequest,
        crate::routes::passwords::UpdatePasswordRequest,
        crate::routes::passwords::PasswordListQuery,
        // projects line (the private build tracker Phase 3)
        core_domain::entities::Project,
        core_domain::entities::ProjectPhase,
        core_domain::entities::ProjectTask,
        core_domain::entities::ProjectView,
        core_domain::entities::ProjectTemplate,
        core_domain::entities::ProjectStatus,
        core_domain::entities::BillingMethod,
        core_domain::entities::PhaseStatus,
        core_domain::entities::TaskStatus,
        core_domain::entities::ProjectPhaseBudget,
        core_domain::entities::PhaseBurn,
        core_domain::entities::PhaseBurnAlert,
        core_domain::entities::ProjectBillingRelease,
        core_domain::entities::ReleaseStatus,
        crate::routes::projects::CreateProjectRequest,
        crate::routes::projects::PatchProjectRequest,
        crate::routes::projects::ProjectListQuery,
        crate::routes::projects::ProjectMutationResponse,
        crate::routes::projects::PhaseMutationResponse,
        // dated Gantt + phase-budget/burn read model (Wave 34 claims
        // close-out, claim 6)
        crate::routes::projects::ProjectGanttView,
        crate::routes::projects::PhaseGanttView,
        crate::routes::projects::TaskMutationResponse,
        crate::routes::projects::DependencyListResponse,
        crate::routes::projects::CreatePhaseRequest,
        crate::routes::projects::PatchPhaseRequest,
        crate::routes::projects::CreateTaskRequest,
        crate::routes::projects::PatchTaskRequest,
        crate::routes::projects::TaskListQuery,
        crate::routes::projects::SetDependenciesRequest,
        crate::routes::projects::CreateViewRequest,
        crate::routes::projects::PatchViewRequest,
        crate::routes::projects::ViewListQuery,
        crate::routes::projects::ViewMutationResponse,
        crate::routes::projects::CreateTemplateRequest,
        crate::routes::projects::PatchTemplateRequest,
        crate::routes::projects::TemplateMutationResponse,
        crate::routes::projects::InstantiateTemplateRequest,
        crate::routes::projects::ProjectInstantiateResponse,
        // alert ingestor (the private build tracker Phase 3)
        crate::routes::alerts::AlertSeverity,
        crate::routes::alerts::AlertView,
        crate::routes::alerts::IncidentView,
        crate::routes::alerts::IngestResponse,
        crate::routes::alerts::IngestAlertRequest,
        crate::routes::alerts::AlertSourceView,
        crate::routes::alerts::AlertSourceMutationResponse,
        crate::routes::alerts::AlertSourceList,
        crate::routes::alerts::CreateAlertSourceRequest,
        crate::routes::alerts::PatchAlertSourceRequest,
        crate::routes::alerts::AlertListQuery,
        crate::routes::alerts::AlertListResponse,
        crate::routes::decision_suggestions::SuggestionAnswer,
        crate::routes::decision_suggestions::SuggestionSurface,
        crate::routes::decision_suggestions::DecisionSuggestionsResponse,
        // decision search rerank — similar tickets (Wave 23 lane 4)
        crate::routes::similar_tickets::SimilarTicketsQuery,
        crate::routes::similar_tickets::SimilarTicketCandidate,
        crate::routes::similar_tickets::SimilarTicketsResponse,
        // agent platform (the private build tracker Phase 3, IF8)
        crate::routes::agent_platform::CapabilityMode,
        crate::routes::agent_platform::ProposalClassification,
        crate::routes::agent_platform::ProposalStatus,
        crate::routes::agent_platform::CapabilityGrantView,
        crate::routes::agent_platform::CapabilityGrantList,
        crate::routes::agent_platform::PutCapabilityRequest,
        crate::routes::agent_platform::AgentSkillView,
        crate::routes::agent_platform::AgentSkillList,
        crate::routes::agent_platform::PublishSkillRequest,
        crate::routes::agent_platform::SkillListQuery,
        crate::routes::agent_platform::AgentProposalView,
        crate::routes::agent_platform::AgentProposalPage,
        crate::routes::agent_platform::ProposalListQuery,
        crate::routes::agent_platform::CreateProposalRequest,
        crate::routes::agent_platform::CreateProposalResponse,
        crate::routes::agent_platform::DecideProposalRequest,
        // RAG and media vector namespace (ADR 0020; Wave 45 lane 1, migration 0134)
        core_domain::rag::RagModality,
        core_domain::rag::RagChunkKey,
        core_domain::rag::RagChunkInput,
        core_domain::rag::RagQueryHit,
        core_domain::rag::RagDeletionReceipt,
        crate::routes::rag::RagIngestRequest,
        crate::routes::rag::RagIngestResponse,
        crate::routes::rag::RagQueryRequest,
        crate::routes::rag::RagQueryResponse,
        crate::routes::rag::RagDeleteSourceRequest,
        crate::routes::rag::RagDeleteSourceResponse,
        crate::routes::rag::RagDeletionReceiptList,
    ),
    ),
    tags(
        (name = "auth", description = "Registration, login, token lifecycle"),
        (name = "clients", description = "Client → site → contact → asset hierarchy"),
        (name = "boards", description = "Boards and semantic-category-bound statuses"),
        (name = "tickets", description = "Ticketing: lifecycle, notes, checklists"),
        (name = "timers", description = "Single-active-timer workflow + time entries"),
        (name = "notifications", description = "Notification center"),
        (name = "settings", description = "Typed settings registry: org + user scoped values"),
        (name = "certificates", description = "Transport certificate lifecycle visibility and control-plane actions"),
        (name = "payroll", description = "Payroll exports — approved-time export foundation: provider connections, worker and pay-code mappings, period preview, immutable export run ledger and authenticated artifact download. Marula exports approved time only; it does not run payroll or calculate taxes"),
        (name = "onboarding", description = "Wave 26 onboarding flows: org wizard + per-user first-run (skippable/disablable)"),
        (name = "audit", description = "Append-only audit log with filters + cursor pagination (admin)"),
        (name = "search", description = "Unified FTS search across tickets, comments and clients"),
        (name = "reports", description = "Operational reports + stored report definitions over the versioned read-model views"),
        (name = "audit", description = "Append-only audit log (admin)"),
        (name = "sla", description = "SLA calendars, policies, escalation ladders (admin)"),
        (name = "automations", description = "Event-triggered automation rules (admin)"),
        (name = "portal", description = "Client portal v1: login, own-client tickets, replies"),
        (name = "portal-admin", description = "Staff administration of portal users + board exposure"),
        (name = "integrations", description = "Signed webhooks OUT + scoped API keys (plugin runtime v1)"),
        (name = "billing", description = "Contracts (recurring / T&M / retainer / fixed-fee) + billing-rule previews + native invoicing v1: invoice runs, payments (PaymentProvider seam, none-mode), dunning states"),
        (name = "scheduling", description = "Appointments, availability, on-call, calendar views"),
        (name = "projects", description = "Projects: phases/tasks/dependencies/views/templates + milestone billing events"),
        (name = "attachments", description = "File attachments on tickets/comments (ObjectStore-backed)"),
        (name = "quarantine", description = "Quarantine admin: objects the malware scanner rejected, with the release override, its reason, and the delete path (org admin only)"),
        (name = "object_integrity", description = "Object-integrity findings: orphaned bytes the GC pass reclaimed and rows whose bytes are missing (org admin, read-only)"),
        // Wave 43 track 2 lane 12 (migration 0127)
        (name = "sign_offs", description = "Customer sign-off capture: witnessed signatures, their revocation trail, and consent wording"),
        (name = "kb", description = "Native knowledge base: categories, articles, client-facing flags"),
        (name = "documents", description = "Documents with immutable, append-only, diffable versions (restore-creates-new-version)"),
        (name = "alerts", description = "Alert ingestor: HMAC-signed webhook ingest, dedup/correlation, storm collapse into incident tickets"),
        (name = "dispatch-connector", description = "Dispatch connector v1: scoped machine surface — schedule reads + field-service status pushes (API-key dispatch:read / dispatch:write)"),
        (name = "agent-platform", description = "Agent platform v1: capability registry (deny-by-default, involvement dial), versioned agent skills, IF8 proposal pipeline (approval by default)"),
        (name = "migration", description = "Migration connector (third-party tools): bulk push riding the import engine with checkpoint cursors, cursor-paged read-model pull; API-key scoped (migration:read/write), per-key rate limited"),
        (name = "purchasing", description = "Vendors, purchase orders with typed receipt states, receipts posting into the stock ledger, reseller deeplinks, and the bill → project cost rollup hook (Wave 32 lane 2)"),
        (name = "ewaste", description = "E-waste custody: client intakes, the append-only custody ledger, dispositions with their certificates, and the weight balance"),
        (name = "acquisition-costs", description = "Acquisition cost layers: freight, duty, brokerage, insurance and handling split over a receipt's lines, FX locked per document, a receipt's valuation, and the reporting-class rollup. Append-only; a correction is a reversal layer"),
        (name = "rag", description = "RAG and multimodal vector namespace (ADR 0020): 768-dim passage and media chunk ingest, hybrid BM25 + exact-KNN RRF retrieval, and provable deletion receipts"),
    )
)]
pub struct ApiDoc;

/// Rewrites documented path keys onto the canonical `/api/v1` namespace.
///
/// Keys starting with `/api/` (the unversioned literals carried by the
/// `#[utoipa::path]` annotations) become their `/api/v1` twins; keys
/// already versioned (`/api/v…`) pass through untouched so future handler
/// generations cannot be silently double-prefixed. Non-`/api` keys — the
/// top-level `/openapi.json`, `/docs`, and internal machine surfaces
/// outside the API namespace if any were ever listed — are ignored.
///
/// The key COUNT is preserved exactly: this is a rename, not a filter, so
/// a drift between documented operations and either mount cannot hide in
/// an off-by-one.
fn canonicalize_paths(spec: &mut serde_json::Value) {
    let Some(paths) = spec.get_mut("paths").and_then(|p| p.as_object_mut()) else {
        return;
    };
    let renamed: Vec<String> = paths
        .keys()
        .filter(|k| k.starts_with("/api/") && !k.starts_with("/api/v1/"))
        .cloned()
        .collect();
    for old in renamed {
        let new = format!("/api/v1{}", &old["/api".len()..]);
        let entry = paths.remove(&old).expect("key observed above");
        paths.insert(new, entry);
    }
}

/// Publishes the machine-credential vocabulary in the generated document.
///
/// Three additions, all derived from [`crate::api_scopes`]:
///
/// 1. `components.securitySchemes` defines the two schemes every operation
///    already referenced. Without it the document was not valid OpenAPI 3.1
///    and tools silently fell back to "unnamed bearer".
/// 2. `x-scope-catalog` lists every scope an org may mint, what it grants,
///    and where it comes from. OpenAPI 3.1 has no scope field on an
///    `apiKey` scheme, so the vocabulary lives in this extension instead of
///    being misdescribed as an OAuth2 flow.
/// 3. `x-api-key-scopes` on an operation names the scopes that grant what
///    it requires. An operation without it is not reachable by any mintable
///    scope — a key may authenticate there and will be refused.
///
/// The extension form is deliberate: the credential is an `x-api-key`
/// header, not a token exchange, and generated clients should keep sending
/// it that way.
fn apply_machine_surface(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    let catalog: Vec<Value> = crate::api_scopes::SCOPES
        .iter()
        .map(|scope| {
            json!({
                "name": scope.name,
                "description": scope.description,
                "grants": scope.grants.iter().map(|p| p.key()).collect::<Vec<_>>(),
            })
        })
        .collect();

    spec["components"]["securitySchemes"] = json!({
        "bearer": {
            "type": "http",
            "scheme": "bearer",
            "bearerFormat": "JWT",
            "description": "Interactive session token. Authorization follows the \
                            caller's role and permissions; this scheme carries no scopes.",
        },
        "api_key": {
            "type": "apiKey",
            "in": "header",
            "name": "x-api-key",
            "description": "Scoped machine key. Its scopes are listed in the \
                            top-level `x-scope-catalog`; an operation authorizes a key \
                            only when it carries `x-api-key-scopes`, and any one of those \
                            scopes is enough. Read and write are separate scopes: a write \
                            key does not imply its read half.",
        },
    });

    spec["x-scope-catalog"] = json!({
        "version": 1,
        "note": "Every scope an organization can write onto an API key, and the \
                 permissions it grants. An operation's `x-api-key-scopes` names the \
                 scopes that satisfy it; an operation without that extension is not \
                 reachable by any scope in this catalog. Holding a scope is not \
                 sufficient on its own: the handler's own permission and record-level \
                 gates still run.",
        "scopes": catalog,
    });

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };
    for (path, item) in paths.iter_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(scopes) = crate::api_scopes::scopes_for(path, method) else {
                continue;
            };
            if let Some(operation) = operation.as_object_mut() {
                operation.insert(
                    "x-api-key-scopes".into(),
                    Value::Array(scopes.iter().map(|s| json!(s)).collect()),
                );
            }
        }
    }
}

/// Documents the one status every secured operation can return.
///
/// A session token can be missing, expired or revoked on any operation that
/// declares a `security` requirement, and the API answers 401 with the
/// standard error envelope when it is. The generator records only a 401 a
/// handler spelled out by hand, so the first contract sweep found 994 of 1023
/// secured operations publishing a document that left a reachable status
/// undocumented (`ST103`). A document that hides a status every caller can hit
/// cannot describe the contract.
///
/// The response is one shared component so generated clients handle a single
/// name, and an operation that already documents its own 401 keeps the
/// specific description it wrote — those are the signature and exchange routes,
/// where 401 means something narrower than "no session".
fn document_auth_responses(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };

    let mut documented = 0usize;
    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(operation) = operation.as_object_mut() else {
                continue;
            };
            let secured = operation
                .get("security")
                .and_then(Value::as_array)
                .is_some_and(|schemes| !schemes.is_empty());
            if !secured {
                continue;
            }
            let Some(responses) = operation
                .get_mut("responses")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            responses
                .entry("401")
                .or_insert_with(|| json!({ "$ref": "#/components/responses/Unauthorized" }));
            documented += 1;
        }
    }

    if documented == 0 {
        return;
    }

    let Some(components) = spec.get_mut("components").and_then(Value::as_object_mut) else {
        return;
    };
    let responses = components.entry("responses").or_insert_with(|| json!({}));
    if let Some(responses) = responses.as_object_mut() {
        responses.insert(
            "Unauthorized".into(),
            json!({
                "description": "The request carried no credentials, or credentials that \
                                could not be verified. `error.reason` says which, and \
                                `error.code` repeats this status.",
            }),
        );
    }
}

/// JSON-declared operations whose handler reads the body itself.
///
/// A webhook signature covers the exact bytes, so these routes take `Bytes`
/// and verify the payload before parsing it. No `Json` extractor runs, so the
/// 415 inference would describe a rejection that cannot happen.
const RAW_JSON_BODY_OPERATIONS: [&str; 2] = ["alerts_ingest", "stripe_webhook_receive"];

/// Documents the status a JSON-body operation returns for a body that is not
/// JSON.
///
/// The `Json` extractor rejects a mismatched `Content-Type` with 415 before
/// the handler runs, on every operation that declares a JSON request body.
/// Utoipa never infers that from the body declaration, so the widened sweep
/// found reachable operations publishing a document without it. The status is
/// a property of the extractor, not of the handler, which is why one shared
/// component describes them.
///
/// Raw-body operations (an uploaded file, a zip, a webhook's text) are
/// deliberately excluded: their extractor reads bytes and does not refuse a
/// media type, so the shared description would be false there.
fn document_media_type_rejection(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };

    let mut documented = 0usize;
    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(operation) = operation.as_object_mut() else {
                continue;
            };
            let raw_body = operation
                .get("operationId")
                .and_then(Value::as_str)
                .is_some_and(|id| RAW_JSON_BODY_OPERATIONS.contains(&id));
            if !has_request_body(operation) || !declares_json_body(operation) || raw_body {
                continue;
            }
            let Some(responses) = operation
                .get_mut("responses")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            responses.entry("415").or_insert_with(
                || json!({ "$ref": "#/components/responses/UnsupportedMediaType" }),
            );
            documented += 1;
        }
    }

    if documented == 0 {
        return;
    }

    let Some(components) = spec.get_mut("components").and_then(Value::as_object_mut) else {
        return;
    };
    let responses = components.entry("responses").or_insert_with(|| json!({}));
    if let Some(responses) = responses.as_object_mut() {
        responses.insert(
            "UnsupportedMediaType".into(),
            json!({
                "description": "The request body was not JSON, so it was rejected before \
                                the handler ran. `error.reason` is `validation_failed` and \
                                `error.code` repeats this status.",
            }),
        );
    }
}

/// Makes every URL parameter describe what a URL can carry.
///
/// The generator marks an `Option<T>` field nullable, which is true of a JSON
/// body and false of a query or path parameter: a URL parameter is either
/// absent or a string, never `null`, or a generator that reads the schema
/// sends the literal text `null` and the server rejects it. The same artifact
/// let every string filter carry an empty value, which several handlers refuse.
/// The sweep read each of those as a schema-valid request the API rejected.
///
/// `null` leaves the type, the `oneOf`/`anyOf` branches, and the `nullable`
/// flag; a branch that becomes a single member collapses to that member.
///
/// One thing this pass deliberately does not do is bound an integer
/// parameter. The declared type is the whole contract for an out-of-range
/// number: the extractor refuses it with 400, which every operation that takes
/// a typed parameter now documents. Emitting `i64::MAX` instead would be
/// exact in Rust and rounded by the Node step that minifies the committed pins,
/// so the pin and the served document could never agree.
fn normalize_url_parameters(spec: &mut serde_json::Value) {
    use serde_json::{Map, Value};

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };

    fn strip_null(schema: &mut Map<String, Value>) {
        if let Some(Value::Array(types)) = schema.get_mut("type") {
            types.retain(|t| t.as_str() != Some("null"));
            if types.len() == 1 {
                if let Some(only) = types.first().cloned() {
                    schema.insert("type".into(), only);
                }
            } else if types.is_empty() {
                schema.remove("type");
            }
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(Value::Array(branches)) = schema.get_mut(key) {
                branches.retain(|b| b.get("type").and_then(Value::as_str) != Some("null"));
                if branches.len() == 1 {
                    if let Some(only) = branches.first().and_then(Value::as_object).cloned() {
                        *schema = only;
                        // The collapsed member may itself carry a nullable type.
                        strip_null(schema);
                        return;
                    }
                }
            }
        }
        schema.remove("nullable");
    }

    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(operation) = operation.as_object_mut() else {
                continue;
            };
            let Some(parameters) = operation
                .get_mut("parameters")
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for parameter in parameters.iter_mut() {
                let Some(parameter) = parameter.as_object_mut() else {
                    continue;
                };
                let location = parameter.get("in").and_then(Value::as_str);
                if !matches!(location, Some("query") | Some("path") | Some("header")) {
                    continue;
                }
                let Some(schema) = parameter.get_mut("schema").and_then(Value::as_object_mut)
                else {
                    continue;
                };
                strip_null(schema);
            }
        }
    }
}

/// Describes a body the handler can leave out as OPTIONAL, not nullable.
///
/// `Option<Json<T>>` is served by axum's `OptionalFromRequest` implementation:
/// a request with no body (no `Content-Type`) reaches the handler as `None`,
/// while a body that IS present has to deserialize into `T`. A literal `null`
/// does not, so the extractor refuses the request before the handler runs.
/// Utoipa spells the optional body as `required: false` plus
/// `oneOf [{$ref T}, {type: "null"}]`, which publishes a value the server
/// rejects — a generated client that honours the document sends `null` where
/// the API wants an omitted body.
///
/// The rewrite collapses that `null` branch on an OPTIONAL body only. A
/// required body keeps its shape: there the handler asked for the body, and a
/// `null` branch is a value it opted into. Every JSON media type of the body
/// is handled, and only a two-branch `oneOf` with exactly one `null` member
/// collapses; a real union stays untouched.
fn normalize_optional_request_bodies(spec: &mut serde_json::Value) {
    use serde_json::Value;

    fn optional_payload(schema: &Value) -> Option<Value> {
        let branches = schema.get("oneOf").and_then(Value::as_array)?;
        if branches.len() != 2 {
            return None;
        }
        let mut nullable = 0usize;
        let mut payload = None;
        for branch in branches {
            if branch.get("type").and_then(Value::as_str) == Some("null") {
                nullable += 1;
            } else {
                payload = Some(branch.clone());
            }
        }
        if nullable != 1 {
            return None;
        }
        payload
    }

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };

    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(operation) = operation.as_object_mut() else {
                continue;
            };
            let Some(body) = operation
                .get_mut("requestBody")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            // `required` absent and `required: false` both mean optional.
            if body.get("required").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(content) = body.get_mut("content").and_then(Value::as_object_mut) else {
                continue;
            };
            for (media_type, media) in content.iter_mut() {
                let base = media_type.split(';').next().unwrap_or(media_type).trim();
                if base != "application/json" && !base.ends_with("+json") {
                    continue;
                }
                let Some(schema) = media.get_mut("schema") else {
                    continue;
                };
                if let Some(payload) = optional_payload(schema) {
                    *schema = payload;
                }
            }
        }
    }
}

/// Spells a nullable request-body type as branches, so a format survives.
///
/// `type: ["string", "null"]` is valid JSON Schema and every generator reads
/// it differently: some invent any string and ignore `format: uuid`, so a
/// UUID field receives `""` and the handler answers 422 before it reads the
/// body. Splitting the same schema into `oneOf` branches keeps `format`,
/// `pattern` and the numeric bounds on the typed branch, where generators
/// honour them, and leaves explicit `null` reachable — a body may send it
/// where a URL may not.
///
/// The rewrite is limited to schemas a request body can reach, followed
/// through `$ref` into `components.schemas`. A response schema is read by a
/// client, not generated from, and rewriting it would change the published
/// shape for no benefit; one contract test pins that shape.
///
/// The rewrite only touches a schema that carries a constraint worth keeping;
/// a plain nullable string stays as it is.
fn normalize_nullable_schemas(spec: &mut serde_json::Value) {
    use serde_json::{Map, Value};
    use std::collections::BTreeSet;

    const CONSTRAINTS: [&str; 7] = [
        "format",
        "pattern",
        "minLength",
        "maxLength",
        "minimum",
        "maximum",
        "enum",
    ];

    fn visit(value: &mut Value) {
        match value {
            Value::Object(map) => {
                let nullable_multi =
                    map.get("type")
                        .and_then(Value::as_array)
                        .is_some_and(|types| {
                            types.len() > 1 && types.iter().any(|t| t.as_str() == Some("null"))
                        });
                if nullable_multi && CONSTRAINTS.iter().any(|k| map.contains_key(*k)) {
                    let types = map
                        .get("type")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let constraints: Vec<(String, Value)> = CONSTRAINTS
                        .iter()
                        .filter_map(|k| map.get(*k).map(|v| ((*k).to_string(), v.clone())))
                        .collect();
                    let mut branches = Vec::new();
                    for ty in types.iter().filter(|t| t.as_str() != Some("null")) {
                        let mut branch = Map::new();
                        branch.insert("type".into(), ty.clone());
                        for (k, v) in &constraints {
                            branch.insert(k.clone(), v.clone());
                        }
                        branches.push(Value::Object(branch));
                    }
                    branches.push(serde_json::json!({ "type": "null" }));
                    for k in CONSTRAINTS {
                        map.remove(k);
                    }
                    map.remove("type");
                    map.insert("oneOf".into(), Value::Array(branches));
                }
                for child in map.values_mut() {
                    visit(child);
                }
            }
            Value::Array(items) => {
                for item in items.iter_mut() {
                    visit(item);
                }
            }
            _ => {}
        }
    }

    fn collect_refs(value: &Value, into: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                if let Some(Value::String(reference)) = map.get("$ref") {
                    if let Some(name) = reference.strip_prefix("#/components/schemas/") {
                        into.insert(name.to_string());
                    }
                }
                for child in map.values() {
                    collect_refs(child, into);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_refs(item, into);
                }
            }
            _ => {}
        }
    }

    fn is_operation(method: &str) -> bool {
        matches!(
            method,
            "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
        )
    }

    let mut reachable = BTreeSet::new();
    if let Some(paths) = spec.get("paths").and_then(Value::as_object) {
        for item in paths.values() {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if !is_operation(method) {
                    continue;
                }
                if let Some(body) = operation.get("requestBody") {
                    collect_refs(body, &mut reachable);
                }
            }
        }
    }

    // A DTO may reference another schema; follow the edges so both are spelled
    // the same way.
    let mut queue: Vec<String> = reachable.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        let Some(component) = spec
            .get("components")
            .and_then(|c| c.get("schemas"))
            .and_then(|s| s.get(&name))
        else {
            continue;
        };
        let mut found = BTreeSet::new();
        collect_refs(component, &mut found);
        for nested in found {
            if reachable.insert(nested.clone()) {
                queue.push(nested);
            }
        }
    }

    if let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) {
        for item in paths.values_mut() {
            let Some(operations) = item.as_object_mut() else {
                continue;
            };
            for (method, operation) in operations.iter_mut() {
                if !is_operation(method) {
                    continue;
                }
                if let Some(body) = operation.get_mut("requestBody") {
                    visit(body);
                }
            }
        }
    }

    if let Some(schemas) = spec
        .get_mut("components")
        .and_then(|c| c.get_mut("schemas"))
        .and_then(Value::as_object_mut)
    {
        for name in &reachable {
            if let Some(schema) = schemas.get_mut(name) {
                visit(schema);
            }
        }
    }
}

/// States the request-field rules the derive cannot express.
///
/// A free-form JSON object (`Value`) has no field-level `minProperties` in
/// the derive; a map field has no `propertyNames`; an integer field has no
/// `enum`; and an array's items cannot carry their own constraints. The same
/// is true of a scalar whose DTO keeps the plain wire type: a `String` the
/// handler trims and refuses when blank, an `i64` it bounds, a value it
/// requires to be one of a fixed set. Each rule below is one the handler
/// enforces with a 422, applied to the named component the same way a
/// hand-written body would state it.
const NON_WS: &str =
    "[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]";

/// Object fields the handler refuses when empty.
const NON_EMPTY_OBJECT_FIELDS: [(&str, &str); 3] = [
    ("ConnectorInstallRequest", "config"),
    ("CreateImportTemplateRequest", "mapping"),
    ("ImportTemplateUpdateRequest", "mapping"),
];

/// String-map fields whose sources must be non-blank. The value vocabulary
/// (`mapping` targets) depends on `entity_kind`, which one flat schema
/// cannot state.
const NON_BLANK_MAP_FIELDS: [(&str, &str); 2] = [
    ("CreateImportTemplateRequest", "mapping"),
    ("ImportTemplateUpdateRequest", "mapping"),
];

/// Integer fields the handler accepts only from a closed set.
const INTEGER_ENUM_FIELDS: [(&str, &str, [i64; 3]); 2] = [
    ("CreateLabelTemplateRequest", "dpi", [203, 300, 600]),
    ("PreviewLabelRequest", "dpi", [203, 300, 600]),
];

/// Array fields whose items the handler trims before requiring them.
const NON_BLANK_ITEM_FIELDS: [(&str, &str); 1] = [("CreateProviderRequest", "host_patterns")];

/// Array fields whose handler requires at least one item.
const MIN_ITEM_FIELDS: [(&str, &str, usize); 1] = [("ReportSpec", "measures", 1)];

/// Integer fields whose handler refuses the zero value.
const NON_ZERO_INTEGER_FIELDS: [(&str, &str); 1] = [("AdjustRequest", "qty_milli")];

/// The published shape of "trimmed content is not empty": optional padding, one
/// non-space, an optional middle that ends in a non-space, optional padding.
/// `minLength: 1` alone would admit `" "`, and the bare class alone would not
/// bound where the content sits.
const NON_BLANK_PATTERN: &str = concat!(
    "^[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*",
    "[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]",
    "(?:[\\s\\S]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000])?",
    "[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*$",
);

/// String fields the handler trims and then refuses when nothing is left.
///
/// The published shape is [`NON_BLANK_PATTERN`]: `minLength: 1` alone would
/// admit `" "`, and the bare [`NON_WS`] class would not say the content has to
/// sit inside the value. It applies to the string branch of a nullable field,
/// so `null` stays legal where the handler accepts it.
const NON_BLANK_STRING_FIELDS: [(&str, &str); 24] = [
    ("CreateWorkflowDocumentRequest", "name"),
    ("CreateWorkflowDocumentRequest", "trigger_event"),
    ("UpdateWorkflowDocumentRequest", "name"),
    ("UpdateWorkflowDocumentRequest", "trigger_event"),
    ("UpsertPrecedenceRequest", "field_key"),
    ("UpsertPrecedenceRequest", "source_system"),
    ("PutPodSettingsRequest", "role_key"),
    ("SetClassAccountRequest", "reporting_class"),
    ("SetClassAccountRequest", "account_code"),
    ("SetClassAccountRequest", "account_name"),
    ("UpsertTaxMappingRequest", "marula_tax_code"),
    ("UpsertTaxMappingRequest", "vendor_tax_code"),
    ("AuthorWorkflowRequest", "surface_key"),
    ("AuthorWorkflowRequest", "prompt"),
    ("PutAiCatalogRequest", "provider"),
    ("PutAiCatalogRequest", "model"),
    ("PutAiCredentialRequest", "secret"),
    ("PutAiPickRequest", "provider"),
    ("PutAiPickRequest", "model"),
    ("PutByokSecretRequest", "api_key"),
    ("PutRatingRequest", "source_url"),
    ("CreateVendorRequest", "name"),
    ("PutAiGrantRequest", "surface_key"),
    ("PutAiPluginSurfaceRequest", "key"),
];

/// String fields whose value must match a shape, and the shape.
///
/// Each pattern is the handler's predicate written in the ECMA-262 dialect
/// JSON Schema uses, spelled with [`WS_PATTERN`] where it allows padding.
const PATTERN_STRING_FIELDS: [(&str, &str, &str); 11] = [
    // `core_domain::egress::screen_fetch`: an absolute http(s) URL, no
    // surrounding whitespace, at most `MAX_URL_BYTES`.
    (
        "CreateWebhookRequest",
        "url",
        "^[Hh][Tt][Tt][Pp][Ss]?://[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]+$",
    ),
    (
        "UpdateWebhookRequest",
        "url",
        "^[Hh][Tt][Tt][Pp][Ss]?://[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]+$",
    ),
    // `QuietHours::parse`: two digits, a colon, two digits, in 24-hour form.
    (
        "UpdatePreferenceRequest",
        "quiet_from",
        "^([01][0-9]|2[0-3]):[0-5][0-9]$",
    ),
    (
        "UpdatePreferenceRequest",
        "quiet_until",
        "^([01][0-9]|2[0-3]):[0-5][0-9]$",
    ),
    (
        "UpdateOrgDefaultRequest",
        "quiet_from",
        "^([01][0-9]|2[0-3]):[0-5][0-9]$",
    ),
    (
        "UpdateOrgDefaultRequest",
        "quiet_until",
        "^([01][0-9]|2[0-3]):[0-5][0-9]$",
    ),
    // `require_mailbox`: after trimming, one `@` and no whitespace at all.
    (
        "PutInboundSettingsRequest",
        "catchall_address",
        "^[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*@[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*$",
    ),
    // The same shape, and an empty string is legal: the outbound editor
    // stores "" to mean "send no such header".
    (
        "PutOutboundSettingsRequest",
        "from_address",
        "^(?:[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*|[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*@[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*)$",
    ),
    (
        "PutOutboundSettingsRequest",
        "reply_to",
        "^(?:[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*|[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*@[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*)$",
    ),
    // `PluginRating::validate`: the release identity is a sha256 hex digest.
    (
        "PutRatingRequest",
        "artifact_digest",
        "^[0-9a-fA-F]{64}$",
    ),
    // `Vendor::validate` → `validate_currency`: exactly three letters.
    ("CreateVendorRequest", "default_currency", "^[A-Za-z]{3}$"),
];

/// String fields whose value comes from a fixed vocabulary, and the vocabulary.
const STRING_ENUM_FIELDS: [(&str, &str, &[&str]); 14] = [
    (
        "DedupeWorkflowRequest",
        "mode",
        &["report_only", "auto_merge"],
    ),
    (
        "PutTransportCredentialsRequest",
        "transport",
        &["postmark", "smtp", "ses"],
    ),
    (
        "PutAiCredentialRequest",
        "kind",
        &["api_key", "oauth_token", "subscription_account"],
    ),
    (
        "PutDecisionFeaturesRequest",
        "mode",
        &["off", "shadow", "live"],
    ),
    (
        "CreateWorkflowDocumentRequest",
        "subject_kind",
        &["ticket", "board"],
    ),
    (
        "UpdateWorkflowDocumentRequest",
        "subject_kind",
        &["ticket", "board"],
    ),
    // Migration 0209 pins both pod documents to one surface.
    ("PutPodSettingsRequest", "surface", &["project_task"]),
    ("PutPodPrefsRequest", "surface", &["project_task"]),
    // `validate_grantee_kind`: a grant names a role or a user, never both.
    ("PutAiGrantRequest", "grantee_kind", &["role", "user"]),
    ("PutAiCapRequest", "scope", &["org", "user"]),
    // `VALID_PERIODS`: the windows a token cap can be measured over.
    (
        "PutAiCapRequest",
        "period",
        &["week", "month", "quarter", "year"],
    ),
    // `put_decision_config`: shadow records only, live decides.
    ("PutDecisionConfigRequest", "mode", &["shadow", "live"]),
    // `create_rule`: what a day-pack rule can be scoped to, and what a
    // matching rule adds.
    (
        "CreateDayPackRuleRequest",
        "scope_kind",
        &["ticket_type", "ticket_category", "board"],
    ),
    ("CreateDayPackRuleRequest", "target_kind", &["item", "kit"]),
];

/// Integer fields with an inclusive range the handler enforces.
const RANGE_INTEGER_FIELDS: [(&str, &str, i64, i64); 2] = [
    // `put_catalog`: cost_weight is a 1..=5 opinion weight.
    ("PutAiCatalogRequest", "cost_weight", 1, 5),
    // `PluginRating::validate`: one star to five.
    ("PutRatingRequest", "rating", 1, 5),
];

/// String fields whose handler counts characters on the value it stores.
///
/// Only a field the handler does **not** trim belongs here. A cap on the raw
/// input of a trimmed field is not a necessary bound: padding plus content
/// that fits the handler's own limit is longer than that limit, so the cap
/// would refuse a value the handler accepts. Those fields publish the trim
/// shape instead, and their byte rule as a `byte_length` precondition.
const MAX_CHARS_FIELDS: [(&str, &str, usize); 2] = [
    ("CreateVendorRequest", "notes", 2000),
    ("PutRatingRequest", "comment", 2000),
];

/// Integer fields with an inclusive lower bound and no upper one the handler
/// enforces.
const MIN_INTEGER_FIELDS: [(&str, &str, i64); 3] = [
    // `put_cap`: a token cap of zero or less is not a cap.
    ("PutAiCapRequest", "soft_token_limit", 1),
    ("PutAiCapRequest", "hard_token_limit", 1),
    // `create_rule`: a quantity of zero would add nothing.
    ("CreateDayPackRuleRequest", "qty_milli", 1),
];

/// Request fields whose value is stored as a platform setting.
///
/// The declaration is the rule: an enumeration's options, an integer's
/// bounds, a text field's length cap. Mirroring the declaration rather than
/// restating it means the editor surface and the contract cannot disagree.
const SETTING_FIELDS: [(&str, &str, &str); 16] = [
    (
        "PutOutboundSettingsRequest",
        "transport",
        core_domain::settings::EMAIL_TRANSPORT,
    ),
    (
        "PutOutboundSettingsRequest",
        "from_address",
        core_domain::settings::EMAIL_FROM_ADDRESS,
    ),
    (
        "PutOutboundSettingsRequest",
        "from_name",
        core_domain::settings::EMAIL_FROM_NAME,
    ),
    (
        "PutOutboundSettingsRequest",
        "reply_to",
        core_domain::settings::EMAIL_REPLY_TO,
    ),
    (
        "PutOutboundSettingsRequest",
        "signature",
        core_domain::settings::EMAIL_SIGNATURE,
    ),
    (
        "PutOutboundSettingsRequest",
        "org_greeting",
        core_domain::settings::EMAIL_ORG_GREETING,
    ),
    (
        "PutOutboundSettingsRequest",
        "brand_name",
        core_domain::settings::EMAIL_BRAND_NAME,
    ),
    (
        "PutOutboundSettingsRequest",
        "logo_url",
        core_domain::settings::EMAIL_LOGO_URL,
    ),
    (
        "PutOutboundSettingsRequest",
        "smtp_host",
        core_domain::settings::EMAIL_SMTP_HOST,
    ),
    (
        "PutOutboundSettingsRequest",
        "smtp_port",
        core_domain::settings::EMAIL_SMTP_PORT,
    ),
    (
        "PutOutboundSettingsRequest",
        "smtp_username",
        core_domain::settings::EMAIL_SMTP_USERNAME,
    ),
    (
        "PutOutboundSettingsRequest",
        "postmark_base_url",
        core_domain::settings::EMAIL_POSTMARK_BASE_URL,
    ),
    (
        "PutOutboundSettingsRequest",
        "ses_region",
        core_domain::settings::EMAIL_SES_REGION,
    ),
    (
        "PutOutboundSettingsRequest",
        "ses_endpoint",
        core_domain::settings::EMAIL_SES_ENDPOINT,
    ),
    (
        "PutOutboundSettingsRequest",
        "digest_policy",
        core_domain::settings::EMAIL_DIGEST_POLICY,
    ),
    (
        "PutOutboundSettingsRequest",
        "signature_policy",
        core_domain::settings::EMAIL_SIGNATURE_POLICY,
    ),
];

/// The JSON pointer from a schema to the property named `name`. The derived
/// schema may nest it beside a flattened sibling (`allOf`) or inside a
/// nullable branch (`oneOf`); follow both.
fn schema_property_pointer(value: &serde_json::Value, name: &str) -> Option<String> {
    use serde_json::Value;

    let has_it = value
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.contains_key(name));
    if has_it {
        return Some(format!("/properties/{name}"));
    }
    for key in ["allOf", "oneOf", "anyOf"] {
        if let Some(branches) = value.get(key).and_then(Value::as_array) {
            for (index, branch) in branches.iter().enumerate() {
                if let Some(inner) = schema_property_pointer(branch, name) {
                    return Some(format!("/{key}/{index}{inner}"));
                }
            }
        }
    }
    None
}

/// The pointer from a property to its branch of `schema_type`; empty when the
/// property itself carries that type.
fn schema_branch_pointer(value: &serde_json::Value, schema_type: &str) -> Option<String> {
    use serde_json::Value;

    let is_type = value.get("type").is_some_and(|kind| match kind {
        Value::String(kind) => kind == schema_type,
        Value::Array(kinds) => kinds.iter().any(|kind| kind.as_str() == Some(schema_type)),
        _ => false,
    });
    if is_type {
        return Some(String::new());
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(branches) = value.get(key).and_then(Value::as_array) {
            for (index, branch) in branches.iter().enumerate() {
                if branch.get("type").and_then(Value::as_str) == Some(schema_type) {
                    return Some(format!("/{key}/{index}"));
                }
            }
        }
    }
    None
}

/// The full pointer to the named property's `schema_type` branch, or `None`
/// when either the component or the branch is absent.
fn schema_property_target(
    value: &serde_json::Value,
    schema: &str,
    property: &str,
    schema_type: &str,
) -> Option<String> {
    let base = format!("/components/schemas/{schema}");
    let component = value.pointer(&base)?;
    let property_path = schema_property_pointer(component, property)?;
    let branch_path = schema_branch_pointer(component.pointer(&property_path)?, schema_type)?;
    Some(format!("{base}{property_path}{branch_path}"))
}

fn refine_request_fields(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    let target = schema_property_target;

    for (schema, property) in NON_EMPTY_OBJECT_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "object") {
            if let Some(object) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                object.entry("minProperties").or_insert(Value::from(1));
            }
        }
    }

    for (schema, property) in NON_BLANK_MAP_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "object") {
            if let Some(object) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                object.insert("minProperties".into(), Value::from(1));
                object.insert(
                    "propertyNames".into(),
                    json!({ "minLength": 1, "pattern": NON_WS }),
                );
            }
        }
    }

    for (schema, property, values) in INTEGER_ENUM_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "integer") {
            if let Some(integer) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                integer.insert("enum".into(), json!(values));
            }
        }
    }

    for (schema, property) in NON_BLANK_ITEM_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "array") {
            if let Some(array) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                // The handler refuses only a list whose items are ALL blank;
                // `contains` states exactly that and leaves a mixed list valid.
                array.insert(
                    "contains".into(),
                    json!({ "type": "string", "pattern": NON_WS }),
                );
            }
        }
    }

    // The import payload's row encoding is chosen by `format`; each branch
    // requires the field that format reads and leaves the other optional.
    if let Some(rows) = spec
        .pointer_mut("/components/schemas/RowsPayload")
        .and_then(Value::as_object_mut)
    {
        if let Some(required) = rows.get_mut("required").and_then(Value::as_array_mut) {
            required
                .retain(|name| name.as_str() != Some("json_rows") && name.as_str() != Some("csv"));
        }
        rows.insert(
            "oneOf".into(),
            json!([
                {
                    "properties": { "format": { "const": "json" } },
                    "required": ["format", "json_rows"]
                },
                {
                    "properties": { "format": { "const": "csv" } },
                    "required": ["format", "csv"]
                }
            ]),
        );
        // `parse_json_chunk` reads scalar cells and refuses nested values.
        // The rule belongs to the JSON branch only: with `format=csv` the
        // handler ignores `json_rows`, so a stray one may be any shape,
        // down to a bare scalar. The base property therefore states no
        // shape, and the JSON branch is where the row rule is enforced.
        if let Some(base_rows) = rows
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .and_then(|properties| properties.get_mut("json_rows"))
            .and_then(Value::as_object_mut)
        {
            base_rows.remove("type");
            base_rows.remove("items");
        }
        if let Some(json_branch) = rows
            .get_mut("oneOf")
            .and_then(Value::as_array_mut)
            .and_then(|branches| branches.first_mut())
            .and_then(Value::as_object_mut)
            .and_then(|branch| branch.get_mut("properties"))
            .and_then(Value::as_object_mut)
        {
            json_branch.insert(
                "json_rows".into(),
                json!({
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": {
                            "type": ["string", "number", "boolean", "null"]
                        }
                    }
                }),
            );
        }
    }

    for (schema, property, min_items) in MIN_ITEM_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "array") {
            if let Some(array) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                array.insert("minItems".into(), Value::from(min_items));
            }
        }
    }

    // A label line prints once: the handler refuses a repeated field token.
    for component in ["CreateLabelTemplateRequest", "PreviewLabelRequest"] {
        let base = format!("/components/schemas/{component}");
        let Some(inner) = spec
            .pointer(&base)
            .and_then(|schema| schema_property_pointer(schema, "fields"))
        else {
            continue;
        };
        if let Some(fields) = spec
            .pointer_mut(&format!("{base}{inner}"))
            .and_then(Value::as_object_mut)
        {
            fields.insert("uniqueItems".into(), Value::from(true));
        }
    }

    for (schema, property) in NON_ZERO_INTEGER_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "integer") {
            if let Some(integer) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                integer.insert("not".into(), json!({ "const": 0 }));
            }
        }
    }

    for (schema, property) in NON_BLANK_STRING_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "string") {
            if let Some(text) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                text.entry("minLength").or_insert(Value::from(1));
                text.entry("pattern")
                    .or_insert_with(|| Value::from(NON_BLANK_PATTERN));
            }
        }
    }

    for (schema, property, pattern) in PATTERN_STRING_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "string") {
            if let Some(text) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                text.insert("pattern".into(), Value::from(pattern));
            }
        }
    }

    for (schema, property, values) in STRING_ENUM_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "string") {
            if let Some(text) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                text.insert("enum".into(), json!(values));
            }
        }
    }

    for (schema, property, min, max) in RANGE_INTEGER_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "integer") {
            if let Some(integer) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                integer.insert("minimum".into(), Value::from(min));
                integer.insert("maximum".into(), Value::from(max));
            }
        }
    }

    for (schema, property, minimum) in MIN_INTEGER_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "integer") {
            if let Some(integer) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                integer.insert("minimum".into(), Value::from(minimum));
            }
        }
    }

    for (schema, property, max_chars) in MAX_CHARS_FIELDS {
        if let Some(pointer) = target(spec, schema, property, "string") {
            if let Some(text) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                text.insert("maxLength".into(), Value::from(max_chars));
            }
        }
    }

    // A settings DTO property carries the declaration's own rule.
    for (schema, property, key) in SETTING_FIELDS {
        let Some(declaration) = core_domain::settings::declaration(key) else {
            continue;
        };
        match &declaration.kind {
            core_domain::settings::SettingKind::Integer { min, max } => {
                if let Some(pointer) = target(spec, schema, property, "integer") {
                    if let Some(integer) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut)
                    {
                        integer.insert("minimum".into(), Value::from(*min));
                        integer.insert("maximum".into(), Value::from(*max));
                    }
                }
            }
            core_domain::settings::SettingKind::Text { max_len } => {
                if let Some(pointer) = target(spec, schema, property, "string") {
                    if let Some(text) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                        text.insert("maxLength".into(), Value::from(*max_len));
                    }
                }
            }
            core_domain::settings::SettingKind::Enumeration => {
                let Some(options) = declaration.options() else {
                    continue;
                };
                if let Some(pointer) = target(spec, schema, property, "string") {
                    if let Some(text) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) {
                        text.insert("enum".into(), json!(options));
                    }
                }
            }
            core_domain::settings::SettingKind::Boolean => {}
        }
    }
}

/// True when the operation declares a request body.
fn has_request_body(operation: &serde_json::Map<String, serde_json::Value>) -> bool {
    operation
        .get("requestBody")
        .is_some_and(|body| !body.is_null())
}

/// True when at least one parameter carries a type or a constraint, so a value
/// exists that the schema admits but the extractor cannot parse.
/// True when a value exists that the schema admits but the extractor cannot
/// parse.
///
/// A typed or constrained parameter is the obvious case. A path parameter is
/// the other: its percent-decoded segment must be UTF-8, even when the schema
/// says only `type: string`, so `%FF` reaches the extractor as a 400.
fn has_parse_sensitive_parameter(operation: &serde_json::Map<String, serde_json::Value>) -> bool {
    operation
        .get("parameters")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|params| {
            params.iter().any(|parameter| {
                if parameter.get("in").and_then(serde_json::Value::as_str) == Some("path") {
                    return true;
                }
                let Some(schema) = parameter.get("schema") else {
                    return false;
                };
                let typed = schema
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|ty| ty != "string" && ty != "object");
                typed
                    || schema.get("format").is_some()
                    || schema.get("pattern").is_some()
                    || schema.get("enum").is_some()
                    || schema.get("minimum").is_some()
                    || schema.get("oneOf").is_some()
            })
        })
}

/// True when the request body is declared as JSON.
///
/// The 415 this pass documents comes from the `Json` extractor. An operation
/// that takes raw bytes, a zip or form text has no such rejection to document,
/// and the shared description would contradict its own media type.
fn declares_json_body(operation: &serde_json::Map<String, serde_json::Value>) -> bool {
    operation
        .get("requestBody")
        .and_then(|body| body.get("content"))
        .and_then(serde_json::Value::as_object)
        .is_some_and(|content| {
            content.keys().any(|media_type| {
                let base = media_type.split(';').next().unwrap_or(media_type).trim();
                base == "application/json" || base.ends_with("+json")
            })
        })
}

/// Documents the statuses a rejected request can carry.
///
/// Negative testing sends values the schema forbids — a literal `null` in a
/// query string, an empty filter, a number past `i64` — and the API is right
/// to refuse them. What made every refusal a finding was that the document
/// promised only 200 and 401, so a correct 400 or 422 read as an undocumented
/// status (`ST103`).
///
/// Two statuses, decided from the operation rather than from any handler:
///
/// - `422` when the operation takes input at all: a value that parses but
///   fails a rule is a validation refusal.
/// - `400` when the operation carries a typed or constrained parameter, or a
///   body. Where the server draws the line between "could not be read" and
///   "failed a rule" is its own business; a client handles either, and the
///   contract should not make one of them a surprise.
///
/// An operation that already documents either status keeps its own words.
fn document_validation_responses(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };

    let mut documented = 0usize;
    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(operation) = operation.as_object_mut() else {
                continue;
            };
            let has_params = operation
                .get("parameters")
                .and_then(Value::as_array)
                .is_some_and(|params| !params.is_empty());
            let has_body = has_request_body(operation);
            if !has_params && !has_body {
                continue;
            }
            let parsed_param = has_parse_sensitive_parameter(operation);

            let Some(responses) = operation
                .get_mut("responses")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            if has_body || has_params {
                responses.entry("422").or_insert_with(
                    || json!({ "$ref": "#/components/responses/ValidationFailed" }),
                );
            }
            if has_body || parsed_param {
                responses.entry("400").or_insert_with(
                    || json!({ "$ref": "#/components/responses/MalformedRequest" }),
                );
            }
            documented += 1;
        }
    }

    if documented == 0 {
        return;
    }

    let Some(components) = spec.get_mut("components").and_then(Value::as_object_mut) else {
        return;
    };
    let responses = components.entry("responses").or_insert_with(|| json!({}));
    if let Some(responses) = responses.as_object_mut() {
        responses.insert(
            "MalformedRequest".into(),
            json!({
                "description": "The request could not be parsed: a parameter did not \
                                carry the shape its schema declares. `error.reason` is \
                                `validation_failed` and `error.code` repeats this status.",
            }),
        );
        responses.insert(
            "ValidationFailed".into(),
            json!({
                "description": "The request parsed but failed a rule: an unknown state, \
                                an empty filter, an inverted range. `error.message` names \
                                the rule that refused it, and `error.code` repeats this \
                                status.",
            }),
        );
    }
}

/// One acceptance rule a request schema cannot state.
///
/// The widened sweep generates schema-valid bodies and holds the response to
/// the HTTP contract, so a refusal that reads server state, a sibling field or
/// a value the request cannot carry reads as a contract violation. JSON Schema
/// cannot express an active service account, a grantable capability catalog,
/// an organization's provider allowlist, a live share link, two currencies
/// that must differ, the registry behind a report spec, or a byte minimum.
///
/// This table publishes each rule on the operation that applies it, and
/// `scripts/schemathesis.sh` reads the extension: the operation is kept out of
/// `positive_data_acceptance` (the check that treats the refusal as a
/// violation) and runs every other check. The extension is the contract; the
/// sweep does not hold a second list.
///
/// `kind` is the vocabulary a reader can branch on: `server_state` (a row the
/// handler looks up), `cross_field` (two members that must agree),
/// `closed_vocabulary` (a value the server defines), `remote_content` (bytes
/// the handler fetches) and `byte_length` (a bound JSON Schema counts in
/// characters). `status` is the refusal the operation already documents.
struct Precondition {
    operation: &'static str,
    kind: &'static str,
    rule: &'static str,
    status: u16,
}

const PRECONDITIONS: &[Precondition] = &[
    // Residuals #237 recorded: the rule reads state or a second member.
    Precondition {
        operation: "api_keys_create",
        kind: "server_state",
        rule: "The referenced service account must exist in this organization and \
               be active.",
        status: 422,
    },
    Precondition {
        operation: "agent_proposals_create",
        kind: "server_state",
        rule: "`capability` must be one the platform grants, and `for_user` must \
               name a member of this organization.",
        status: 422,
    },
    Precondition {
        operation: "fx_rates_record",
        kind: "cross_field",
        rule: "Base and quote must be different currencies, and the rate must fit \
               the pair's fraction limit after parsing.",
        status: 422,
    },
    Precondition {
        operation: "imports_create_template",
        kind: "closed_vocabulary",
        rule: "Every `mapping` target must be a canonical column for the declared \
               `entity_kind`.",
        status: 422,
    },
    Precondition {
        operation: "kb_resolve_embed",
        kind: "server_state",
        rule: "`url` must match an enabled embed provider of this organization.",
        status: 422,
    },
    Precondition {
        operation: "label_templates_create",
        kind: "closed_vocabulary",
        rule: "`fields` and `barcode_token` must be tokens the chosen `purpose` \
               can print; a `custom` size needs both dimensions within 10–300 mm.",
        status: 422,
    },
    Precondition {
        operation: "label_templates_preview",
        kind: "closed_vocabulary",
        rule: "`fields` and `barcode_token` must be tokens the chosen `purpose` \
               can print; a `custom` size needs both dimensions within 10–300 mm.",
        status: 422,
    },
    // Tail operations the wider budget reached.
    Precondition {
        operation: "handlers_register",
        kind: "byte_length",
        rule: "`email` must be at least five bytes long. The handler counts \
               bytes; JSON Schema counts characters, so no `minLength` states it.",
        status: 422,
    },
    Precondition {
        operation: "connectors_test",
        kind: "server_state",
        rule: "The organization must hold a provisioned configuration for `kind`, \
               with a `webhook_url` the egress policy approves.",
        status: 422,
    },
    Precondition {
        operation: "sign_off_consents_create",
        kind: "server_state",
        rule: "A current consent wording must already be configured for the \
               organization; the new version is appended after it.",
        status: 422,
    },
    Precondition {
        operation: "plugin_distribution_stage_registry",
        kind: "remote_content",
        rule: "The registry entry, and the artifact when one is named, must be \
               fetchable by the server and verify against their pinned digests \
               and signatures.",
        status: 422,
    },
    Precondition {
        operation: "plugin_distribution_stage_skill",
        kind: "remote_content",
        rule: "A community skill's bytes must be fetchable by the server and \
               match the claimed digest.",
        status: 422,
    },
    Precondition {
        operation: "report_definitions_create",
        kind: "closed_vocabulary",
        rule: "`spec` must pass the report registry: an authorable view, columns \
               of that view, values typed for their column, at most 8 filters, 3 \
               dimensions and 4 measures, and no duplicate filter. A `card` must \
               be drawable.",
        status: 422,
    },
    Precondition {
        operation: "report_schedules_create",
        kind: "server_state",
        rule: "`report_definition_id` must name a definition of this organization, \
               every recipient must be a staff user of it, and `timezone` must be \
               an IANA zone.",
        status: 422,
    },
    Precondition {
        operation: "report_run_spec",
        kind: "cross_field",
        rule: "`to` must not precede `from`, the inclusive span may not exceed 366 \
               days, `spec` must pass the report registry, and a supplied `card` \
               must be drawable from the run.",
        status: 422,
    },
    Precondition {
        operation: "secrets_share_links_claim",
        kind: "server_state",
        rule: "`token` must name a live share link of this organization; unknown, \
               revoked, already claimed and expired links are refused.",
        status: 422,
    },
    Precondition {
        operation: "sla_calendars_create",
        kind: "cross_field",
        rule: "`calendar.timezone` must be an IANA zone, each window must open \
               before it closes, holidays must be `YYYY-MM-DD`, and maintenance \
               windows must end after they start.",
        status: 422,
    },
    Precondition {
        operation: "tool_kits_create",
        kind: "byte_length",
        rule: "`name` is at most 200 bytes including padding. The handler measures \
               bytes; the schema bounds the trimmed characters.",
        status: 422,
    },
    Precondition {
        operation: "templates_create",
        kind: "closed_vocabulary",
        rule: "`kind` selects the closed variable and placeholder vocabulary; \
               `variables[].key` and every placeholder in `subject`, `body` and \
               `html` must belong to it.",
        status: 422,
    },
    // The widened sweep's residuals: the refusal reads state, a fetched
    // list, or a value whose bound JSON Schema cannot count.
    Precondition {
        operation: "org_users_invite",
        kind: "byte_length",
        rule: "`email` must be at least five bytes long. The handler counts \
               bytes; JSON Schema counts characters, so no `minLength` states it.",
        status: 422,
    },
    Precondition {
        operation: "notification_prefs_update",
        kind: "closed_vocabulary",
        rule: "`timezone`, when a quiet-hours bound is supplied, must be an IANA \
               zone name the timezone database knows.",
        status: 422,
    },
    Precondition {
        operation: "notification_org_defaults_put",
        kind: "closed_vocabulary",
        rule: "`timezone`, when a quiet-hours bound is supplied, must be an IANA \
               zone name the timezone database knows.",
        status: 422,
    },
    Precondition {
        operation: "webhooks_create",
        kind: "server_state",
        rule: "The URL's host must resolve to a publicly routable address: the \
               egress screen refuses loopback, private, link-local and metadata \
               destinations, and a URL carrying userinfo.",
        status: 422,
    },
    Precondition {
        operation: "webhooks_update",
        kind: "server_state",
        rule: "A supplied URL's host must resolve to a publicly routable address: \
               the egress screen refuses loopback, private, link-local and \
               metadata destinations, and a URL carrying userinfo.",
        status: 422,
    },
    Precondition {
        operation: "capability_defaults_put",
        kind: "server_state",
        rule: "The connection must be visible to the caller and declare \
               `capability` in its installation manifest; a default naming a \
               capability the connector does not implement is refused.",
        status: 422,
    },
    Precondition {
        operation: "accounting_tax_mappings_upsert",
        kind: "server_state",
        rule: "`vendor_tax_code` must appear in the vendor code list the named \
               connection's provider returns; a code the provider does not \
               publish is refused rather than stored.",
        status: 422,
    },
    Precondition {
        operation: "email_outbound_settings_put",
        kind: "closed_vocabulary",
        rule: "`signature` and `org_greeting` may carry only the placeholders \
               the send path expands; any other `{{...}}` token is refused.",
        status: 422,
    },
    Precondition {
        operation: "email_inbound_settings_put",
        kind: "server_state",
        rule: "`catchall_board_id` must name a board of this organization, and \
               the address must not already be routed to another board or \
               mailbox.",
        status: 422,
    },
    Precondition {
        operation: "workflow_documents_create",
        kind: "closed_vocabulary",
        rule: "`definition` must parse as a workflow document: registered node \
               kinds, edges between declared nodes, and the node policy this \
               organization has enabled.",
        status: 422,
    },
    Precondition {
        operation: "workflow_author",
        kind: "closed_vocabulary",
        rule: "A supplied `document` must parse as a workflow document before it \
               can be used as the diff base.",
        status: 422,
    },
    Precondition {
        operation: "settings_ai_grant_put",
        kind: "server_state",
        rule: "`surface_key` must name an AI surface this organization can see, \
               and it must not be an internal surface.",
        status: 422,
    },
    Precondition {
        operation: "settings_ai_decision_config_put",
        kind: "closed_vocabulary",
        rule: "`surface_key` must name a decision surface, and `config` must parse \
               as a `SurfaceConfig` whose state template passes the decision \
               registry (questions, derived fields and thresholds).",
        status: 422,
    },
    Precondition {
        operation: "day_pack_rule_create",
        kind: "server_state",
        rule: "`scope_id` must name a ticket type, ticket category or board of this \
               organization — the one its `scope_kind` selects.",
        status: 422,
    },
    Precondition {
        operation: "config_items_upsert_precedence",
        kind: "server_state",
        rule: "`layout_id`, when supplied, must name a document layout of this \
               organization. A precedence row for a layout that does not exist is \
               refused rather than stored.",
        status: 422,
    },
    Precondition {
        operation: "vendors_create",
        kind: "byte_length",
        rule: "`name` is at most 200 UTF-8 bytes and `code` at most 64, counted \
               after trimming. The schema states the trim shape, never a cap on \
               the raw input, because padding is not part of the bound.",
        status: 422,
    },
    Precondition {
        operation: "plugin_distribution_ratings_put",
        kind: "byte_length",
        rule: "`source_url` is at most 500 UTF-8 bytes, counted after trimming, \
               and `comment` at most 2000 bytes untrimmed. The schema caps the \
               comment in characters but never `source_url`, whose padding is \
               not part of the bound.",
        status: 422,
    },
    Precondition {
        operation: "settings_ai_plugin_surface_put",
        kind: "byte_length",
        rule: "`key` is at most 64 UTF-8 bytes after trimming and lowercasing. \
               The schema states the trim shape, never a cap on the raw input.",
        status: 422,
    },
];

/// Publishes [`PRECONDITIONS`] on the operations they belong to.
fn document_preconditions(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };
    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            let Some(operation) = operation.as_object_mut() else {
                continue;
            };
            let Some(id) = operation.get("operationId").and_then(Value::as_str) else {
                continue;
            };
            let published: Vec<Value> = PRECONDITIONS
                .iter()
                .filter(|precondition| precondition.operation == id)
                .map(|precondition| {
                    json!({
                        "kind": precondition.kind,
                        "rule": precondition.rule,
                        "status": precondition.status,
                    })
                })
                .collect();
            if !published.is_empty() {
                operation.insert("x-marula-preconditions".into(), Value::Array(published));
            }
        }
    }
}

/// The mutable operation object for one operation id, wherever it is mounted.
fn operation_mut<'a>(
    spec: &'a mut serde_json::Value,
    id: &str,
) -> Option<&'a mut serde_json::Value> {
    let paths = spec.get_mut("paths")?.as_object_mut()?;
    for item in paths.values_mut() {
        let Some(operations) = item.as_object_mut() else {
            continue;
        };
        for (method, operation) in operations.iter_mut() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
            ) {
                continue;
            }
            if operation
                .get("operationId")
                .and_then(serde_json::Value::as_str)
                == Some(id)
            {
                return Some(operation);
            }
        }
    }
    None
}

/// Adds an `if`/`then` clause to a component's `allOf`.
///
/// The derive cannot state a rule whose trigger is a sibling member: a weekly
/// schedule needs its weekday, a `custom` label needs both dimensions, a
/// rejection needs its reason code. OpenAPI 3.1 is JSON Schema 2020-12, which
/// can, so the composition is published rather than left to prose a generator
/// cannot read.
fn require_when(
    spec: &mut serde_json::Value,
    component: &str,
    condition: serde_json::Value,
    consequence: serde_json::Value,
) {
    use serde_json::{json, Value};

    let Some(schema) = spec
        .pointer_mut(&format!("/components/schemas/{component}"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let clauses = schema.entry("allOf").or_insert_with(|| json!([]));
    if let Some(clauses) = clauses.as_array_mut() {
        clauses.push(json!({ "if": condition, "then": consequence }));
    }
}

/// The Rust `White_Space` set, for optional padding around trimmed content.
const WS_PATTERN: &str =
    "[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]";

/// States the sibling rules the derive cannot express.
fn refine_conditional_rules(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    // An ordinary API key needs at least one scope; a key bound to a service
    // account takes the account's own permissions and must send none. The
    // scope vocabulary is closed, so both the list and its items are stated.
    if let Some(items) = spec
        .pointer_mut("/components/schemas/CreateApiKeyRequest/properties/scopes/items")
        .and_then(Value::as_object_mut)
    {
        let names: Vec<Value> = crate::api_scopes::names().map(|name| json!(name)).collect();
        items.insert("enum".into(), Value::Array(names));
    }
    require_when(
        spec,
        "CreateApiKeyRequest",
        json!({
            "anyOf": [
                { "not": { "required": ["service_account_id"] } },
                { "properties": { "service_account_id": { "type": "null" } } }
            ]
        }),
        json!({ "properties": { "scopes": { "minItems": 1 } } }),
    );
    require_when(
        spec,
        "CreateApiKeyRequest",
        json!({
            "required": ["service_account_id"],
            "properties": { "service_account_id": { "not": { "type": "null" } } }
        }),
        json!({ "properties": { "scopes": { "maxItems": 0 } } }),
    );

    // A rejection carries its reason; an approval must not carry one.
    for (decision, consequence) in [
        (
            "reject",
            json!({
                "required": ["reason_code"],
                "properties": { "reason_code": { "type": "string" } }
            }),
        ),
        (
            "approve",
            json!({ "properties": { "reason_code": { "type": "null" } } }),
        ),
    ] {
        require_when(
            spec,
            "BulkDecisionRequest",
            json!({ "properties": { "decision": { "const": decision } }, "required": ["decision"] }),
            consequence,
        );
    }

    // A weekly schedule needs its weekday, a monthly one its day.
    for component in ["CreateReportScheduleRequest", "UpdateReportScheduleRequest"] {
        for (cadence, field) in [("weekly", "day_of_week"), ("monthly", "day_of_month")] {
            let mut properties = serde_json::Map::new();
            properties.insert(field.to_string(), json!({ "type": "integer" }));
            require_when(
                spec,
                component,
                json!({ "properties": { "cadence": { "const": cadence } }, "required": ["cadence"] }),
                json!({ "required": [field], "properties": properties }),
            );
        }
    }

    // A custom label size needs both dimensions, within the domain bound.
    for component in ["CreateLabelTemplateRequest", "PreviewLabelRequest"] {
        require_when(
            spec,
            component,
            json!({ "properties": { "size_preset": { "const": "custom" } }, "required": ["size_preset"] }),
            json!({
                "required": ["width_mm", "height_mm"],
                "properties": {
                    "width_mm": { "type": "number", "minimum": 10, "maximum": 300 },
                    "height_mm": { "type": "number", "minimum": 10, "maximum": 300 },
                }
            }),
        );
    }

    // An update proposal names the row it proposes to change. `op` is read
    // after trimming, so the condition matches the trimmed value.
    require_when(
        spec,
        "CreateProposalRequest",
        json!({
            "required": ["op"],
            "properties": {
                "op": { "pattern": format!("^{padding}*update{padding}*$", padding = WS_PATTERN) }
            }
        }),
        json!({
            "required": ["entity_id"],
            "properties": { "entity_id": { "type": "string", "format": "uuid" } }
        }),
    );

    // A manual skill upload carries its manifest; a community pull is fetched
    // over https.
    require_when(
        spec,
        "StageSkillRequest",
        json!({ "properties": { "source_kind": { "const": "manual_upload" } }, "required": ["source_kind"] }),
        json!({
            "required": ["manifest"],
            "properties": { "manifest": { "not": { "type": "null" } } }
        }),
    );
    require_when(
        spec,
        "StageSkillRequest",
        json!({ "properties": { "source_kind": { "const": "skill_community" } }, "required": ["source_kind"] }),
        json!({
            "required": ["source_url"],
            "properties": {
                "source_url": {
                    "pattern": format!(
                        "^{padding}*[Hh][Tt][Tt][Pp][Ss]://[^\\s]+{padding}*$",
                        padding = WS_PATTERN
                    )
                }
            }
        }),
    );

    // Each transport rotates its own secret, and only its own: the handler
    // picks the credential by `transport` and refuses the request when the
    // matching one is absent.
    for (transport, secret) in [
        ("postmark", "postmark_server_token"),
        ("smtp", "smtp_password"),
        ("ses", "ses_access_key_id"),
    ] {
        let mut required_secret = serde_json::Map::new();
        required_secret.insert(
            secret.to_string(),
            json!({ "type": "string", "minLength": 1, "pattern": NON_BLANK_PATTERN }),
        );
        require_when(
            spec,
            "PutTransportCredentialsRequest",
            json!({ "properties": { "transport": { "const": transport } }, "required": ["transport"] }),
            json!({
                "required": [secret],
                "properties": required_secret,
            }),
        );
    }
    // SES signs with the pair; a lone key id can sign nothing.
    require_when(
        spec,
        "PutTransportCredentialsRequest",
        json!({ "properties": { "transport": { "const": "ses" } }, "required": ["transport"] }),
        json!({
            "required": ["ses_secret_access_key"],
            "properties": {
                "ses_secret_access_key": {
                    "type": "string",
                    "minLength": 1,
                    "pattern": NON_BLANK_PATTERN
                }
            }
        }),
    );

    // Quiet hours are a pair: one bound alone names no window. `null` reads as
    // absent to the handler, so the condition matches a string only.
    for component in ["UpdatePreferenceRequest", "UpdateOrgDefaultRequest"] {
        for (present, partner) in [("quiet_from", "quiet_until"), ("quiet_until", "quiet_from")] {
            let mut present_property = serde_json::Map::new();
            present_property.insert(present.to_string(), json!({ "type": "string" }));
            let mut partner_property = serde_json::Map::new();
            partner_property.insert(partner.to_string(), json!({ "type": "string" }));
            require_when(
                spec,
                component,
                json!({ "required": [present], "properties": present_property }),
                json!({ "required": [partner], "properties": partner_property }),
            );
        }
    }

    // The decision-feature switch is a three-state control plus its legacy
    // boolean; one of them must arrive or there is nothing to write.
    require_when(
        spec,
        "PutDecisionFeaturesRequest",
        json!(true),
        json!({
            "anyOf": [
                { "required": ["mode"], "properties": { "mode": { "type": "string" } } },
                { "required": ["enabled"], "properties": { "enabled": { "type": "boolean" } } }
            ]
        }),
    );

    // Enabling the dedupe workflow runs the domain's own gate: a threshold in
    // [0, 1], a known queue set, and a schedule in [1, 720] hours. Disabled,
    // the row is stored as typed and the gate never runs.
    require_when(
        spec,
        "DedupeWorkflowRequest",
        json!({ "required": ["enabled"], "properties": { "enabled": { "const": true } } }),
        json!({
            "properties": {
                "confidence_threshold": { "type": "number", "minimum": 0, "maximum": 1 },
                "entity_kinds": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "enum": ["config_items", "contacts", "clients"] }
                },
                "interval_hours": {
                    "oneOf": [
                        { "type": "integer", "minimum": 1, "maximum": 720 },
                        { "type": "null" }
                    ]
                }
            }
        }),
    );

    // `validate_grantee_kind`: a role grant carries the role and no user; a
    // user grant the reverse. The handler refuses both mixes.
    require_when(
        spec,
        "PutAiGrantRequest",
        json!({ "properties": { "grantee_kind": { "const": "role" } }, "required": ["grantee_kind"] }),
        json!({
            "required": ["role_id"],
            "properties": { "role_id": { "type": "string" }, "user_id": { "type": "null" } }
        }),
    );
    require_when(
        spec,
        "PutAiGrantRequest",
        json!({ "properties": { "grantee_kind": { "const": "user" } }, "required": ["grantee_kind"] }),
        json!({
            "required": ["user_id"],
            "properties": { "user_id": { "type": "string" }, "role_id": { "type": "null" } }
        }),
    );

    // A user-scoped cap names the user; an org cap must not.
    require_when(
        spec,
        "PutAiCapRequest",
        json!({ "properties": { "scope": { "const": "user" } }, "required": ["scope"] }),
        json!({
            "required": ["user_id"],
            "properties": { "user_id": { "type": "string" } }
        }),
    );
    require_when(
        spec,
        "PutAiCapRequest",
        json!({ "properties": { "scope": { "const": "org" } }, "required": ["scope"] }),
        json!({ "properties": { "user_id": { "type": "null" } } }),
    );
    // A cap with neither limit says nothing, so it is refused.
    require_when(
        spec,
        "PutAiCapRequest",
        json!(true),
        json!({
            "anyOf": [
                { "required": ["soft_token_limit"], "properties": { "soft_token_limit": { "type": "integer" } } },
                { "required": ["hard_token_limit"], "properties": { "hard_token_limit": { "type": "integer" } } }
            ]
        }),
    );

    // A day-pack rule names the row it adds: an item rule needs its stock item,
    // a kit rule its kit. The other id stays out of the body.
    require_when(
        spec,
        "CreateDayPackRuleRequest",
        json!({ "required": ["target_kind"], "properties": { "target_kind": { "const": "item" } } }),
        json!({
            "required": ["stock_item_id"],
            "properties": {
                "stock_item_id": { "type": "string" },
                "kit_id": { "type": "null" }
            }
        }),
    );
    require_when(
        spec,
        "CreateDayPackRuleRequest",
        json!({ "required": ["target_kind"], "properties": { "target_kind": { "const": "kit" } } }),
        json!({
            "required": ["kit_id"],
            "properties": {
                "kit_id": { "type": "string" },
                "stock_item_id": { "type": "null" }
            }
        }),
    );
}

/// Gives each settings write the key vocabulary its scope accepts.
///
/// `PUT /settings/org` and `PUT /settings/user` share one body shape — a key
/// and its value — but not one vocabulary: the org route stores org-scope
/// declarations and the user route user-scope ones, and each refuses the
/// other's keys. The registry already knows both facts, so the document is
/// generated from it: an enum of the scope's keys and one clause per key that
/// states the value's own shape (a boolean, an integer with its bounds, a text
/// with its length cap, or an enumeration's options). The base component
/// keeps its meaning for the org route; the user route points at its own.
fn refine_settings_pair_bodies(spec: &mut serde_json::Value) {
    use core_domain::settings::{declarations_for, SettingDeclaration, SettingKind};
    use serde_json::{json, Value};

    fn value_schema(declaration: &SettingDeclaration) -> Value {
        match &declaration.kind {
            SettingKind::Boolean => json!({ "type": "boolean" }),
            SettingKind::Integer { min, max } => {
                json!({ "type": "integer", "minimum": min, "maximum": max })
            }
            SettingKind::Text { max_len } => json!({ "type": "string", "maxLength": max_len }),
            SettingKind::Enumeration => {
                let options = declaration.options().unwrap_or(&[]);
                // The two appearance keys also accept an installed theme pack
                // (`pack:<slug>`), which the declaration's validator admits
                // before it checks the preset list. Publish both shapes rather
                // than the closed preset list alone, or the appearance editor's
                // own save would be refused by the document.
                if matches!(
                    declaration.key,
                    core_domain::settings::APPEARANCE_THEME
                        | core_domain::settings::APPEARANCE_THEME_OVERRIDE
                ) {
                    json!({
                        "oneOf": [
                            { "type": "string", "enum": options },
                            {
                                "type": "string",
                                "pattern": "^pack:(?:[a-z0-9]|[a-z0-9][a-z0-9-]{0,30}[a-z0-9])$"
                            }
                        ]
                    })
                } else {
                    json!({ "type": "string", "enum": options })
                }
            }
        }
    }

    /// States the scope's key set and the per-key value rule on one component.
    fn constrain(spec: &mut Value, component: &str, scope: core_domain::settings::SettingScope) {
        let declarations = declarations_for(scope);
        let keys: Vec<&str> = declarations.iter().map(|d| d.key).collect();
        let Some(schema) = spec
            .pointer_mut(&format!("/components/schemas/{component}"))
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        if let Some(key) = schema
            .get_mut("properties")
            .and_then(|p| p.get_mut("key"))
            .and_then(Value::as_object_mut)
        {
            key.insert("enum".into(), json!(keys));
        }
        let clauses: Vec<Value> = declarations
            .iter()
            .map(|declaration| {
                json!({
                    "if": {
                        "required": ["key"],
                        "properties": { "key": { "const": declaration.key } }
                    },
                    "then": {
                        "required": ["value"],
                        "properties": { "value": value_schema(declaration) }
                    }
                })
            })
            .collect();
        schema.insert("allOf".into(), Value::Array(clauses));
    }

    // The user route gets its own component before the org one is narrowed.
    if let Some(user) = spec
        .pointer("/components/schemas/UpdateSettingRequest")
        .cloned()
    {
        if let Some(schemas) = spec
            .pointer_mut("/components/schemas")
            .and_then(Value::as_object_mut)
        {
            schemas.insert("UpdateUserSettingRequest".into(), user);
        }
        if let Some(operation) = operation_mut(spec, "settings_user_put") {
            if let Some(content) = operation
                .pointer_mut("/requestBody/content")
                .and_then(Value::as_object_mut)
            {
                if let Some(media) = content
                    .get_mut("application/json")
                    .and_then(Value::as_object_mut)
                {
                    media.insert(
                        "schema".into(),
                        json!({ "$ref": "#/components/schemas/UpdateUserSettingRequest" }),
                    );
                }
            }
        }
    }

    constrain(
        spec,
        "UpdateSettingRequest",
        core_domain::settings::SettingScope::Org,
    );
    constrain(
        spec,
        "UpdateUserSettingRequest",
        core_domain::settings::SettingScope::User,
    );
}

/// Publishes the vocabularies this build derives rather than stores.
///
/// Four request fields and two array fields name a value from a list the
/// server owns: the grantable MCP capabilities (the tool catalog), the
/// providers a sealed credential may target (the settings registry), the
/// plugin source kinds a rating may name, and the pod ids a project
/// workbench can show. A handler validates against those same lists, so the
/// document can carry the vocabulary exactly; a hand-kept copy in a table
/// would drift the first time a module or a kind landed.
fn refine_derived_vocabularies(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    fn set_property_enum(spec: &mut Value, schema: &str, property: &str, values: Vec<String>) {
        let Some(pointer) = schema_property_target(spec, schema, property, "string") else {
            return;
        };
        let Some(property) = spec.pointer_mut(&pointer).and_then(Value::as_object_mut) else {
            return;
        };
        property.insert("enum".into(), json!(values));
    }

    fn set_item_enum(spec: &mut Value, schema: &str, property: &str, values: &[&str]) {
        let Some(pointer) = schema_property_target(spec, schema, property, "array") else {
            return;
        };
        let Some(items) = spec
            .pointer_mut(&format!("{pointer}/items"))
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        items.insert("enum".into(), json!(values));
    }

    // `mcp_catalog::is_grantable`: a family's read and write capability, plus
    // every sensitive sub-capability the catalog declares on its own.
    let mut capabilities: Vec<String> = Vec::new();
    for family in crate::mcp_catalog::families() {
        capabilities.push(family.capability.clone());
        capabilities.push(format!("{}:write", family.namespace));
    }
    for sensitive in crate::mcp_catalog::sensitive_capabilities() {
        capabilities.push(sensitive.capability.clone());
    }
    set_property_enum(spec, "PutCapabilityRequest", "capability", capabilities);

    // `byok_provider_options`: the AI providers and export-sync connectors a
    // credential may name.
    let providers: Vec<String> = core_domain::settings::byok_provider_options()
        .map(str::to_string)
        .collect();
    set_property_enum(spec, "PutByokSecretRequest", "provider", providers.clone());
    set_property_enum(spec, "PutAiCredentialRequest", "provider", providers);

    let source_kinds: Vec<String> = core_domain::entities::plugins::PluginSourceKind::ALL
        .iter()
        .map(|kind| kind.as_str().to_string())
        .collect();
    set_property_enum(spec, "PutRatingRequest", "source_kind", source_kinds);

    // `validate_pods`: a saved order and a hidden list name workbench pods.
    for (schema, property) in [
        ("PutPodSettingsRequest", "pods"),
        ("PutPodPrefsRequest", "hidden"),
        ("PutPodPrefsRequest", "pod_order"),
    ] {
        set_item_enum(
            spec,
            schema,
            property,
            &crate::routes::project_delivery::pods::POD_KEYS,
        );
    }

    // `validate_matrix` reads a free-form JSON object: pod id → RBAC level →
    // visible. A `Value` carries no shape in the derive, so state it here —
    // bounded keys, the level vocabulary, boolean leaves. Those bounds also
    // hold the serialized document under the handler's byte cap.
    let Some(config) = spec
        .pointer_mut("/components/schemas/PutPodVisibilityRequest/properties/config")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    config.insert("type".into(), json!("object"));
    config.insert(
        "maxProperties".into(),
        json!(crate::routes::org_config::MAX_POD_ENTRIES),
    );
    config.insert(
        "propertyNames".into(),
        json!({
            "pattern": format!(
                "^[a-z0-9_-]{{1,{}}}$",
                crate::routes::org_config::MAX_POD_KEY_LEN
            )
        }),
    );
    config.insert(
        "additionalProperties".into(),
        json!({
            "type": "object",
            "propertyNames": { "enum": crate::routes::org_config::RBAC_LEVELS },
            "additionalProperties": { "type": "boolean" },
        }),
    );
}

/// Publishes the conflict every gated mutation body can answer.
///
/// A body that carries `idempotency_key` rides the instant-first claim
/// (`crate::instant`): the same key with a different payload is a typed 409
/// `idempotency_key_reused`, and a `version` that no longer matches the
/// entity's seq is a typed 409 `version_conflict`. The key is the marker
/// because it is the field the claim is keyed on, and a body without one
/// never reaches either branch. The sweep reported these writes as
/// undocumented statuses because the document promised only the happy path
/// plus the validation refusals.
fn document_mutation_conflicts(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    /// True when the schema, or anything it references, declares the key.
    fn declares_key(
        schemas: &serde_json::Map<String, Value>,
        schema: &Value,
        depth: usize,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        match schema {
            Value::Object(map) => {
                if let Some(properties) = map.get("properties").and_then(Value::as_object) {
                    if properties.contains_key("idempotency_key") {
                        return true;
                    }
                }
                if let Some(Value::String(reference)) = map.get("$ref") {
                    if let Some(name) = reference.strip_prefix("#/components/schemas/") {
                        if let Some(target) = schemas.get(name) {
                            return declares_key(schemas, target, depth + 1);
                        }
                    }
                }
                map.values()
                    .any(|child| declares_key(schemas, child, depth + 1))
            }
            Value::Array(items) => items
                .iter()
                .any(|item| declares_key(schemas, item, depth + 1)),
            _ => false,
        }
    }

    let Some(schemas) = spec
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(Value::as_object)
        .cloned()
    else {
        return;
    };

    let mut documented = 0usize;
    if let Some(paths) = spec.get_mut("paths").and_then(Value::as_object_mut) {
        for item in paths.values_mut() {
            let Some(operations) = item.as_object_mut() else {
                continue;
            };
            for (method, operation) in operations.iter_mut() {
                if !matches!(method.as_str(), "post" | "put" | "patch" | "delete") {
                    continue;
                }
                let Some(operation) = operation.as_object_mut() else {
                    continue;
                };
                let Some(body) = operation
                    .get("requestBody")
                    .and_then(|body| body.pointer("/content/application~1json/schema"))
                else {
                    continue;
                };
                if !declares_key(&schemas, body, 0) {
                    continue;
                }
                let Some(responses) = operation
                    .get_mut("responses")
                    .and_then(Value::as_object_mut)
                else {
                    continue;
                };
                if responses.contains_key("409") {
                    continue;
                }
                responses.insert(
                    "409".into(),
                    json!({ "$ref": "#/components/responses/MutationConflict" }),
                );
                documented += 1;
            }
        }
    }

    if documented == 0 {
        return;
    }
    let Some(components) = spec.get_mut("components").and_then(Value::as_object_mut) else {
        return;
    };
    let responses = components.entry("responses").or_insert_with(|| json!({}));
    if let Some(responses) = responses.as_object_mut() {
        responses.entry("MutationConflict").or_insert_with(|| {
            json!({
                "description": "The write conflicts with stored state: \
                                `idempotency_key_reused` when the same key arrives with a \
                                different body, `version_conflict` when the presented \
                                `version` no longer matches the entity's. Re-read the record \
                                and retry; a new key is a new write.",
            })
        });
    }
}

/// Gives the flat type body its own component.
///
/// `POST /api/taxonomy/types` and `POST /api/taxonomy/categories` share
/// `CreateTaxonomyNodeRequest`, but the handler refuses any `parent_id` on a
/// type (types are flat). A rule the generator cannot read is not a contract,
/// so the type operation points at a component without the member.
fn publish_flat_type_body(spec: &mut serde_json::Value) {
    use serde_json::{json, Value};

    /// Removes the member from every place the derive may have put it. A
    /// struct with a flattened field keeps its own properties under `allOf`,
    /// so the top level is not the only candidate.
    fn remove_property(value: &mut Value, name: &str) {
        let Some(map) = value.as_object_mut() else {
            return;
        };
        if let Some(properties) = map.get_mut("properties").and_then(Value::as_object_mut) {
            properties.remove(name);
        }
        if let Some(required) = map.get_mut("required").and_then(Value::as_array_mut) {
            required.retain(|entry| entry.as_str() != Some(name));
        }
        for key in ["allOf", "oneOf", "anyOf"] {
            if let Some(branches) = map.get_mut(key).and_then(Value::as_array_mut) {
                for branch in branches {
                    remove_property(branch, name);
                }
            }
        }
    }

    let Some(mut flat) = spec
        .pointer("/components/schemas/CreateTaxonomyNodeRequest")
        .cloned()
    else {
        return;
    };
    remove_property(&mut flat, "parent_id");
    // Removing the declaration is not a prohibition: the object stays open.
    // The handler accepts an absent or null parent on a type and refuses any
    // other value, so state that rather than leaving the member unconstrained.
    if let Some(map) = flat.as_object_mut() {
        let clauses = map.entry("allOf").or_insert_with(|| json!([]));
        if let Some(clauses) = clauses.as_array_mut() {
            clauses.push(json!({ "properties": { "parent_id": { "type": "null" } } }));
        }
    }
    let Some(schemas) = spec
        .pointer_mut("/components/schemas")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    schemas.insert("CreateTaxonomyTypeRequest".into(), flat);

    let Some(operation) = operation_mut(spec, "taxonomy_create_type") else {
        return;
    };
    let Some(content) = operation
        .get_mut("requestBody")
        .and_then(|body| body.get_mut("content"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for media in content.values_mut() {
        if let Some(schema) = media.get_mut("schema") {
            *schema = json!({ "$ref": "#/components/schemas/CreateTaxonomyTypeRequest" });
        }
    }
}

/// The document builds ONCE per process, on a dedicated thread with a
/// generous stack. Utoipa's generated builder recurses per component, and
/// at roughly a thousand schemas its frames exceed a tokio worker's 2 MiB
/// stack (the route aborted with a stack overflow when Wave 32 lane 3 took
/// the schema count from 986 to 1020). Building off the worker keeps the
/// route safe as the surface grows, and the process cache keeps every
/// request cheap.
static OPENAPI_DOC: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();

pub fn openapi_json() -> serde_json::Value {
    OPENAPI_DOC
        .get_or_init(|| {
            std::thread::Builder::new()
                .name("openapi-doc-build".into())
                .stack_size(32 * 1024 * 1024)
                .spawn(build_openapi_json)
                .expect("spawn openapi document builder")
                .join()
                .expect("openapi document build")
        })
        .clone()
}

fn build_openapi_json() -> serde_json::Value {
    let mut value = ApiDoc::openapi()
        .to_pretty_json()
        .unwrap_or_else(|_| "{}".to_string())
        .parse()
        .unwrap_or_else(|_| serde_json::json!({}));
    canonicalize_paths(&mut value);
    apply_machine_surface(&mut value);
    document_auth_responses(&mut value);
    document_media_type_rejection(&mut value);
    normalize_url_parameters(&mut value);
    normalize_optional_request_bodies(&mut value);
    normalize_nullable_schemas(&mut value);
    refine_request_fields(&mut value);
    // A constraint added above may sit on a `type: ["string", "null"]` field
    // whose type array the derive emitted before the constraint existed. Split
    // it now so a generator reads `format`/`pattern`/`enum` on the typed
    // branch instead of ignoring them on the union.
    normalize_nullable_schemas(&mut value);
    refine_conditional_rules(&mut value);
    refine_derived_vocabularies(&mut value);
    refine_settings_pair_bodies(&mut value);
    publish_flat_type_body(&mut value);
    document_validation_responses(&mut value);
    document_mutation_conflicts(&mut value);
    document_preconditions(&mut value);
    strip_build_history(&mut value);
    value
}

pub fn scalar_router() -> Router<AppState> {
    Router::new()
        .route("/openapi.json", get(openapi_handler))
        .route("/docs", get(scalar_handler))
}

async fn openapi_handler() -> axum::Json<serde_json::Value> {
    axum::Json(openapi_json())
}

/// Scalar is served from its CDN against our local spec — no vendored UI.
async fn scalar_handler() -> axum::response::Html<String> {
    axum::response::Html(
        r#"<!doctype html>
<html>
  <head>
    <title>Marula API — Scalar</title>
    <meta charset="utf-8"/>
    <meta name="viewport" content="width=device-width, initial-scale=1"/>
  </head>
  <body>
    <script id="api-reference" type="application/json">[]</script>
    <script>
      document.getElementById('api-reference').dataset.url = '/openapi.json';
    </script>
    <script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference"></script>
  </body>
</html>"#
            .to_string(),
    )
}

/// Token pair returned by all auth flows.
#[derive(Debug, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub session_id: uuid::Uuid,
    /// Access token TTL in seconds.
    pub expires_in: i64,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct HealthResponse {
    pub status: String,
}

#[cfg(test)]
mod scope_publication_tests {
    use super::*;

    fn doc() -> serde_json::Value {
        openapi_json()
    }

    /// Every method operation in the document, as (path, method, operation).
    fn operations(spec: &serde_json::Value) -> Vec<(String, String, serde_json::Value)> {
        let mut out = Vec::new();
        let Some(paths) = spec.get("paths").and_then(|p| p.as_object()) else {
            return out;
        };
        for (path, item) in paths {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
                ) {
                    out.push((path.clone(), method.clone(), operation.clone()));
                }
            }
        }
        out
    }

    #[test]
    fn every_referenced_security_scheme_is_defined() {
        let spec = doc();
        let schemes = spec
            .get("components")
            .and_then(|c| c.get("securitySchemes"))
            .and_then(|s| s.as_object())
            .expect("securitySchemes is published");
        for name in ["bearer", "api_key"] {
            assert!(schemes.contains_key(name), "{name} is not defined");
        }
        // The header name is the one the auth middleware reads.
        assert_eq!(schemes["api_key"]["name"], "x-api-key");
        assert_eq!(schemes["api_key"]["in"], "header");

        for (path, method, operation) in operations(&spec) {
            let Some(security) = operation.get("security").and_then(|s| s.as_array()) else {
                continue;
            };
            for requirement in security {
                for name in requirement
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k)
                {
                    assert!(
                        schemes.contains_key(name),
                        "{method} {path} references undefined scheme {name}"
                    );
                }
            }
        }
    }

    #[test]
    fn url_parameters_are_never_nullable() {
        let spec = doc();
        let mut offenders = Vec::new();
        for (path, method, operation) in operations(&spec) {
            let Some(parameters) = operation.get("parameters").and_then(|p| p.as_array()) else {
                continue;
            };
            for parameter in parameters {
                let location = parameter.get("in").and_then(|i| i.as_str()).unwrap_or("");
                if !matches!(location, "query" | "path" | "header") {
                    continue;
                }
                let name = parameter.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let schema = parameter.get("schema").cloned().unwrap_or_default();
                let text = schema.to_string();
                if text.contains("\"null\"") || text.contains("\"nullable\":true") {
                    offenders.push(format!("{method} {path} ?{name}"));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "URL parameters that still admit null: {offenders:#?}"
        );
    }

    /// The two operations whose handler takes `Option<Json<RefreshRequest>>`
    /// publish an OPTIONAL body, not a nullable one. A literal `null` never
    /// reaches those handlers: axum's optional JSON extractor returns `None`
    /// for an absent body and refuses one that cannot deserialize into
    /// `RefreshRequest`, `null` included. The document must not offer the
    /// value the server rejects.
    #[test]
    fn optional_auth_bodies_are_optional_not_nullable() {
        let spec = doc();
        for path in ["/api/v1/auth/refresh", "/api/v1/auth/logout"] {
            // A JSON Pointer escapes `/` inside a key as `~1`.
            let escaped = path.replace('/', "~1");
            let body = spec
                .pointer(&format!("/paths/{escaped}/post/requestBody"))
                .unwrap_or_else(|| panic!("{path} publishes no request body"));
            assert_ne!(
                body.get("required").and_then(serde_json::Value::as_bool),
                Some(true),
                "{path}: the body is optional, so it must not be required"
            );
            let schema = body
                .pointer("/content/application~1json/schema")
                .unwrap_or_else(|| panic!("{path} publishes no JSON body schema"));
            assert_eq!(
                schema,
                &serde_json::json!({ "$ref": "#/components/schemas/RefreshRequest" }),
                "{path}: an optional body is not a nullable one; a literal null is refused \
                 by the extractor"
            );
        }
        assert!(
            spec.pointer("/components/schemas/RefreshRequest").is_some(),
            "the collapsed body must still reference a documented schema"
        );
    }

    /// The pass that produces the shape above: an optional body loses its
    /// `null` branch, a required body keeps every branch it declared.
    #[test]
    fn optional_bodies_collapse_a_null_branch_only_when_the_body_is_optional() {
        let mut spec = serde_json::json!({
            "paths": {
                "/optional": {
                    "post": { "requestBody": {
                        "content": { "application/json": { "schema": { "oneOf": [
                            { "$ref": "#/components/schemas/Thing" },
                            { "type": "null" }
                        ] } } }
                    } }
                },
                "/required": {
                    "post": { "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "oneOf": [
                            { "$ref": "#/components/schemas/Thing" },
                            { "type": "null" }
                        ] } } }
                    } }
                }
            }
        });

        normalize_optional_request_bodies(&mut spec);

        assert_eq!(
            spec.pointer("/paths/~1optional/post/requestBody/content/application~1json/schema"),
            Some(&serde_json::json!({ "$ref": "#/components/schemas/Thing" }))
        );
        assert_eq!(
            spec.pointer("/paths/~1required/post/requestBody/content/application~1json/schema"),
            Some(&serde_json::json!({ "oneOf": [
                { "$ref": "#/components/schemas/Thing" },
                { "type": "null" }
            ] })),
            "a required body keeps the null branch the handler opted into"
        );
    }

    #[test]
    fn operations_with_input_document_a_validation_status() {
        let spec = doc();
        let mut offenders = Vec::new();
        for (path, method, operation) in operations(&spec) {
            let has_params = operation
                .get("parameters")
                .and_then(|p| p.as_array())
                .is_some_and(|p| !p.is_empty());
            let has_body = operation.get("requestBody").is_some_and(|b| !b.is_null());
            if !has_params && !has_body {
                continue;
            }
            if operation.pointer("/responses/422").is_none() {
                offenders.push(format!("{method} {path}"));
            }
        }
        assert!(
            offenders.is_empty(),
            "operations that take input without a documented 422: {offenders:#?}"
        );
    }

    #[test]
    fn every_json_body_operation_documents_its_415() {
        let spec = doc();
        let mut with_json = 0usize;
        let mut missing = Vec::new();
        let mut wrongly_shared = Vec::new();
        for (path, method, operation) in operations(&spec) {
            let Some(object) = operation.as_object() else {
                continue;
            };
            if !has_request_body(object) {
                continue;
            }
            let operation_id = object
                .get("operationId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let raw_body = RAW_JSON_BODY_OPERATIONS.contains(&operation_id);
            let documents_415 = operation.pointer("/responses/415").is_some();
            let shares_the_json_rejection = operation
                .pointer("/responses/415/$ref")
                .and_then(serde_json::Value::as_str)
                == Some("#/components/responses/UnsupportedMediaType");
            if declares_json_body(object) && !raw_body {
                with_json += 1;
                if !documents_415 {
                    missing.push(format!("{method} {path}"));
                }
            } else if shares_the_json_rejection {
                wrongly_shared.push(format!("{method} {path}"));
            }
        }
        assert!(
            with_json > 400,
            "most writes carry a JSON body, saw {with_json}"
        );
        assert!(
            missing.is_empty(),
            "JSON body operations without a documented 415: {missing:#?}"
        );
        assert!(
            wrongly_shared.is_empty(),
            "raw-body operations carrying the JSON rejection: {wrongly_shared:#?}"
        );
    }

    #[test]
    fn parseable_input_documents_its_400() {
        let spec = doc();
        let mut offenders = Vec::new();
        for (path, method, operation) in operations(&spec) {
            let operation = operation.as_object().expect("operation is an object");
            if !(has_request_body(operation) || has_parse_sensitive_parameter(operation)) {
                continue;
            }
            if operation
                .get("responses")
                .and_then(|r| r.get("400"))
                .is_none()
            {
                offenders.push(format!("{method} {path}"));
            }
        }
        assert!(
            offenders.is_empty(),
            "operations whose input can fail to parse without a documented 400: {offenders:#?}"
        );
        assert!(
            spec.pointer("/components/responses/MalformedRequest")
                .is_some(),
            "the shared 400 response is published"
        );
    }

    #[test]
    fn a_string_path_parameter_documents_its_400() {
        let spec = doc();
        let operation = spec
            .pointer("/paths/~1api~1v1~1ai~1me~1model-picks~1{surface_key}/delete")
            .expect("the delete-pick operation is documented");
        assert!(
            operation.pointer("/responses/400").is_some(),
            "a percent-decoded path segment can fail UTF-8 and answer 400"
        );
    }

    #[test]
    fn every_secured_operation_documents_its_401() {
        let spec = doc();
        let mut secured = 0usize;
        let mut missing = Vec::new();
        for (path, method, operation) in operations(&spec) {
            let is_secured = operation
                .get("security")
                .and_then(|s| s.as_array())
                .is_some_and(|schemes| !schemes.is_empty());
            if !is_secured {
                continue;
            }
            secured += 1;
            if operation.pointer("/responses/401").is_none() {
                missing.push(format!("{method} {path}"));
            }
        }
        assert!(
            secured > 900,
            "the API is mostly authenticated, saw {secured}"
        );
        assert!(
            missing.is_empty(),
            "secured operations without a documented 401: {missing:#?}"
        );
        assert!(
            spec.pointer("/components/responses/Unauthorized").is_some(),
            "the shared 401 response is published"
        );
    }

    #[test]
    fn the_scope_catalog_matches_the_registry_exactly() {
        let spec = doc();
        let catalog = spec
            .get("x-scope-catalog")
            .and_then(|c| c.get("scopes"))
            .and_then(|s| s.as_array())
            .expect("x-scope-catalog.scopes is published");
        let published: Vec<&str> = catalog
            .iter()
            .filter_map(|s| s.get("name").and_then(|n| n.as_str()))
            .collect();
        let registry: Vec<&str> = crate::api_scopes::names().collect();
        assert_eq!(published, registry);

        for entry in catalog {
            let name = entry["name"].as_str().expect("scope name");
            let registered = crate::api_scopes::get(name).expect("registered scope");
            assert_eq!(
                entry["grants"],
                serde_json::json!(registered
                    .grants
                    .iter()
                    .map(|p| p.key())
                    .collect::<Vec<_>>()),
                "{name} publishes a different grant than the resolver owns"
            );
            assert!(
                entry["description"]
                    .as_str()
                    .is_some_and(|d| !d.trim().is_empty()),
                "{name} publishes no description"
            );
        }

        for (path, method, operation) in operations(&spec) {
            let Some(scopes) = operation.get("x-api-key-scopes") else {
                continue;
            };
            let scopes = scopes.as_array().expect("x-api-key-scopes is an array");
            assert!(
                !scopes.is_empty(),
                "{method} {path} publishes an empty list"
            );
            for scope in scopes {
                let scope = scope.as_str().expect("scope name");
                assert!(
                    crate::api_scopes::get(scope).is_some(),
                    "{method} {path} names unpublished scope {scope}"
                );
            }
        }
    }

    #[test]
    fn the_audit_export_names_the_scope_it_checks() {
        let spec = doc();
        let audit = spec
            .get("paths")
            .and_then(|p| p.get("/api/v1/audit-events"))
            .and_then(|p| p.get("get"))
            .expect("audit_list is documented");
        assert_eq!(
            audit["x-api-key-scopes"],
            serde_json::json!(["observability:read"])
        );
    }

    #[test]
    fn every_rule_reaches_a_documented_operation() {
        let spec = doc();
        let operations = operations(&spec);
        for rule in crate::api_scopes::RULES {
            let prefix = format!("{}/", rule.prefix);
            let reached = operations.iter().filter(|(path, method, _)| {
                (path == rule.prefix || path.starts_with(&prefix))
                    && (rule.methods.is_empty() || rule.methods.contains(&method.as_str()))
                    && crate::api_scopes::scopes_for(path, method) == Some(rule.scopes)
            });
            assert!(
                reached.count() > 0,
                "rule {} is stale — no documented operation matches it",
                rule.prefix
            );
        }

        // And the document is the emitter's output, not a second opinion.
        for (path, method, operation) in operations {
            let expected = crate::api_scopes::scopes_for(&path, &method);
            match (expected, operation.get("x-api-key-scopes")) {
                (Some(scopes), Some(published)) => assert_eq!(
                    published,
                    &serde_json::json!(scopes),
                    "{method} {path} publishes different scopes than the rules"
                ),
                (None, None) => {}
                (expected, published) => {
                    panic!("{method} {path}: rules say {expected:?}, document says {published:?}")
                }
            }
        }
    }
}

/// The published contract carries no build history.
///
/// Rust doc comments record which change shipped a field, which is useful in
/// the source and none of a client's business in the contract. The served
/// document is the source of the OpenAPI pins, the generated SDK and the
/// published API reference, so scrubbing it once here keeps all three clean
/// without rewriting years of doc comments. New text is covered automatically.
fn strip_build_history(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if matches!(key.as_str(), "description" | "summary") {
                    match child {
                        Value::String(text) => *text = scrub_build_history(text),
                        // A schema property may itself be named `description`
                        // and hold an object; its nested text is scrubbed too.
                        other => strip_build_history(other),
                    }
                } else {
                    strip_build_history(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_build_history),
        _ => {}
    }
}

/// One marker that names build history rather than the contract.
fn is_history_marker(text: &str) -> bool {
    text.contains("Wave ")
        || text.contains("private build tracker")
        || text.contains("report P")
        || text.contains("report C")
        || text.contains("plan §")
}

fn scrub_build_history(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' {
            let mut depth = 0usize;
            let mut j = i;
            while j < chars.len() {
                match chars[j] {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            if j < chars.len() {
                let inner: String = chars[i + 1..j].iter().collect();
                if is_history_marker(&inner) {
                    if out.last() == Some(&' ') {
                        out.pop();
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let mut text: String = out.into_iter().collect();
    let mut removed = false;
    for (needle, numeric) in [
        ("Wave ", true),
        ("the private build tracker ", false),
        ("private build tracker ", false),
        ("report P", true),
        ("report C", true),
        ("plan §", true),
    ] {
        let mut guard = 0;
        while let Some(start) = text.find(needle) {
            guard += 1;
            if guard > 64 {
                break;
            }
            let mut end = start + needle.len();
            let run = |end: &mut usize, extra: fn(char) -> bool| {
                while *end < text.len() {
                    let ch = text[*end..].chars().next().unwrap_or(' ');
                    if ch.is_alphanumeric() || extra(ch) {
                        *end += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            };
            if numeric {
                run(&mut end, |ch| matches!(ch, '.' | '-' | '/'));
                // " lane 12", " lane `p58-x`", " §5.3", " V4", " decision 3"
                for lead in [" lane ", " §", " V", " decision ", " item ", " F", " D"] {
                    if text[end..].starts_with(lead) {
                        end += lead.len();
                        run(&mut end, |ch| matches!(ch, '.' | '-' | '`' | '/'));
                    }
                }
                if text[end..].starts_with("'s ") {
                    end += 3;
                }
                // A colon belongs to the marker only when it opened a sentence;
                // mid-sentence it resumes the clause the marker interrupted.
                let sentence_start = {
                    let before = text[..start].trim_end();
                    before.is_empty()
                        || before.ends_with('.')
                        || before.ends_with('!')
                        || before.ends_with('?')
                };
                if sentence_start && text[end..].starts_with(':') {
                    end += 1;
                }
            } else {
                run(&mut end, |ch| matches!(ch, '.' | '-' | '`' | '/'));
            }
            // A period that ends the sentence belongs to the sentence, not to
            // the marker, even though a version like `V1.2` keeps its dots.
            if text[..end].ends_with('.') {
                let next = text[end..].chars().next();
                if next.is_none() || next.is_some_and(char::is_whitespace) {
                    end -= 1;
                }
            }
            let mut start = start;
            // "the private build tracker R3" leaves no article behind.
            if let Some(prefix) = text[..start].strip_suffix("the ") {
                start = prefix.len();
            }
            // "since Wave 32" reads worse than "since", so drop the preposition.
            for lead in ["since ", "before ", "after ", "from "] {
                if let Some(prefix) = text[..start].strip_suffix(lead) {
                    start = prefix.len();
                }
            }
            // Clean up only what the removal touched: the rest of the text is
            // Markdown, where two spaces and four-space indents are meaningful.
            let after_first = text[end..].chars().next();
            let after_ws = after_first.is_none_or(char::is_whitespace);
            let before_ws = start == 0 || text[..start].ends_with(char::is_whitespace);
            let after_punctuation = matches!(after_first, Some('.' | ',' | ';' | ':' | ')'));
            if after_ws && before_ws {
                // A space already separates the words on both sides, so the
                // marker takes one of them with it instead of leaving two.
                let mut end = end;
                if let Some(ch) = text[end..].chars().next() {
                    end += ch.len_utf8();
                }
                text.replace_range(start..end, "");
            } else if after_ws {
                text.replace_range(start..end, " ");
            } else if after_punctuation && before_ws {
                // A mid-sentence marker left its space in front of the
                // punctuation that ends the clause: "path (x)." -> "path.".
                let mut cut = start;
                while cut > 0 && text[..cut].ends_with(' ') {
                    cut -= 1;
                }
                text.replace_range(cut..end, "");
            } else {
                text.replace_range(start..end, "");
            }
            removed = true;
        }
    }
    if !removed {
        return text;
    }
    // A marker that began a sentence leaves a lowercase word behind.
    let mut capitalise = true;
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_whitespace() {
            out.push(ch);
            continue;
        }
        if capitalise && ch.is_alphabetic() {
            out.extend(ch.to_uppercase());
            capitalise = false;
            continue;
        }
        capitalise = matches!(ch, '.' | '!' | '?');
        out.push(ch);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod build_history_tests {
    use super::*;

    #[test]
    fn parenthetical_history_is_removed_whole() {
        assert_eq!(
            scrub_build_history("Booked travel time (Wave 32 lane 7): it adds to the span."),
            "Booked travel time: it adds to the span."
        );
        assert_eq!(
            scrub_build_history("Stored definitions (the private build tracker R3) ride as jsonb."),
            "Stored definitions ride as jsonb."
        );
        assert_eq!(
            scrub_build_history("A release (report P1/P4) that carries the amount."),
            "A release that carries the amount."
        );
    }

    #[test]
    fn inline_history_is_removed() {
        assert_eq!(
            scrub_build_history("Wave 41 lane 12: whether the portal shows the label."),
            "Whether the portal shows the label."
        );
        assert_eq!(
            scrub_build_history("The supported shapes. Wave 39 adds MSP pricing."),
            "The supported shapes. Adds MSP pricing."
        );
        assert_eq!(
            scrub_build_history("Nullable since Wave 32: an internal-org asset."),
            "Nullable: an internal-org asset."
        );
        assert_eq!(
            scrub_build_history("Frozen on save. Wave 9's invoice runs refuse it."),
            "Frozen on save. Invoice runs refuse it."
        );
    }

    #[test]
    fn markdown_whitespace_survives_untouched_text() {
        let code = "Example:\n\n    curl /api/v1/health";
        assert_eq!(scrub_build_history(code), code);
        let line_break = "First line  \nsecond line";
        assert_eq!(scrub_build_history(line_break), line_break);
    }

    #[test]
    fn markdown_elsewhere_survives_a_removal() {
        let text = "The run bills daily (Wave 9).\n\n    curl /api/v1/runs";
        assert_eq!(
            scrub_build_history(text),
            "The run bills daily.\n\n    curl /api/v1/runs"
        );
    }

    #[test]
    fn a_nested_object_under_a_description_key_is_scrubbed() {
        let mut value = serde_json::json!({
            "description": { "description": "Shipped in Wave 9 lane 4." }
        });
        strip_build_history(&mut value);
        assert_eq!(
            value["description"]["description"],
            serde_json::json!("Shipped in.")
        );
    }

    #[test]
    fn clean_text_is_untouched() {
        let text = "A ticket as a client sees it. Status labels are added.";
        assert_eq!(scrub_build_history(text), text);
    }
}

/// Contract tests for the request bodies the widened sweep generates.
///
/// Each assertion is a handler rule the document used to leave out: an
/// empty trimmed string the handler answers 422, a list bound, an enum, or
/// a free-form object the handler refuses when empty. The rule lives in the
/// handler; these tests keep the document from drifting away from it.
#[cfg(test)]
mod write_body_schema_tests {
    use super::*;
    use serde_json::Value;

    fn component(name: &str) -> Value {
        openapi_json()
            .pointer(&format!("/components/schemas/{name}"))
            .unwrap_or_else(|| panic!("schema {name} is published"))
            .clone()
    }

    /// A property may sit directly on the schema, in a flattened sibling
    /// (`allOf`), or in a nullable branch (`oneOf`).
    fn find_property<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
        if let Some(property) = schema.pointer(&format!("/properties/{name}")) {
            return Some(property);
        }
        for key in ["allOf", "oneOf", "anyOf"] {
            if let Some(branches) = schema.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if let Some(property) = find_property(branch, name) {
                        return Some(property);
                    }
                }
            }
        }
        None
    }

    /// The string branch of a possibly nullable property.
    fn string_branch(property: &Value) -> &Value {
        if property.get("type").and_then(Value::as_str) == Some("string") {
            return property;
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = property.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if branch.get("type").and_then(Value::as_str) == Some("string") {
                        return branch;
                    }
                }
            }
        }
        property
    }

    #[test]
    fn trimmed_strings_publish_the_trim_rule() {
        let cases: [(&str, &str, Option<u64>); 21] = [
            ("CancelDeadWorkRequest", "reason", Some(500)),
            ("ReleaseQuarantineRequest", "reason", Some(500)),
            ("AutomationDraftSummaryRequest", "surface_key", None),
            ("AutomationDraftSummaryRequest", "trigger_event", None),
            ("BoardGroupCreateRequest", "name", None),
            ("BoardGroupUpdateRequest", "name", None),
            ("CreateCatalogItemRequest", "name", Some(200)),
            ("CreateCatalogItemRequest", "unit", None),
            ("CreateClientRequest", "name", None),
            ("OrgReconcileRequest", "source_system", None),
            ("OrgReconcileRequest", "vendor_org_id", None),
            ("CreateDirectoryGroupRequest", "name", Some(64)),
            ("CreateLayoutRequest", "name", None),
            ("UpdateLayoutRequest", "name", None),
            ("CreateCategoryRequest", "name", Some(300)),
            ("UpdateCategoryRequest", "name", Some(300)),
            ("CreateArticleRequest", "title", Some(300)),
            ("UpdateArticleRequest", "title", Some(300)),
            ("CreateLabelTemplateRequest", "name", Some(80)),
            ("CreateImportTemplateRequest", "name", Some(120)),
            ("CreateImportTemplateRequest", "source_system", Some(120)),
        ];

        for (schema, field, max_length) in cases {
            let schema = component(schema);
            let property = find_property(&schema, field)
                .unwrap_or_else(|| panic!("{schema:?} publishes {field}"));
            let property = string_branch(property);
            assert_eq!(
                property.get("minLength").and_then(Value::as_u64),
                Some(1),
                "{field} may not be empty"
            );
            let pattern = property
                .get("pattern")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{field} publishes the trim pattern"));
            assert!(
                pattern.contains("u0085"),
                "{field} spells Rust's White_Space set, not \\S"
            );
            if let Some(max_length) = max_length {
                assert_eq!(
                    property.get("maxLength").and_then(Value::as_u64),
                    None,
                    "{field} bounds the trimmed content in the pattern, not the raw string"
                );
                assert!(
                    pattern.contains(&format!("{{0,{}}}", max_length - 2)),
                    "{field} encodes its trimmed upper bound in the pattern: {pattern}"
                );
            }
        }

        // The idempotency key is not trimmed: the handler refuses only the
        // empty string, so whitespace is a legal key and no trim pattern is
        // published for it.
        let params = component("MutationParams");
        let key =
            string_branch(find_property(&params, "idempotency_key").expect("idempotency_key"));
        assert_eq!(key.get("minLength").and_then(Value::as_u64), Some(1));
        assert_eq!(key.get("maxLength").and_then(Value::as_u64), Some(200));
        assert!(
            key.get("pattern").is_none(),
            "a whitespace-only idempotency key is accepted"
        );
    }

    #[test]
    fn list_fields_publish_the_handler_bound() {
        let entries = component("PricingFeedBatchRequest");
        let entries = find_property(&entries, "entries").expect("entries is published");
        assert_eq!(entries.get("minItems").and_then(Value::as_u64), Some(1));
        assert_eq!(entries.get("maxItems").and_then(Value::as_u64), Some(5000));

        let read = component("MarkReadBulkRequest");
        let ids = find_property(&read, "ids").expect("ids is published");
        assert_eq!(ids.get("minItems").and_then(Value::as_u64), Some(1));
        assert_eq!(ids.get("maxItems").and_then(Value::as_u64), Some(500));

        let label = component("CreateLabelTemplateRequest");
        let fields = find_property(&label, "fields").expect("fields is published");
        assert_eq!(fields.get("maxItems").and_then(Value::as_u64), Some(6));

        let provider = component("CreateProviderRequest");
        let hosts = find_property(&provider, "host_patterns").expect("host_patterns is published");
        assert_eq!(hosts.get("minItems").and_then(Value::as_u64), Some(1));

        let batch = component("EntityBatchRequest");
        let ids = find_property(&batch, "ids").expect("ids is published");
        assert_eq!(ids.get("minItems").and_then(Value::as_u64), Some(1));
    }

    #[test]
    fn enum_shaped_strings_publish_the_values_the_handler_accepts() {
        let label = component("CreateLabelTemplateRequest");
        let purpose = string_branch(find_property(&label, "purpose").expect("purpose"));
        let purpose = purpose.get("pattern").and_then(Value::as_str).unwrap();
        for value in [
            "stock_item",
            "stock_location",
            "serialized_unit",
            "device_asset",
            "tool_kit",
        ] {
            assert!(purpose.contains(value), "purpose names {value}");
        }
        let size = string_branch(find_property(&label, "size_preset").expect("size_preset"));
        let size = size.get("pattern").and_then(Value::as_str).unwrap();
        assert!(size.contains("custom") && size.contains("zebra_2x1"));

        let preview = component("PreviewLabelRequest");
        let purpose = string_branch(find_property(&preview, "purpose").expect("purpose"));
        let purpose = purpose.get("pattern").and_then(Value::as_str).unwrap();
        assert!(purpose.contains("device_asset") && purpose.contains("tool_kit"));

        let batch = component("EntityBatchRequest");
        let action = string_branch(find_property(&batch, "action").expect("action"));
        let action = action.get("pattern").and_then(Value::as_str).unwrap();
        assert!(action.contains("[Aa][Cc][Cc][Ee][Pp][Tt]"));
        assert!(action.contains("[Rr][Ee][Jj][Ee][Cc][Tt]"));
        assert!(action.contains("[Dd][Ee][Ff][Ee][Rr]"));

        let rate = component("RecordRateRequest");
        let base = string_branch(find_property(&rate, "base_currency").expect("base_currency"));
        assert_eq!(
            base.get("pattern").and_then(Value::as_str),
            Some("^[A-Za-z]{3}$")
        );
        let date = string_branch(find_property(&rate, "as_of_date").expect("as_of_date"));
        assert_eq!(
            date.get("format").and_then(Value::as_str),
            Some("date"),
            "as_of_date is a date, not an unconstrained string"
        );
        let decimal = string_branch(find_property(&rate, "rate").expect("rate"));
        let decimal = decimal.get("pattern").and_then(Value::as_str).unwrap();
        assert!(decimal.contains("[1-9]"), "the rate is strictly positive");

        let embed = component("ResolveEmbedRequest");
        let url = string_branch(find_property(&embed, "url").expect("url"));
        assert!(url
            .get("pattern")
            .and_then(Value::as_str)
            .is_some_and(|pattern| pattern.starts_with("^https://")));

        let provider = component("CreateProviderRequest");
        let endpoint =
            string_branch(find_property(&provider, "oembed_endpoint").expect("oembed_endpoint"));
        assert!(
            endpoint
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.contains("url") && pattern.starts_with("^https://")),
            "oembed_endpoint pattern was {endpoint}"
        );
    }

    #[test]
    fn free_form_objects_publish_their_non_empty_rule() {
        for (schema, field) in NON_EMPTY_OBJECT_FIELDS {
            let schema = component(schema);
            let property = find_property(&schema, field)
                .unwrap_or_else(|| panic!("{schema:?} publishes {field}"));
            let property = if let Some(branch) = property
                .get("oneOf")
                .and_then(Value::as_array)
                .and_then(|branches| {
                    branches
                        .iter()
                        .find(|branch| branch.get("type").and_then(Value::as_str) == Some("object"))
                }) {
                branch
            } else {
                property
            };
            assert_eq!(
                property.get("minProperties").and_then(Value::as_u64),
                Some(1),
                "{field} may not be an empty object"
            );
        }
    }

    /// The branch of a (possibly nullable) property carrying `schema_type`.
    fn branch_of<'a>(property: &'a Value, schema_type: &str) -> &'a Value {
        let is_type = property.get("type").is_some_and(|kind| match kind {
            Value::String(kind) => kind == schema_type,
            Value::Array(kinds) => kinds.iter().any(|kind| kind.as_str() == Some(schema_type)),
            _ => false,
        });
        if is_type {
            return property;
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = property.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if branch.get("type").and_then(Value::as_str) == Some(schema_type) {
                        return branch;
                    }
                }
            }
        }
        property
    }

    #[test]
    fn refined_request_fields_publish_the_handler_rules() {
        let template = component("CreateImportTemplateRequest");
        let mapping = find_property(&template, "mapping").expect("mapping is published");
        let mapping = branch_of(mapping, "object");
        assert_eq!(
            mapping.get("minProperties").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            mapping
                .pointer("/additionalProperties/type")
                .and_then(Value::as_str),
            Some("string"),
            "a mapping value is a canonical column name"
        );
        assert_eq!(
            mapping
                .pointer("/propertyNames/minLength")
                .and_then(Value::as_u64),
            Some(1),
            "a mapping source may not be blank"
        );

        for schema in ["CreateLabelTemplateRequest", "PreviewLabelRequest"] {
            let schema = component(schema);
            let dpi = find_property(&schema, "dpi").expect("dpi is published");
            let dpi = branch_of(dpi, "integer");
            assert_eq!(
                dpi.get("enum"),
                Some(&serde_json::json!([203, 300, 600])),
                "dpi accepts only the three print resolutions"
            );
        }

        let provider = component("CreateProviderRequest");
        let hosts = find_property(&provider, "host_patterns").expect("host_patterns is published");
        let hosts = branch_of(hosts, "array");
        assert_eq!(
            hosts.pointer("/items/minLength").and_then(Value::as_u64),
            None,
            "a mixed list may keep a blank item"
        );
        assert!(
            hosts
                .pointer("/contains/pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.contains("u0085")),
            "at least one host must be non-blank"
        );

        let spec = component("ReportSpec");
        let measures = find_property(&spec, "measures").expect("measures is published");
        assert_eq!(
            measures.get("minItems").and_then(Value::as_u64),
            Some(1),
            "a report needs at least one measure"
        );

        let adjust = component("AdjustRequest");
        let delta = find_property(&adjust, "qty_milli").expect("qty_milli is published");
        assert_eq!(
            delta.get("not"),
            Some(&serde_json::json!({ "const": 0 })),
            "an adjustment of zero is refused"
        );
    }

    #[test]
    fn json_rows_shape_lives_in_the_json_branch() {
        let rows = component("RowsPayload");
        // The base property states no shape: with `format=csv` the handler
        // never reads `json_rows`, so a stray scalar is legal.
        let property = find_property(&rows, "json_rows").expect("json_rows is published");
        assert!(
            property.get("type").is_none(),
            "the base json_rows property leaves the shape to the format branch"
        );
        assert!(
            property.get("items").is_none(),
            "the base json_rows property publishes no row shape"
        );

        let branches = rows
            .get("oneOf")
            .and_then(Value::as_array)
            .expect("RowsPayload states the per-format requirement");
        assert_eq!(branches.len(), 2);
        let required = |branch: &Value| -> Vec<String> {
            branch
                .get("required")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(required(&branches[0]), vec!["format", "json_rows"]);
        assert_eq!(required(&branches[1]), vec!["format", "csv"]);

        let json_rows = branches[0]
            .pointer("/properties/json_rows")
            .expect("the JSON branch states the row shape");
        assert_eq!(
            json_rows.get("type").and_then(Value::as_str),
            Some("array"),
            "format=json takes an array of row objects"
        );
        assert_eq!(
            json_rows.pointer("/items/type").and_then(Value::as_str),
            Some("object")
        );
        let cells = json_rows
            .pointer("/items/additionalProperties/type")
            .and_then(Value::as_array)
            .expect("a JSON row cell is a scalar");
        for scalar in ["string", "number", "boolean", "null"] {
            assert!(
                cells.iter().any(|kind| kind.as_str() == Some(scalar)),
                "a row cell may be {scalar}"
            );
        }
        assert!(!cells.iter().any(|kind| kind.as_str() == Some("object")));
        assert!(
            branches[1].pointer("/properties/json_rows").is_none(),
            "the CSV branch leaves json_rows unconstrained"
        );
    }

    #[test]
    fn report_schedule_time_admits_the_parser_widths() {
        // `parse_time` reads `%H:%M` and `%H:%M:%S`, which take one- or
        // two-digit fields. The pattern must permit exactly those widths
        // while keeping each field in range.
        for schema in ["CreateReportScheduleRequest", "UpdateReportScheduleRequest"] {
            let schedule = component(schema);
            let time = string_branch(
                find_property(&schedule, "time_of_day").expect("time_of_day is published"),
            );
            let pattern = time
                .get("pattern")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{schema} publishes a time pattern"));
            assert!(
                pattern.contains("([01]?[0-9]|2[0-3])"),
                "{schema} hour: one or two digits, 0..=23: {pattern}"
            );
            assert!(
                pattern.contains(":[0-5]?[0-9]"),
                "{schema} minute: one or two digits, 0..=59: {pattern}"
            );
            assert!(
                pattern.contains("(:[0-5]?[0-9]|:60)?"),
                "{schema} second: optional, same width, Chrono's leap second: {pattern}"
            );
        }
    }
}

/// Contract tests for the rules the document states as operation preconditions
/// and for the sibling rules the conditional pass publishes.
#[cfg(test)]
mod precondition_tests {
    use super::*;
    use serde_json::Value;

    fn document() -> Value {
        openapi_json()
    }

    /// One operation object by its id, cloned so the caller owns it.
    fn operation(spec: &Value, id: &str) -> Value {
        let paths = spec["paths"].as_object().expect("the document has paths");
        for item in paths.values() {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if !matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
                ) {
                    continue;
                }
                if operation.get("operationId").and_then(Value::as_str) == Some(id) {
                    return operation.clone();
                }
            }
        }
        panic!("the document publishes operation {id}");
    }

    fn component(name: &str) -> Value {
        document()
            .pointer(&format!("/components/schemas/{name}"))
            .unwrap_or_else(|| panic!("schema {name} is published"))
            .clone()
    }

    /// The string branch of a possibly nullable property.
    fn string_branch<'a>(property: &'a Value, name: &str) -> &'a Value {
        if property.get("type").and_then(Value::as_str) == Some("string") {
            return property;
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = property.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if branch.get("type").and_then(Value::as_str) == Some("string") {
                        return branch;
                    }
                }
            }
        }
        panic!("{name} publishes a string branch")
    }

    /// A property may sit on the component, beside a flattened sibling
    /// (`allOf`), or inside a nullable branch (`oneOf`).
    fn find_property<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
        if let Some(property) = schema.pointer(&format!("/properties/{name}")) {
            return Some(property);
        }
        for key in ["allOf", "oneOf", "anyOf"] {
            if let Some(branches) = schema.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if let Some(property) = find_property(branch, name) {
                        return Some(property);
                    }
                }
            }
        }
        None
    }

    fn published_preconditions(spec: &Value) -> Vec<(String, Value)> {
        let mut found = Vec::new();
        let paths = spec["paths"].as_object().expect("the document has paths");
        for item in paths.values() {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if !matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
                ) {
                    continue;
                }
                let Some(entry) = operation.get("x-marula-preconditions") else {
                    continue;
                };
                let id = operation
                    .get("operationId")
                    .and_then(Value::as_str)
                    .expect("an operation carries an id")
                    .to_string();
                found.push((id, entry.clone()));
            }
        }
        found
    }

    /// The `if`/`then` clause whose condition pins `property` to `value`.
    fn condition<'a>(schema: &'a Value, property: &str, value: &str) -> Option<&'a Value> {
        schema
            .get("allOf")
            .and_then(Value::as_array)
            .and_then(|clauses| {
                clauses.iter().find(|clause| {
                    clause
                        .pointer(&format!("/if/properties/{property}/const"))
                        .and_then(Value::as_str)
                        == Some(value)
                })
            })
    }

    /// True when the clause's `then` requires `field`.
    fn requires(clause: &Value, field: &str) -> bool {
        clause
            .pointer("/then/required")
            .and_then(Value::as_array)
            .is_some_and(|required| required.iter().any(|name| name.as_str() == Some(field)))
    }

    #[test]
    fn every_precondition_is_published_and_documents_its_status() {
        let spec = document();
        let published = published_preconditions(&spec);
        assert!(!published.is_empty(), "the table publishes preconditions");

        let table: Vec<&str> = PRECONDITIONS
            .iter()
            .map(|precondition| precondition.operation)
            .collect();
        for (id, entries) in &published {
            assert!(
                table.contains(&id.as_str()),
                "{id} carries an extension no table entry publishes"
            );
            let entries = entries.as_array().expect("the extension is an array");
            assert!(!entries.is_empty(), "{id} has at least one precondition");
            let responses = operation(&spec, id)["responses"]
                .as_object()
                .expect("the operation documents its responses")
                .clone();
            for entry in entries {
                let kind = entry["kind"].as_str().expect("a precondition names a kind");
                assert!(
                    [
                        "server_state",
                        "cross_field",
                        "closed_vocabulary",
                        "remote_content",
                        "byte_length"
                    ]
                    .contains(&kind),
                    "{id} uses a known precondition kind, got {kind}"
                );
                let rule = entry["rule"]
                    .as_str()
                    .expect("a precondition states a rule");
                assert!(!rule.trim().is_empty(), "{id} states a rule");
                let status = entry["status"]
                    .as_u64()
                    .expect("a precondition names a status");
                assert!(
                    responses.contains_key(&status.to_string()),
                    "{id} documents the {status} its precondition answers"
                );
            }
        }

        for precondition in PRECONDITIONS {
            assert!(
                published
                    .iter()
                    .any(|(id, _)| id.as_str() == precondition.operation),
                "{} is in the table but not in the document",
                precondition.operation
            );
        }
    }

    #[test]
    fn the_widened_sweeps_operations_publish_a_precondition() {
        let spec = document();
        for id in [
            // residuals #237 recorded
            "api_keys_create",
            "agent_proposals_create",
            "fx_rates_record",
            "imports_create_template",
            "kb_resolve_embed",
            "label_templates_create",
            "label_templates_preview",
            // tail from the wider budget
            "handlers_register",
            "connectors_test",
            "sign_off_consents_create",
            "plugin_distribution_stage_registry",
            "plugin_distribution_stage_skill",
            "report_definitions_create",
            "report_schedules_create",
            "report_run_spec",
            "secrets_share_links_claim",
            "sla_calendars_create",
            "templates_create",
            "tool_kits_create",
            // the widened sweep's residuals
            "accounting_tax_mappings_upsert",
            "capability_defaults_put",
            "email_inbound_settings_put",
            "email_outbound_settings_put",
            "notification_org_defaults_put",
            "notification_prefs_update",
            "org_users_invite",
            "webhooks_create",
            "webhooks_update",
            "workflow_author",
            "workflow_documents_create",
            "settings_ai_decision_config_put",
            "settings_ai_grant_put",
            "day_pack_rule_create",
            "config_items_upsert_precedence",
        ] {
            let published = operation(&spec, id);
            assert!(
                published.get("x-marula-preconditions").is_some(),
                "{id} states the rule its schema cannot"
            );
        }
    }

    #[test]
    fn the_flat_type_body_has_no_parent() {
        let spec = document();
        let flat = component("CreateTaxonomyTypeRequest");
        assert_eq!(
            find_property(&flat, "parent_id")
                .and_then(|parent| parent.get("type"))
                .and_then(Value::as_str),
            Some("null"),
            "a type body accepts only a null parent"
        );
        let type_operation = operation(&spec, "taxonomy_create_type");
        let reference = type_operation
            .pointer("/requestBody/content/application~1json/schema/$ref")
            .and_then(Value::as_str);
        assert_eq!(
            reference,
            Some("#/components/schemas/CreateTaxonomyTypeRequest"),
            "the type operation points at its own body"
        );
        assert!(
            find_property(&component("CreateTaxonomyNodeRequest"), "parent_id").is_some(),
            "the category body keeps the parent"
        );
    }

    #[test]
    fn sibling_rules_are_published_as_conditions() {
        let key = component("CreateApiKeyRequest");
        assert!(
            key.pointer("/properties/scopes/items/enum")
                .and_then(Value::as_array)
                .is_some_and(|names| !names.is_empty()),
            "the scope vocabulary is published on the items"
        );
        let clauses = key
            .get("allOf")
            .and_then(Value::as_array)
            .expect("the api-key conditions are published");
        assert!(
            clauses.iter().any(|clause| clause
                .pointer("/then/properties/scopes/minItems")
                .and_then(Value::as_u64)
                == Some(1)),
            "a plain key needs a scope"
        );
        assert!(
            clauses.iter().any(|clause| clause
                .pointer("/then/properties/scopes/maxItems")
                .and_then(Value::as_u64)
                == Some(0)),
            "a service-account key sends none"
        );

        let decision = component("BulkDecisionRequest");
        assert_eq!(
            decision
                .pointer("/properties/decision/pattern")
                .and_then(Value::as_str),
            Some("^(approve|reject)$")
        );
        assert!(
            string_branch(
                decision
                    .get("properties")
                    .and_then(|p| p.get("reason_code"))
                    .expect("reason_code"),
                "reason_code"
            )
            .get("pattern")
            .and_then(Value::as_str)
            .is_some_and(|pattern| pattern.contains("missing_notes")),
            "the reason vocabulary is published"
        );
        let reject = condition(&decision, "decision", "reject").expect("a rejection condition");
        assert!(
            requires(reject, "reason_code"),
            "a rejection names its reason"
        );
        let approve = condition(&decision, "decision", "approve").expect("an approval condition");
        assert_eq!(
            approve
                .pointer("/then/properties/reason_code/type")
                .and_then(Value::as_str),
            Some("null"),
            "an approval carries no reason"
        );

        for schema in ["CreateReportScheduleRequest", "UpdateReportScheduleRequest"] {
            let schedule = component(schema);
            let weekly = condition(&schedule, "cadence", "weekly")
                .unwrap_or_else(|| panic!("{schema} states the weekly shape"));
            assert!(requires(weekly, "day_of_week"));
            let monthly = condition(&schedule, "cadence", "monthly")
                .unwrap_or_else(|| panic!("{schema} states the monthly shape"));
            assert!(requires(monthly, "day_of_month"));
        }

        for schema in ["CreateLabelTemplateRequest", "PreviewLabelRequest"] {
            let label = component(schema);
            assert_eq!(
                find_property(&label, "fields")
                    .and_then(|fields| fields.get("uniqueItems"))
                    .and_then(Value::as_bool),
                Some(true),
                "{schema} prints a field line once"
            );
            let custom = condition(&label, "size_preset", "custom")
                .unwrap_or_else(|| panic!("{schema} states the custom size"));
            assert!(requires(custom, "width_mm") && requires(custom, "height_mm"));
            assert_eq!(
                custom
                    .pointer("/then/properties/width_mm/minimum")
                    .and_then(Value::as_f64),
                Some(10.0)
            );
            assert_eq!(
                custom
                    .pointer("/then/properties/height_mm/maximum")
                    .and_then(Value::as_f64),
                Some(300.0)
            );
        }

        let skill = component("StageSkillRequest");
        let manual =
            condition(&skill, "source_kind", "manual_upload").expect("a manual upload condition");
        assert!(
            requires(manual, "manifest"),
            "a manual upload carries its manifest"
        );
        let community = condition(&skill, "source_kind", "skill_community")
            .expect("a community pull condition");
        assert!(
            community
                .pointer("/then/properties/source_url/pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.contains("[Hh][Tt][Tt][Pp][Ss]://")),
            "a community pull is fetched over https, whatever the scheme case"
        );

        let proposal = component("CreateProposalRequest");
        let update = proposal
            .get("allOf")
            .and_then(Value::as_array)
            .and_then(|clauses| {
                clauses
                    .iter()
                    .find(|clause| clause.pointer("/if/properties/op/pattern").is_some())
            })
            .expect("an update-proposal condition");
        assert!(
            requires(update, "entity_id"),
            "an update proposal names the row it changes"
        );
    }

    #[test]
    fn the_tail_request_bounds_are_published() {
        let checkout = component("CreateCheckoutRequest");
        assert_eq!(
            find_property(&checkout, "due_at")
                .and_then(|due_at| due_at.get("format"))
                .and_then(Value::as_str),
            Some("date-time"),
            "due_at is an RFC 3339 instant, not an unconstrained string"
        );

        let kit = component("CreateKitRequest");
        assert!(
            find_property(&kit, "name")
                .and_then(|name| name.get("pattern"))
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.contains("{0,198}")),
            "the kit name is trimmed and bounded at 200 characters"
        );
        assert_eq!(
            string_branch(find_property(&kit, "note").expect("note"), "note")
                .get("maxLength")
                .and_then(Value::as_u64),
            Some(500)
        );

        let token = component("ClaimShareLinkRequest");
        let pattern = find_property(&token, "token")
            .and_then(|token| token.get("pattern"))
            .and_then(Value::as_str);
        assert!(
            pattern.is_some_and(|pattern| pattern.contains("{0,126}")),
            "the claim token is bounded at 128 trimmed characters: {pattern:?}"
        );

        for schema in [
            "CreateReportDefinitionRequest",
            "UpdateReportDefinitionRequest",
        ] {
            let field = component(schema);
            let description = string_branch(
                find_property(&field, "description").expect("description"),
                "description",
            );
            assert_eq!(
                description.get("maxLength").and_then(Value::as_u64),
                Some(2000),
                "{schema} publishes the description bound"
            );
        }

        let template = component("RosterTemplateCreateRequest");
        for (property, expected) in [
            (
                "kind",
                "(ticket|note|email|kb|quote_invoice|project|workflow)",
            ),
            ("slug", "{0,63}"),
            ("body", "{0,63998}"),
        ] {
            let pattern = find_property(&template, property)
                .and_then(|field| field.get("pattern"))
                .and_then(Value::as_str);
            assert!(
                pattern.is_some_and(|pattern| pattern.contains(expected)),
                "CreateTemplateRequest.{property} states its rule: {pattern:?}"
            );
        }
        let body = find_property(&template, "body").expect("body");
        assert_eq!(
            body.get("maxLength").and_then(Value::as_u64),
            Some(64_000),
            "the raw body is bounded where the handler counts it"
        );
        assert!(
            find_property(&template, "name")
                .and_then(|name| name.get("maxLength"))
                .is_none(),
            "create trims the name before counting, so the raw name is unbounded"
        );
        let html = string_branch(find_property(&template, "html").expect("html"), "html");
        assert_eq!(html.get("maxLength").and_then(Value::as_u64), Some(64_000));

        let update = component("UpdateTemplateRequest");
        for (field, limit) in [("body", 64_000), ("name", 128)] {
            assert_eq!(
                string_branch(
                    find_property(&update, field).unwrap_or_else(|| panic!("{field} is published")),
                    field,
                )
                .get("maxLength")
                .and_then(Value::as_u64),
                Some(limit),
                "the PATCH {field} bounds the raw string the handler counts"
            );
        }

        let variable = component("TemplateVariableView");
        let label = find_property(&variable, "label").expect("label");
        assert!(
            label
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.contains("{0,126}")),
            "a variable label is trimmed and bounded"
        );
        assert_eq!(
            label.get("maxLength").and_then(Value::as_u64),
            Some(128),
            "the raw label is bounded where the handler counts it"
        );
    }

    #[test]
    fn the_reachable_statuses_are_documented() {
        let spec = document();
        for id in ["timers_pause", "timers_resume", "stock_transfer"] {
            let published = operation(&spec, id);
            assert!(
                published.pointer("/responses/404").is_some(),
                "{id} documents the 404 a missing row answers"
            );
        }
    }
}

/// Contract tests for the status a missing row answers.
///
/// Every operation whose path carries a UUID names a row. A request for a row
/// that does not exist is a `404`, and a generated client can only branch on
/// it when the document lists it. The table below is the only way an operation
/// avoids the rule, and each entry states why the route cannot answer `404`.
/// It holds one entry: the chat turn route's session id is a client-chosen
/// conversation key, not a stored row.
#[cfg(test)]
mod not_found_tests {
    use super::*;
    use serde_json::Value;

    /// Operations allowed to omit `404`, with the reason. One entry: the chat
    /// turn route's session id is a client-chosen conversation key, not a
    /// stored row, so there is no absent resource to report.
    ///
    /// An entry is justified only for a route that is a collection or a true
    /// upsert with no row to miss. A route that names a resource belongs in a
    /// handler fix, not here: a table entry for a missing row hides the gap
    /// the rule exists to expose.
    const EXCEPTIONS: [(&str, &str); 1] = [(
        "chat_runner_turn_post",
        "the chat session id is a client-borne conversation key; the runner \
         starts a session from the turn itself and stores no session row",
    )];

    fn document() -> Value {
        openapi_json()
    }

    fn operations(spec: &Value) -> Vec<(String, String, Value)> {
        let mut found = Vec::new();
        let paths = spec["paths"].as_object().expect("the document has paths");
        for (path, item) in paths {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
                ) {
                    found.push((path.clone(), method.clone(), operation.clone()));
                }
            }
        }
        found
    }

    /// True when the operation takes a UUID path parameter.
    ///
    /// The document expresses the shape two ways: an inline schema with
    /// `format: uuid`, or a `$ref` to a component whose name ends in `Uuid`.
    /// Both are read here, because a scan that knows only one undercounts.
    fn has_uuid_path_parameter(operation: &Value) -> bool {
        operation
            .get("parameters")
            .and_then(Value::as_array)
            .is_some_and(|parameters| {
                parameters.iter().any(|parameter| {
                    if parameter.get("in").and_then(Value::as_str) != Some("path") {
                        return false;
                    }
                    let schema = parameter.get("schema").unwrap_or(&Value::Null);
                    schema.get("format").and_then(Value::as_str) == Some("uuid")
                        || schema
                            .get("$ref")
                            .and_then(Value::as_str)
                            .is_some_and(|reference| reference.ends_with("Uuid"))
                })
            })
    }

    fn operation_id(operation: &Value) -> &str {
        operation
            .get("operationId")
            .and_then(Value::as_str)
            .expect("an operation carries an id")
    }

    fn documents_not_found(operation: &Value) -> bool {
        operation.pointer("/responses/404").is_some()
    }

    #[test]
    fn every_uuid_path_operation_documents_not_found() {
        let spec = document();
        let mut scanned = 0usize;
        let mut missing = Vec::new();
        for (path, method, operation) in operations(&spec) {
            if !has_uuid_path_parameter(&operation) {
                continue;
            }
            scanned += 1;
            let id = operation_id(&operation);
            if documents_not_found(&operation) {
                continue;
            }
            if EXCEPTIONS
                .iter()
                .any(|(exception, reason)| *exception == id && !reason.trim().is_empty())
            {
                continue;
            }
            missing.push(format!("{method} {path} {id}"));
        }

        // The scan reads the shape the document actually uses. A sample that
        // names a ticket by UUID and answers 404 for a missing one proves both
        // detection and the response lookup before the count is trusted.
        assert!(
            scanned > 500,
            "the scan found {scanned} UUID path operations; \
             the document publishes more than five hundred"
        );
        let sample = operations(&spec)
            .into_iter()
            .find(|(_, _, operation)| operation_id(operation) == "tickets_get_one")
            .map(|(_, _, operation)| operation)
            .expect("tickets_get_one is published");
        assert!(
            has_uuid_path_parameter(&sample),
            "the scan sees tickets_get_one's UUID path parameter"
        );
        assert!(
            documents_not_found(&sample),
            "tickets_get_one documents the 404 a missing ticket answers"
        );

        assert!(
            missing.is_empty(),
            "{} of {scanned} UUID path operations document no 404:\n{}",
            missing.len(),
            missing.join("\n")
        );
    }

    #[test]
    fn the_exception_table_names_only_flagged_operations() {
        let spec = document();
        let mut seen = std::collections::HashSet::new();
        for (id, reason) in EXCEPTIONS {
            assert!(
                !reason.trim().is_empty(),
                "{id} is in the exception table without a reason"
            );
            assert!(
                seen.insert(id),
                "{id} is listed twice in the exception table"
            );
            let operation = operations(&spec)
                .into_iter()
                .find(|(_, _, operation)| operation_id(operation) == id)
                .map(|(_, _, operation)| operation)
                .unwrap_or_else(|| {
                    panic!("{id} is in the exception table but not in the document")
                });
            assert!(
                has_uuid_path_parameter(&operation),
                "{id} is in the exception table but takes no UUID path parameter"
            );
            assert!(
                !documents_not_found(&operation),
                "{id} documents a 404, so its exception entry is dead"
            );
        }
    }
}

/// The published contract names no internal plan.
///
/// The document is served at `/openapi.json`, committed as the SDK and fixture
/// pins, and rendered into `docs/site/reference/api.md`. Whatever a doc comment
/// says about waves, lanes, prompts or claims gaps therefore reaches a user,
/// and the public repository carries no build tracker. The table below is the
/// only way published text avoids the rule; an entry names what owns the text
/// and why the label has to stay.
#[cfg(test)]
mod internal_label_tests {
    use super::*;
    use serde_json::Value;

    /// Published text allowed to carry an internal label, with the reason.
    ///
    /// An entry names what owns the text: `operation <operationId>` for text
    /// under one operation, `components/<kind>/<name>` for a shared schema,
    /// parameter, response or request body, `tag <name>` for a tag, and
    /// `document/<root key>` for document-level text. An entry whose owner
    /// publishes no label fails the second test, so a stale entry cannot
    /// outlive the text that justified it.
    const EXCEPTIONS: [(&str, &str); 0] = [];

    /// One string the document publishes, with the key that owns it.
    struct Published {
        owner: String,
        text: String,
    }

    fn document() -> Value {
        openapi_json()
    }

    /// Every string the document publishes, with its owner.
    ///
    /// The walk follows the document's structure instead of a list of places to
    /// look, so an operation summary, a parameter description, a schema
    /// description, a tag and any subtree a later producer adds are all read
    /// without this scan being told about them.
    fn published_text(spec: &Value) -> Vec<Published> {
        let mut published = Vec::new();
        for (path, item) in spec["paths"].as_object().into_iter().flatten() {
            for (method, operation) in item.as_object().into_iter().flatten() {
                let owner = if matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
                ) {
                    let id = operation
                        .get("operationId")
                        .and_then(Value::as_str)
                        .unwrap_or(method);
                    format!("operation {id}")
                } else {
                    format!("path {path}")
                };
                collect(operation, owner, &mut published);
            }
        }
        for (kind, group) in spec["components"].as_object().into_iter().flatten() {
            for (name, component) in group.as_object().into_iter().flatten() {
                collect(
                    component,
                    format!("components/{kind}/{name}"),
                    &mut published,
                );
            }
        }
        for tag in spec["tags"].as_array().into_iter().flatten() {
            let name = tag.get("name").and_then(Value::as_str).unwrap_or("?");
            collect(tag, format!("tag {name}"), &mut published);
        }
        for (key, value) in spec.as_object().into_iter().flatten() {
            if matches!(key.as_str(), "paths" | "components" | "tags") {
                continue;
            }
            collect(value, format!("document/{key}"), &mut published);
        }
        published
    }

    fn collect(value: &Value, owner: String, published: &mut Vec<Published>) {
        match value {
            Value::String(text) => published.push(Published {
                owner,
                text: text.clone(),
            }),
            Value::Object(map) => {
                for child in map.values() {
                    collect(child, owner.clone(), published);
                }
            }
            Value::Array(items) => {
                for child in items {
                    collect(child, owner.clone(), published);
                }
            }
            _ => {}
        }
    }

    /// True when the character counts as a word character to `\b`.
    fn is_word(ch: char) -> bool {
        ch.is_alphanumeric() || ch == '_'
    }

    fn at_word_boundary(text: &str, start: usize, end: usize) -> bool {
        text[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !is_word(ch))
            && text[end..].chars().next().is_none_or(|ch| !is_word(ch))
    }

    /// The digit run starting at `start`, as a byte length.
    fn digit_run(text: &str, start: usize) -> usize {
        let rest = &text[start..];
        rest.len()
            - rest
                .trim_start_matches(|ch: char| ch.is_ascii_digit())
                .len()
    }

    /// The internal label `text` carries, if any.
    ///
    /// The rule is `\b(Wave-?\d+|lane-\d+|BUILD-PROMPT|claims-gap)\b`, written
    /// out instead of compiled: four literal needles do not justify a regex
    /// dependency in a crate that only reads the document here.
    fn label_in(text: &str) -> Option<String> {
        for (start, _) in text.match_indices("Wave") {
            let mut end = start + "Wave".len();
            // Both separators the document can carry: `Wave-9` is what a doc
            // comment holds, and `Wave 9` survives where the scrubber cannot
            // reach. strip_build_history rewrites strings under `description`
            // and `summary` only, so an example value keeps the space form.
            if text[end..].starts_with('-') || text[end..].starts_with(' ') {
                end += 1;
            }
            let digits = digit_run(text, end);
            if digits == 0 {
                continue;
            }
            end += digits;
            if at_word_boundary(text, start, end) {
                return Some(text[start..end].to_string());
            }
        }
        for needle in ["lane-", "BUILD-PROMPT", "claims-gap"] {
            for (start, _) in text.match_indices(needle) {
                let mut end = start + needle.len();
                if needle.ends_with('-') {
                    let digits = digit_run(text, end);
                    if digits == 0 {
                        continue;
                    }
                    end += digits;
                }
                if at_word_boundary(text, start, end) {
                    return Some(text[start..end].to_string());
                }
            }
        }
        None
    }

    #[test]
    fn the_published_text_names_no_internal_plan() {
        let spec = document();
        let published = published_text(&spec);
        let mut found = Vec::new();
        for entry in &published {
            let Some(label) = label_in(&entry.text) else {
                continue;
            };
            if EXCEPTIONS
                .iter()
                .any(|(owner, reason)| *owner == entry.owner.as_str() && !reason.trim().is_empty())
            {
                continue;
            }
            found.push(format!("{} carries `{label}`: {}", entry.owner, entry.text));
        }

        // The scan reads the document's own text rather than a fixture or a
        // hand list, so it proves its reach before its verdict: one known
        // operation is present, and the count covers the whole tree.
        assert!(
            published
                .iter()
                .any(|entry| entry.owner == "operation accounting_ledger_read"),
            "the scan reaches the operation summaries"
        );
        assert!(
            published.len() > 30_000,
            "the scan read {} published strings; the document carries tens of thousands",
            published.len()
        );
        assert!(
            found.is_empty(),
            "{} published strings carry an internal label:\n{}",
            found.len(),
            found.join("\n")
        );
    }

    #[test]
    fn the_matcher_reads_every_label_and_ignores_a_near_miss() {
        // A matcher that quietly stopped matching would let the guard above
        // pass on a document full of labels, and a scan that cannot detect is
        // worse than no scan. Each needle is proved against the rule here.
        for label in [
            "the Wave-9 invoice run",
            "a Wave9 invoice run",
            // The space form reaches the document through any string the
            // scrubber does not own, an example value above all others.
            "the Wave 9 invoice run",
            "the lane-1 movement ledger",
            "the BUILD-PROMPT v1 fixture",
            "a claims-gap note",
        ] {
            assert!(label_in(label).is_some(), "{label} carries a label");
        }
        for near in [
            // The boundary the rule names: a label glued to a word, or missing
            // its digits, is a different string.
            "a microWave-9 part",
            "the Wave- run",
            "the lane-x share",
            "two BUILD-PROMPTS",
            "a claim-gap note",
        ] {
            assert!(label_in(near).is_none(), "{near} is not a label");
        }
    }

    #[test]
    fn the_scan_reaches_a_string_outside_a_description() {
        // The scrubber owns `description` and `summary` and nothing else, so a
        // label written into an example value publishes untouched. The walk
        // reads every string in the document, not those two keys.
        let spec = serde_json::json!({
            "paths": {
                "/api/v1/example": {
                    "get": {
                        "operationId": "example_get",
                        "responses": {
                            "200": {
                                "content": {
                                    "application/json": {
                                        "example": {"note": "the Wave 9 run"}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let published = published_text(&spec);
        assert!(
            published
                .iter()
                .any(|entry| entry.owner == "operation example_get"
                    && label_in(&entry.text).is_some()),
            "an example value is read and its label matched"
        );
    }

    #[test]
    fn the_exception_table_names_only_live_labels() {
        let spec = document();
        let published = published_text(&spec);
        let mut seen = std::collections::HashSet::new();
        for (owner, reason) in EXCEPTIONS {
            assert!(
                !reason.trim().is_empty(),
                "{owner} is in the exception table without a reason"
            );
            assert!(
                seen.insert(owner),
                "{owner} is listed twice in the exception table"
            );
            let live = published
                .iter()
                .any(|entry| entry.owner.as_str() == owner && label_in(&entry.text).is_some());
            assert!(
                live,
                "{owner} is in the exception table but publishes no internal label"
            );
        }
    }
}

/// The document's own shape guarantees: one component per name, a response
/// that names the schema it returns, and the statuses a gated write can
/// answer.
#[cfg(test)]
mod contract_shape_tests {
    use super::*;
    use serde_json::Value;

    fn document() -> Value {
        openapi_json()
    }

    fn operation(spec: &Value, id: &str) -> Value {
        let paths = spec["paths"].as_object().expect("the document has paths");
        for item in paths.values() {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if !matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "patch" | "delete" | "options" | "head" | "trace"
                ) {
                    continue;
                }
                if operation.get("operationId").and_then(Value::as_str) == Some(id) {
                    return operation.clone();
                }
            }
        }
        panic!("the document publishes operation {id}");
    }

    fn component(spec: &Value, name: &str) -> Value {
        spec.pointer(&format!("/components/schemas/{name}"))
            .unwrap_or_else(|| panic!("schema {name} is published"))
            .clone()
    }

    fn find_property<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
        if let Some(property) = schema.pointer(&format!("/properties/{name}")) {
            return Some(property);
        }
        for key in ["allOf", "oneOf", "anyOf"] {
            if let Some(branches) = schema.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if let Some(property) = find_property(branch, name) {
                        return Some(property);
                    }
                }
            }
        }
        None
    }

    fn string_branch<'a>(property: &'a Value, name: &str) -> &'a Value {
        if property.get("type").and_then(Value::as_str) == Some("string") {
            return property;
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(branches) = property.get(key).and_then(Value::as_array) {
                for branch in branches {
                    if branch.get("type").and_then(Value::as_str) == Some("string") {
                        return branch;
                    }
                }
            }
        }
        panic!("{name} publishes a string branch");
    }

    /// `POST /api/templates` returned the project-blueprint schema because two
    /// `TemplateMutationResponse` types collided on one component name, and
    /// the last definition won. Each response now names its own type, so the
    /// admin route publishes the ticket template it actually returns.
    #[test]
    fn the_admin_template_response_is_the_ticket_template() {
        let spec = document();
        let response = operation(&spec, "templates_create");
        assert_eq!(
            response.pointer("/responses/200/content/application~1json/schema/$ref"),
            Some(&Value::from(
                "#/components/schemas/RosterTemplateMutationResponse"
            ))
        );
        let admin = component(&spec, "RosterTemplateMutationResponse");
        let required = admin
            .pointer("/allOf/0/$ref")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert_eq!(required, "#/components/schemas/TemplateView");

        let project = operation(&spec, "project_templates_create");
        assert_eq!(
            project.pointer("/responses/200/content/application~1json/schema/$ref"),
            Some(&Value::from(
                "#/components/schemas/TemplateMutationResponse"
            ))
        );
        // The published name keeps the shape it always had: the project
        // blueprint. Renaming it would break every generated client.
        let blueprint = component(&spec, "TemplateMutationResponse");
        assert_eq!(
            blueprint.pointer("/allOf/0/$ref").and_then(Value::as_str),
            Some("#/components/schemas/ProjectTemplate")
        );
    }

    /// A body that carries `idempotency_key` rides the instant-first claim and
    /// can answer 409 for a reused key or a stale version. The document used
    /// to promise neither, so every such write reported an undocumented
    /// status.
    #[test]
    fn a_gated_mutation_documents_its_conflicts() {
        let spec = document();
        for id in [
            "ai_my_credential_put",
            "ai_my_pick_put",
            "fx_rates_record",
            "org_users_invite",
            "settings_ai_decision_features_put",
            "vendors_create",
        ] {
            let published = operation(&spec, id);
            assert!(
                published.pointer("/responses/409").is_some(),
                "{id} documents the conflict its idempotency claim can answer"
            );
        }
        // A body with no claim never reaches that branch, so it gains nothing.
        let ungated = operation(&spec, "api_keys_create");
        assert!(
            ungated.pointer("/responses/409").is_some(),
            "api_keys_create documents the unique-hash conflict it can answer"
        );
    }

    /// `PutPodVisibilityRequest.config` is a `Value`: the derive publishes no
    /// shape, so the document states the matrix the validator enforces.
    #[test]
    fn the_pod_visibility_matrix_publishes_its_shape() {
        let spec = document();
        let schema = component(&spec, "PutPodVisibilityRequest");
        let config = find_property(&schema, "config").expect("config is published");
        assert_eq!(config.get("type").and_then(Value::as_str), Some("object"));
        assert_eq!(
            config.get("maxProperties").and_then(Value::as_u64),
            Some(64)
        );
        assert!(
            config
                .pointer("/additionalProperties/propertyNames/enum")
                .is_some(),
            "the RBAC level vocabulary is published"
        );
        assert_eq!(
            config
                .pointer("/additionalProperties/additionalProperties/type")
                .and_then(Value::as_str),
            Some("boolean")
        );
    }

    /// Each rule below is one the handler enforces with a 422 that the sweep
    /// kept reporting as a schema-valid request being refused.
    #[test]
    fn the_request_schemas_state_the_rules_the_handlers_apply() {
        let spec = document();
        let dedupe = component(&spec, "DedupeWorkflowRequest");
        assert_eq!(
            find_property(&dedupe, "mode")
                .and_then(|mode| mode.get("enum"))
                .cloned(),
            Some(serde_json::json!(["report_only", "auto_merge"]))
        );

        let transport = component(&spec, "PutTransportCredentialsRequest");
        assert_eq!(
            find_property(&transport, "transport")
                .and_then(|field| field.get("enum"))
                .cloned(),
            Some(serde_json::json!(["postmark", "smtp", "ses"]))
        );

        let outbound = component(&spec, "PutOutboundSettingsRequest");
        let port = find_property(&outbound, "smtp_port").expect("smtp_port");
        let port = port
            .get("oneOf")
            .and_then(Value::as_array)
            .and_then(|branches| {
                branches
                    .iter()
                    .find(|branch| branch.get("type").and_then(Value::as_str) == Some("integer"))
            })
            .expect("smtp_port publishes its integer branch");
        assert_eq!(port.get("minimum").and_then(Value::as_i64), Some(1));
        assert_eq!(port.get("maximum").and_then(Value::as_i64), Some(65535));

        let preferences = component(&spec, "UpdatePreferenceRequest");
        let quiet = string_branch(
            find_property(&preferences, "quiet_from").expect("quiet_from"),
            "quiet_from",
        );
        assert!(
            quiet
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.contains("[0-5][0-9]")),
            "a quiet-hours bound publishes its HH:MM shape"
        );

        // A trimmed-and-required string is "contains a character that is not
        // padding": both halves are published, because `minLength` alone would
        // admit a single space and the class alone would not say where content
        // begins.
        let document_body = component(&spec, "CreateWorkflowDocumentRequest");
        let name = find_property(&document_body, "name").expect("name");
        assert_eq!(name.get("minLength").and_then(Value::as_u64), Some(1));
        assert!(
            name.get("pattern")
                .and_then(Value::as_str)
                .is_some_and(|pattern| pattern.starts_with('^') && pattern.ends_with('$')),
            "a required name publishes the trim rule the handler applies"
        );
    }

    /// The settings write is one key and its value, and the registry knows
    /// both the key set per scope and each value's shape. The two routes take
    /// different key sets, so each names its own body.
    #[test]
    fn each_settings_write_publishes_its_scope_vocabulary() {
        let spec = document();

        let org_body = operation(&spec, "settings_org_put");
        assert_eq!(
            org_body.pointer("/requestBody/content/application~1json/schema/$ref"),
            Some(&Value::from("#/components/schemas/UpdateSettingRequest"))
        );
        let user_body = operation(&spec, "settings_user_put");
        assert_eq!(
            user_body.pointer("/requestBody/content/application~1json/schema/$ref"),
            Some(&Value::from(
                "#/components/schemas/UpdateUserSettingRequest"
            ))
        );

        let org = component(&spec, "UpdateSettingRequest");
        let org_keys = org
            .pointer("/properties/key/enum")
            .and_then(Value::as_array)
            .expect("the org key vocabulary is published");
        assert!(
            org_keys.iter().any(|key| key == "general.eod_hour"),
            "an org-scope key is published"
        );
        assert!(
            !org_keys.iter().any(|key| key == "email.digest"),
            "a user-scope key is not offered to the org route"
        );

        let user = component(&spec, "UpdateUserSettingRequest");
        let user_keys = user
            .pointer("/properties/key/enum")
            .and_then(Value::as_array)
            .expect("the user key vocabulary is published");
        assert!(
            user_keys.iter().any(|key| key == "email.digest"),
            "a user-scope key is published"
        );

        // The value's shape follows the key: an enumeration names its options,
        // an integer states its bounds.
        let clauses = org
            .get("allOf")
            .and_then(Value::as_array)
            .expect("one clause per declared key");
        assert_eq!(clauses.len(), org_keys.len());
        let eod = clauses
            .iter()
            .find(|clause| {
                clause.pointer("/if/properties/key/const") == Some(&Value::from("general.eod_hour"))
            })
            .expect("the eod-hour clause is published");
        assert_eq!(
            eod.pointer("/then/properties/value/minimum")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            eod.pointer("/then/properties/value/maximum")
                .and_then(Value::as_u64),
            Some(23)
        );

        // An appearance key accepts a preset or an installed theme pack; a
        // closed enum alone would refuse the appearance editor's own save.
        let theme = clauses
            .iter()
            .find(|clause| {
                clause.pointer("/if/properties/key/const") == Some(&Value::from("appearance.theme"))
            })
            .expect("the theme clause is published");
        assert!(
            theme
                .pointer("/then/properties/value/oneOf")
                .and_then(Value::as_array)
                .is_some_and(|branches| branches.len() == 2),
            "an appearance key publishes its preset list and the theme-pack shape"
        );
    }

    /// A day-pack rule adds an item or a kit, and the kind decides which id is
    /// required.
    #[test]
    fn a_day_pack_rule_states_what_its_target_kind_needs() {
        let spec = document();
        let body = component(&spec, "CreateDayPackRuleRequest");
        assert_eq!(
            find_property(&body, "scope_kind")
                .and_then(|field| field.get("enum"))
                .cloned(),
            Some(serde_json::json!([
                "ticket_type",
                "ticket_category",
                "board"
            ]))
        );
        let clauses = body
            .get("allOf")
            .and_then(Value::as_array)
            .expect("the target-kind clauses are published");
        let requires = |kind: &str, field: &str| {
            clauses.iter().any(|clause| {
                clause.get("if")
                    == Some(&serde_json::json!({
                        "required": ["target_kind"],
                        "properties": { "target_kind": { "const": kind } }
                    }))
                    && clause
                        .pointer("/then/required")
                        .and_then(Value::as_array)
                        .is_some_and(|required| {
                            required.iter().any(|name| name.as_str() == Some(field))
                        })
            })
        };
        assert!(requires("item", "stock_item_id"));
        assert!(requires("kit", "kit_id"));
    }

    /// Two `ToSchema` types with one name collapse into one component, and the
    /// loser is silently dropped. utoipa offers no runtime check, so this
    /// reads the source: every derived schema type, with `schema(as = ...)`
    /// honoured, must have a name to itself.
    #[test]
    fn no_two_schema_types_share_a_name() {
        use std::collections::BTreeMap;
        use std::path::{Path, PathBuf};

        fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        assert!(!files.is_empty(), "the crate source is readable");

        let mut owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                let declaration = trimmed
                    .strip_prefix("pub struct ")
                    .or_else(|| trimmed.strip_prefix("pub enum "));
                let Some(declaration) = declaration else {
                    continue;
                };
                let name: String = declaration
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                // The attributes that decide the published name sit above the
                // declaration, in the same contiguous block: walk back to the
                // previous item's closing brace rather than a fixed number of
                // lines, or the previous item's `schema(as = …)` would be
                // attributed to this one.
                let mut start = index;
                while start > 0 && index - start < 40 {
                    let above = lines[start - 1].trim();
                    if above == "}" || above == "};" {
                        break;
                    }
                    start -= 1;
                }
                let window = &lines[start..index];
                let derived = window
                    .iter()
                    .any(|attribute| attribute.contains("ToSchema"));
                if !derived {
                    continue;
                }
                let type_name = name.clone();
                let published = window
                    .iter()
                    .find_map(|attribute| attribute.split("schema(as = ").nth(1))
                    .map(|rest| {
                        rest.trim_start_matches(|c: char| c.is_whitespace())
                            .split(|c: char| c == ')' || c == ',' || c.is_whitespace())
                            .next()
                            .unwrap_or_default()
                            .rsplit("::")
                            .next()
                            .unwrap_or_default()
                            .to_string()
                    })
                    .filter(|published| !published.is_empty())
                    .unwrap_or(name);
                owners
                    .entry(published)
                    .or_default()
                    .push(format!("{}:{type_name}", file.display()));
            }
        }

        let collisions: Vec<String> = owners
            .into_iter()
            .filter(|(_, types)| types.len() > 1)
            .map(|(name, types)| format!("{name} — {types:?}"))
            .collect();
        assert!(
            collisions.is_empty(),
            "two ToSchema types publish one component name: {collisions:#?}"
        );
    }
}
