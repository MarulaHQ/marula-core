//! `marula status` (lifecycle issue #284).
//!
//! Purpose: answer "what is installed here, and is it healthy" without
//! changing anything. It is the first command in the docs because every other
//! verb is a decision about the install this command describes.
//!
//! The output is the same header and section names the mutating verbs use, and
//! `--json` is one stable object. Status never calls the network and never
//! writes: it reads the record (or adopts a legacy install the way the other
//! verbs do), asks Compose what runs, and compares that with the services the
//! recorded shape says should be up.
//!
//! The installer app reads [`view`] for the same answer, so the window and
//! `marula status` cannot disagree about what is running.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::compose::ComposeTarget;
use super::doctor;
use super::grammar::{self, Document, Output};
use super::plan::ImageSource;
use super::record::{self, Detection, InstallRecord};
use super::target::DeploymentTarget as _;
use crate::deploy;

/// What the operator asked status to report.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Print one stable JSON object instead of the human sections.
    pub json: bool,
    /// Output switches shared by the lifecycle verbs.
    pub output: Output,
}

/// The install the directory holds, as both renderers read it.
#[derive(Debug, Clone, Serialize)]
pub struct InstalledView {
    /// `recorded`, `adopted`, or `refused`.
    pub source: &'static str,
    pub dir: String,
    pub profile: Option<String>,
    pub version: Option<String>,
    pub target: String,
    /// `build`, `registry`, or `unknown` for an adopted install.
    pub images: String,
    /// `unless-stopped`, `always`, `no`, or `unknown`.
    pub restart: String,
    pub record_schema: Option<u32>,
    pub compose_project: Option<String>,
    pub compose_file: Option<String>,
}

/// The daemon's answer, and the services the recorded shape expects.
#[derive(Debug, Clone, Serialize)]
pub struct HealthView {
    /// `absent`, `healthy`, `needs repair`, `not running`, `running`, or
    /// `refused`.
    pub state: &'static str,
    pub sentence: String,
    pub services: Vec<String>,
    pub expected: Vec<String>,
    /// Whether `expected` is the recorded shape's full list.
    pub expected_known: bool,
    pub error: Option<String>,
}

/// What the directory holds, whether it answers, and why it cannot be read.
#[derive(Debug, Clone, Serialize)]
pub struct StatusView {
    pub dir: String,
    pub installed: Option<InstalledView>,
    pub health: HealthView,
    /// Transport TLS status when the install has a certificate directory.
    pub tls: Option<core_tls::lifecycle::Status>,
    /// Set when the record is there but this build cannot read it.
    pub refusal: Option<String>,
}

impl StatusView {
    /// The JSON object the CLI prints.
    ///
    /// It has the same keys as the other lifecycle verbs (`schema`, `plan`,
    /// `changes`, `keeps`, `manual`, `error`), so one reader handles every
    /// verb. `plan`, `changes`, `keeps` and `manual` are null: status proposes
    /// no work.
    #[must_use]
    pub fn json(&self) -> String {
        let installed = self.installed.as_ref().map(|installed| {
            json!({
                "source": installed.source,
                "dir": installed.dir,
                "profile": installed.profile,
                "version": installed.version,
                "target": installed.target,
                "images": installed.images,
                "restart": installed.restart,
                "record": {
                    "schema_version": installed.record_schema,
                    "compose_project": installed.compose_project,
                    "compose_file": installed.compose_file,
                },
            })
        });
        let error = self.refusal.as_ref().map(|reason| {
            json!({
                "kind": "refused",
                "message": reason,
            })
        });
        let value = json!({
            "schema": "marula.status/1",
            "installed": installed,
            "health": self.health,
            "tls": self.tls,
            "plan": serde_json::Value::Null,
            "changes": serde_json::Value::Null,
            "keeps": serde_json::Value::Null,
            "manual": serde_json::Value::Null,
            "error": error,
        });
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
    }

    fn render_human(&self, output: Output) -> String {
        match &self.installed {
            Some(installed) => {
                let profile = installed.profile.as_deref().unwrap_or("unknown");
                let version = installed.version.as_deref().unwrap_or("unknown");
                let mut doc = Document::new(
                    output,
                    version,
                    Path::new(&self.dir),
                    profile,
                    &self.health.sentence,
                );
                let mut install = format!(
                    "  {} · {} · images {} · restart {}",
                    installed.source, installed.target, installed.images, installed.restart
                );
                if let (Some(schema), Some(project)) = (
                    installed.record_schema,
                    installed.compose_project.as_deref(),
                ) {
                    install.push_str(&format!("\n  schema {schema} · project {project}"));
                }
                if let Some(compose) = &installed.compose_file {
                    install.push_str(&format!("\n  compose {compose}"));
                }
                doc.section("Install", &install);
                if let Some(tls) = &self.tls {
                    let mut tls_body = format!(
                        "  {} — nearest leaf {}{}",
                        if tls.ok {
                            if tls.has_warnings {
                                "warning"
                            } else {
                                "ok"
                            }
                        } else {
                            "FAIL"
                        },
                        tls.min_leaf_days()
                            .map_or_else(|| "unknown".to_string(), |days| format!("{days} day(s)")),
                        tls.schedule.as_ref().map_or_else(
                            || "; no renewal schedule".to_string(),
                            |s| format!("; schedule {} ({})", s.schedule, s.runner)
                        )
                    );
                    if let Some(last) = &tls.last_renewal {
                        tls_body.push_str(&format!(
                            "\n  renewal {} {} — {}",
                            last.last_run, last.result, last.summary
                        ));
                    }
                    doc.section("TLS", &tls_body);
                }
                let services = if self.health.services.is_empty() {
                    "  none running".to_string()
                } else {
                    format!("  {}", self.health.services.join(", "))
                };
                doc.section("Services", &services);
                doc.finish(Some(
                    "Run `marula update --check --manifest release.json` to see whether a newer release exists.",
                ))
            }
            None => {
                let mut text = format!("Marula at {}\n{}   ", self.dir, grammar::HEALTH);
                match &self.refusal {
                    Some(reason) => {
                        text.push_str(&format!(
                            "cannot read the install — {reason}\n\nRun `marula install --dir {} --apply` to adopt this directory.",
                            grammar::shell_arg(&self.dir)
                        ));
                    }
                    None => {
                        text.push_str(&format!(
                            "no install here\n\nRun `marula install --dir {}` to plan one.",
                            grammar::shell_arg(&self.dir)
                        ));
                    }
                }
                text
            }
        }
    }
}

/// Runs the verb and returns the process exit code.
///
/// A directory with no install is a successful answer to the question status
/// asks, so it exits `0`. A directory whose record this build cannot read is a
/// refusal before it can answer: exit `2`, the same code the mutating verbs use
/// for the same reason.
pub fn run(dir: &Path, request: &Request) -> i32 {
    let view = view(dir);
    if request.json {
        println!("{}", view.json());
    } else {
        println!("{}", view.render_human(request.output));
    }
    if view.refusal.is_some() {
        2
    } else {
        0
    }
}

/// Reads the directory and the daemon into the one shape both renderers use.
#[must_use]
pub fn view(dir: &Path) -> StatusView {
    let descriptor = deploy::descriptor();
    let tls = {
        let env = expanded_env(dir);
        doctor::resolve_tls_dir(dir, &env).map(|tls_dir| core_tls::lifecycle::status(&tls_dir))
    };
    let mut view = match record::detect(dir, descriptor.core_version) {
        Detection::Recorded(record) => recorded(dir, &record),
        Detection::Adopted { profile, version } => adopted(dir, profile, version),
        Detection::None => StatusView {
            dir: dir.display().to_string(),
            installed: None,
            health: HealthView {
                state: "absent",
                sentence: "no install here".to_string(),
                services: Vec::new(),
                expected: Vec::new(),
                expected_known: false,
                error: None,
            },
            tls: None,
            refusal: None,
        },
        Detection::Refused { reason } => StatusView {
            dir: dir.display().to_string(),
            installed: None,
            health: HealthView {
                state: "refused",
                sentence: format!("cannot read the install — {reason}"),
                services: Vec::new(),
                expected: Vec::new(),
                expected_known: false,
                error: None,
            },
            tls: None,
            refusal: Some(reason),
        },
    };
    view.tls = tls;
    view
}

fn recorded(dir: &Path, record: &InstallRecord) -> StatusView {
    let env = expanded_env(dir);
    let target = compose_target(dir, Some(record));
    let status = target.status();
    let expected = target
        .recorded_long_running_in(record, &env)
        .unwrap_or_default();
    let installed = InstalledView {
        source: "recorded",
        dir: dir.display().to_string(),
        profile: Some(record.profile.clone()),
        version: Some(record.version.clone()),
        target: record.target.clone(),
        images: image_source(&record.images),
        restart: record.restart.as_compose().to_string(),
        record_schema: Some(record.schema_version),
        compose_project: Some(record.compose_project.clone()),
        compose_file: Some(record.compose_file.clone()),
    };
    let health = health(status.services, expected, true, status.error);
    StatusView {
        dir: dir.display().to_string(),
        installed: Some(installed),
        health,
        tls: None,
        refusal: None,
    }
}

fn adopted(dir: &Path, profile: Option<String>, version: Option<String>) -> StatusView {
    let descriptor = deploy::descriptor();
    let env = expanded_env(dir);
    // An adopted install names no project or compose file, so the shipped
    // defaults are the only honest answer: the same ones `install --apply`
    // writes when it adopts the directory.
    let target = compose_target(dir, None);
    let status = target.status();
    let (expected, expected_known) = match profile.as_deref().and_then(|name| {
        descriptor
            .profiles
            .iter()
            .find(|candidate| candidate.name == name)
    }) {
        Some(shape) => {
            let pooled = target.recorded_pooled(shape, &env);
            (
                target.long_running_in(shape, pooled, super::compose::http_tls_enabled(&env)),
                true,
            )
        }
        None => (Vec::new(), false),
    };
    let installed = InstalledView {
        source: "adopted",
        dir: dir.display().to_string(),
        profile,
        version: version.or_else(|| Some(descriptor.core_version.to_string())),
        target: "compose".to_string(),
        images: "unknown".to_string(),
        restart: "unknown".to_string(),
        record_schema: None,
        compose_project: Some(super::plan::COMPOSE_PROJECT.to_string()),
        compose_file: Some(dir.join("deploy/docker-compose.yml").display().to_string()),
    };
    let health = health(status.services, expected, expected_known, status.error);
    StatusView {
        dir: dir.display().to_string(),
        installed: Some(installed),
        health,
        tls: None,
        refusal: None,
    }
}

fn health(
    services: Vec<String>,
    expected: Vec<String>,
    expected_known: bool,
    error: Option<String>,
) -> HealthView {
    let state = if error.is_some() || services.is_empty() {
        "not running"
    } else if !expected_known {
        "running"
    } else if expected.iter().all(|name| services.contains(name)) {
        "healthy"
    } else {
        "needs repair"
    };
    let sentence = match state {
        "not running" => match &error {
            Some(error) => format!("not running — {error}"),
            None => "not running — no services are up".to_string(),
        },
        "running" => format!(
            "running — {} services; the record is missing, so the expected set is unknown",
            services.len()
        ),
        "needs repair" => {
            let missing: Vec<&str> = expected
                .iter()
                .filter(|name| !services.contains(name))
                .map(String::as_str)
                .collect();
            format!(
                "needs repair — {} of {} services up; missing {}",
                services.len(),
                expected.len(),
                missing.join(", ")
            )
        }
        _ => format!("healthy — {} services", services.len()),
    };
    HealthView {
        state,
        sentence,
        services,
        expected,
        expected_known,
        error,
    }
}

fn expanded_env(dir: &Path) -> BTreeMap<String, String> {
    let mut env = record::read_existing_env(dir).unwrap_or_default();
    super::plan::expand(&mut env);
    env
}

fn compose_target(dir: &Path, record: Option<&InstallRecord>) -> ComposeTarget {
    let descriptor = deploy::descriptor();
    let compose_file = match record {
        Some(record) if !record.compose_file.is_empty() => PathBuf::from(&record.compose_file),
        _ => dir.join("deploy/docker-compose.yml"),
    };
    let mut target = ComposeTarget::new(descriptor, compose_file);
    if let Some(record) = record {
        if super::compose::valid_project(&record.compose_project) {
            target = target.with_project(record.compose_project.clone());
        }
        target = target.with_version(record.version.clone());
    }
    let env = dir.join("marula.env");
    if env.is_file() {
        target = target.with_env_file(env);
    }
    target
}

fn image_source(source: &ImageSource) -> String {
    match source {
        ImageSource::Build => "build".to_string(),
        ImageSource::Registry => "registry".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> InstalledView {
        InstalledView {
            source: "recorded",
            dir: "/srv/marula".to_string(),
            profile: Some("split".to_string()),
            version: Some("0.9.0".to_string()),
            target: "compose".to_string(),
            images: "build".to_string(),
            restart: "unless-stopped".to_string(),
            record_schema: Some(1),
            compose_project: Some("marula".to_string()),
            compose_file: Some("/srv/marula/deploy/docker-compose.yml".to_string()),
        }
    }

    fn view(services: &[&str], expected: &[&str], error: Option<&str>) -> StatusView {
        let installed = installed();
        let health = health(
            services.iter().map(|name| (*name).to_string()).collect(),
            expected.iter().map(|name| (*name).to_string()).collect(),
            true,
            error.map(str::to_string),
        );
        StatusView {
            dir: "/srv/marula".to_string(),
            installed: Some(installed),
            health,
            tls: None,
            refusal: None,
        }
    }

    #[test]
    fn a_complete_stack_is_healthy() {
        let view = view(&["core-api", "postgres"], &["core-api", "postgres"], None);
        assert_eq!(view.health.state, "healthy");
        assert!(view.health.sentence.starts_with("healthy — 2 services"));
    }

    #[test]
    fn a_missing_recorded_service_needs_repair() {
        let view = view(&["core-api"], &["core-api", "postgres"], None);
        assert_eq!(view.health.state, "needs repair");
        assert!(view.health.sentence.contains("missing postgres"));
    }

    #[test]
    fn a_daemon_that_does_not_answer_is_not_running() {
        let view = view(&[], &["core-api"], Some("docker did not answer"));
        assert_eq!(view.health.state, "not running");
        assert!(view.health.sentence.contains("docker did not answer"));
    }

    #[test]
    fn an_adopted_install_with_no_shape_does_not_claim_health() {
        let health = health(vec!["core-api".to_string()], Vec::new(), false, None);
        assert_eq!(health.state, "running");
        assert!(health.sentence.contains("expected set is unknown"));
    }

    #[test]
    fn no_install_is_a_successful_answer() {
        let view = StatusView {
            dir: "/srv/marula".to_string(),
            installed: None,
            health: HealthView {
                state: "absent",
                sentence: "no install here".to_string(),
                services: Vec::new(),
                expected: Vec::new(),
                expected_known: false,
                error: None,
            },
            tls: None,
            refusal: None,
        };
        let json: serde_json::Value = serde_json::from_str(&view.json()).expect("json");
        assert_eq!(json["schema"], "marula.status/1");
        assert!(json["installed"].is_null());
    }

    #[test]
    fn the_json_carries_the_grammar_keys() {
        let view = view(&["core-api"], &["core-api"], None);
        let json: serde_json::Value = serde_json::from_str(&view.json()).expect("json");
        for key in [
            "schema",
            "installed",
            "health",
            "plan",
            "changes",
            "keeps",
            "manual",
            "error",
        ] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        assert_eq!(json["installed"]["version"], "0.9.0");
        assert_eq!(json["installed"]["record"]["compose_project"], "marula");
        assert_eq!(json["health"]["state"], "healthy");
    }
}
