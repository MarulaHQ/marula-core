//! `perf-harness` CLI — Phase-4 perf program operator tool (Wave 13 lane 8).
//!
//! Subcommands:
//! - `seed`    — (re)create the reproducible perf org at a chosen scale
//! - `measure` — SQL-path ticket-list p95 against the seeded org
//! - `load`    — HTTP-path load run against a RUNNING core-api
//! - `journey` — multi-endpoint agent session against a RUNNING core-api
//!   (Wave 49 lane R5): per-endpoint latency plus the per-user request rate
//!   and the Little's-law users-per-instance figure
//! - `smoke`   — seed (if needed) + measure + budget assertion, the
//!   same check CI runs via `scripts/perf-smoke.sh`
//!
//! Database selection mirrors the core-db test contract:
//! `MARULA_TEST_DATABASE_URL` → `DATABASE_URL` → error (no container
//! auto-start in the bin; the smoke test inside `cargo test` does the
//! testcontainer dance). The pool must be a PRIVILEGED role (migrations +
//! seed run as the tables' owner).

use anyhow::Context;
use clap::{Parser, Subcommand};
use perf_harness::{bytes, capacity, journey, load, measure, seed, SeedScale, PERF_ORG_ID};
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "perf-harness",
    about = "Marula perf program harness (test infra)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Seed the reproducible perf org (delete + re-insert, deterministic).
    Seed {
        /// Number of tickets in the org (default: the 50k budget scale).
        #[arg(long, default_value_t = 50_000)]
        tickets: i64,
        #[arg(long, default_value_t = 500)]
        clients: i64,
        #[arg(long, default_value_t = 10)]
        users: i64,
    },
    /// Measure ticket-list SQL-path latency (p50/p95/p99 per mix).
    Measure {
        #[arg(long, default_value_t = 5)]
        warmup: usize,
        #[arg(long, default_value_t = 40)]
        runs: usize,
        /// Fail (exit 1) when p95 exceeds this many ms.
        #[arg(long)]
        budget_ms: Option<f64>,
        /// Write the JSON report to this path.
        #[arg(long)]
        out: Option<String>,
    },
    /// Drive load against a RUNNING core-api (seed + boot first).
    Load {
        #[arg(long, default_value = "http://127.0.0.1:18080")]
        base_url: String,
        #[arg(long, default_value = "30s")]
        duration: String,
        #[arg(long, default_value_t = 8)]
        concurrency: usize,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Fail (exit 1) when p95 exceeds this many ms.
        #[arg(long, default_value_t = 150.0)]
        budget_ms: f64,
        #[arg(long)]
        out: Option<String>,
    },
    /// Seed (idempotent) + measure + assert the 150ms budget @50k.
    /// This is what CI runs; the testcontainer path is `scripts/perf-smoke.sh`
    /// or `cargo test -p perf-harness --test perf_smoke`.
    Smoke {
        #[arg(long, default_value_t = 150.0)]
        budget_ms: f64,
        #[arg(long, default_value_t = 50_000)]
        tickets: i64,
    },
    /// Drive a multi-endpoint agent journey against a RUNNING core-api
    /// (Wave 49 lane R5). Reports per-endpoint latency, the per-user request
    /// rate at this think-time, and the Little's-law users-per-instance
    /// figure. Seed + boot first.
    Journey {
        #[arg(long, default_value = "http://127.0.0.1:18080")]
        base_url: String,
        #[arg(long, default_value = "30s")]
        duration: String,
        /// Virtual users (concurrent sessions).
        #[arg(long, default_value_t = 16)]
        users: usize,
        /// Modeled pause between a user's steps, in milliseconds.
        #[arg(long, default_value_t = 500)]
        think_ms: u64,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Seeded ticket count, so random reads pick ids that exist.
        #[arg(long, default_value_t = 50_000)]
        tickets: i64,
        /// Fail (exit 1) when aggregate p95 exceeds this many ms.
        #[arg(long, default_value_t = 150.0)]
        budget_ms: f64,
        /// Label carried into the report (e.g. the dataset scale).
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        out: Option<String>,
    },
    /// Measure the response size of the routes the payload work tracks,
    /// against a RUNNING core-api. One row per route, with the chosen
    /// `content-encoding`, so a payload change and a compression change are
    /// both visible against the same table.
    Bytes {
        #[arg(long, default_value = "http://127.0.0.1:18080")]
        base_url: String,
        /// Send this `Accept-Encoding` and record encoded bytes. Omit for the
        /// representation figure; use `zstd, gzip` to measure wire size.
        #[arg(long)]
        accept_encoding: Option<String>,
        #[arg(long)]
        out: Option<String>,
    },
    /// Turn a `journey` report into a sizing plan (Wave 49 lane R8). Reads the
    /// measured anchor and reports the instances a target user count wants.
    Capacity {
        /// Path to a `perf-harness journey --out` report.
        #[arg(long)]
        report: String,
        /// Concurrent users to size for.
        #[arg(long)]
        target_users: u64,
        /// Per-instance Postgres connections at the default pool ceilings
        /// (docs/perf.md §5).
        #[arg(long, default_value_t = 71)]
        per_instance_connections: u64,
        #[arg(long)]
        out: Option<String>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Seed {
            tickets,
            clients,
            users,
        } => {
            let (_admin_url, admin) = connect().await?;
            core_db::run_migrations(&admin)
                .await
                .context("migrations")?;
            let report = seed::seed(
                &admin,
                &SeedScale {
                    tickets,
                    clients,
                    users,
                },
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::Measure {
            warmup,
            runs,
            budget_ms,
            out,
        } => {
            let (admin_url, _admin) = connect().await?;
            let app = connect_app(&admin_url).await?;
            let report =
                measure::measure_ticket_list(&app, PERF_ORG_ID, seed::perf_user_id(), warmup, runs)
                    .await?;
            print_report(&report, budget_ms)?;
            write_out(out.as_deref(), &report)?;
            if let Some(budget) = budget_ms {
                measure::assert_budget(&report, budget)?;
            }
        }
        Command::Load {
            base_url,
            duration,
            concurrency,
            seed: mix_seed,
            budget_ms,
            out,
        } => {
            let config = load::LoadConfig {
                base_url,
                duration: parse_duration(&duration)?,
                concurrency,
                seed: mix_seed,
                budget_ms: Some(budget_ms),
            };
            let report = load::run(&config).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            write_out(out.as_deref(), &report)?;
            anyhow::ensure!(
                report.within_budget,
                "load run p95 {:.1}ms exceeded budget {:.1}ms",
                report.p95_ms,
                budget_ms
            );
        }
        Command::Bytes {
            base_url,
            accept_encoding,
            out,
        } => {
            let report = bytes::run(&bytes::BytesConfig {
                base_url,
                accept_encoding,
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            print!("{}", bytes::markdown(&report));
            write_out(out.as_deref(), &report)?;
        }
        Command::Journey {
            base_url,
            duration,
            users,
            think_ms,
            seed: mix_seed,
            tickets,
            budget_ms,
            label,
            out,
        } => {
            let config = journey::JourneyConfig {
                base_url,
                duration: parse_duration(&duration)?,
                users,
                think_ms,
                seed: mix_seed,
                tickets,
                budget_ms: Some(budget_ms),
                label,
            };
            let report = journey::run(&config).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            write_out(out.as_deref(), &report)?;
            anyhow::ensure!(
                report.error_rate < 0.01,
                "journey error rate {:.2}% — an endpoint rejected requests; read the per-endpoint rows",
                report.error_rate * 100.0
            );
            anyhow::ensure!(
                report.within_budget,
                "journey p95 {:.1}ms exceeded budget {:.1}ms",
                report.p95_ms,
                budget_ms
            );
        }
        Command::Capacity {
            report,
            target_users,
            per_instance_connections,
            out,
        } => {
            let json = std::fs::read_to_string(&report)
                .with_context(|| format!("read journey report {report}"))?;
            let anchor = capacity::anchor_from_journey_json(&json)?;
            let plan = capacity::plan(anchor, target_users, per_instance_connections);
            println!("{}", serde_json::to_string_pretty(&plan)?);
            println!(
                "\nanchor {:.0} rps, {:.1}ms p50, {}ms think -> {:.0} users/instance",
                plan.anchor.throughput_rps,
                plan.anchor.p50_ms,
                plan.anchor.think_ms,
                plan.users_per_instance
            );
            println!(
                "target {} users -> {} instance(s), {} Postgres connections at {} each",
                plan.target_users,
                plan.instances,
                plan.total_connections,
                plan.per_instance_connections
            );
            write_out(out.as_deref(), &plan)?;
        }
        Command::Smoke { budget_ms, tickets } => {
            let (admin_url, admin) = connect().await?;
            core_db::run_migrations(&admin)
                .await
                .context("migrations")?;
            seed::seed(
                &admin,
                &SeedScale {
                    tickets,
                    ..SeedScale::budget()
                },
            )
            .await?;
            let app = connect_app(&admin_url).await?;
            let report =
                measure::measure_ticket_list(&app, PERF_ORG_ID, seed::perf_user_id(), 5, 40)
                    .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            measure::assert_budget(&report, budget_ms)?;
            println!(
                "PERF SMOKE PASS: ticket-list p95 within {budget_ms}ms @ {tickets} tickets/org"
            );
        }
    }
    Ok(())
}

async fn connect() -> anyhow::Result<(String, sqlx::PgPool)> {
    let url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .context("set MARULA_TEST_DATABASE_URL or DATABASE_URL (privileged role)")?;
    let pool = core_db::connect(&url)
        .await
        .context("connect to postgres")?;
    Ok((url, pool))
}

/// The RLS-scoped pool measurement runs through (production parity).
async fn connect_app(admin_url: &str) -> anyhow::Result<sqlx::PgPool> {
    core_db::connect(&perf_harness::app_pool_url(admin_url))
        .await
        .context("connect as marula_app (migrations must have run)")
}

fn print_report(report: &measure::MeasureReport, budget_ms: Option<f64>) -> anyhow::Result<()> {
    println!(
        "org {} @ {} tickets (warmup {}, timed {})",
        report.org_id, report.ticket_count, report.warmup_runs, report.timed_runs
    );
    println!(
        "{:<24} {:>9} {:>9} {:>9} {:>9}",
        "mix", "p50", "p95", "p99", "max"
    );
    for m in &report.mixes {
        println!(
            "{:<24} {:>7.1}ms {:>7.1}ms {:>7.1}ms {:>7.1}ms",
            m.name, m.p50_ms, m.p95_ms, m.p99_ms, m.max_ms
        );
    }
    if let Some(plan) = &report.explain_default {
        println!("--- EXPLAIN (ANALYZE, BUFFERS) page1_default ---\n{plan}");
    }
    if let Some(budget) = budget_ms {
        for m in &report.mixes {
            let status = if m.p95_ms <= budget {
                "OK"
            } else {
                "OVER BUDGET"
            };
            println!(
                "{:<24} p95 {:.1}ms / budget {:.1}ms — {status}",
                m.name, m.p95_ms, budget
            );
        }
    }
    Ok(())
}

fn write_out(path: Option<&str>, value: &impl serde::Serialize) -> anyhow::Result<()> {
    if let Some(path) = path {
        std::fs::write(path, serde_json::to_string_pretty(value)?)
            .with_context(|| format!("write {path}"))?;
    }
    Ok(())
}

fn parse_duration(s: &str) -> anyhow::Result<Duration> {
    let s = s.trim();
    let (value, unit) = s.split_at(s.len().saturating_sub(1));
    let value: u64 = value.parse().context("duration like 30s / 5m")?;
    match unit {
        "s" => Ok(Duration::from_secs(value)),
        "m" => Ok(Duration::from_secs(value * 60)),
        _ => anyhow::bail!("duration like 30s / 5m"),
    }
}
