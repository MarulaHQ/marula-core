//! Whole-dashboard authoring over the existing report/card contract.
//!
//! A dashboard draft is a set of report definitions plus an order. Nothing here
//! writes or invents a layout vocabulary: every card is validated by the same
//! `validate_candidate` a single report uses, and the arrangement is an ordered
//! list of those cards on the existing twelve-column flow grid.

use super::{
    describe_report, diff_drafts, finding_as_issue, validate_candidate, DraftFinding,
    ReportAuthoringIssue, ReportDiffEntry, ReportDraft,
};
use crate::routes::workflow_authoring::extract_json_object;
use core_reports::{CardShape, CardSpec, ReportSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

/// A dashboard draft is capped so one prompt cannot produce an unbounded
/// number of cards, tokens or saves. Eight fits the existing desktop grid
/// without turning a description into a report farm.
pub const MAX_DASHBOARD_CARDS: usize = 8;

/// One card of a dashboard draft, with its own validation and review state.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DashboardCardDraft {
    /// Zero-based position in the draft. Findings use the same index.
    pub card_index: usize,
    /// Advisory card name, normalized to a non-empty unique value in the draft.
    pub name: String,
    pub spec: ReportSpec,
    pub card: CardSpec,
    /// `chart` | `stat` | `table`, derived from the spec.
    pub shape: String,
    /// One plain-English sentence derived from the spec and card.
    pub reads: String,
    /// True only when this card passed validation.
    pub valid: bool,
    /// Typed registry or compile issues that belong to this card.
    pub issues: Vec<ReportAuthoringIssue>,
    /// Structural diff against an empty card, so a reviewer sees every member.
    pub diff: Vec<ReportDiffEntry>,
}

/// One placement in a canonical dashboard arrangement. Sizes are copied from
/// the card's validated `CardSpec`; order is the array order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DashboardPlacement {
    pub card_index: usize,
    pub span: String,
    pub height: String,
}

/// A deterministic correction the server made to the model's proposed order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ArrangementAdjustment {
    /// Stable class: `empty`, `invalid_reference`, `out_of_range`, `duplicate`,
    /// or `missing`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_index: Option<usize>,
    pub message: String,
}

/// A validated multi-card dashboard proposal. `valid` covers the cards and the
/// arrangement; the response's top-level `valid` also requires a clean data
/// check.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DashboardDraft {
    /// Advisory proposal name from the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub cards: Vec<DashboardCardDraft>,
    /// Canonical order, containing every card exactly once.
    pub arrangement: Vec<DashboardPlacement>,
    /// Visible notes when the model's order needed normalization.
    pub arrangement_adjustments: Vec<ArrangementAdjustment>,
    /// True only when every card is individually valid.
    pub valid: bool,
}

impl DashboardDraft {
    /// Records surviving verification findings on their cards and returns any
    /// finding that had no card index (the caller puts those at top level).
    pub fn mark_verification_findings(
        &mut self,
        findings: &[DraftFinding],
    ) -> Vec<ReportAuthoringIssue> {
        let mut top_level = Vec::new();
        for finding in findings {
            match finding
                .card_index
                .and_then(|index| self.cards.iter_mut().find(|card| card.card_index == index))
            {
                Some(card) => {
                    card.valid = false;
                    card.issues.push(finding_as_issue(finding));
                }
                None => top_level.push(finding_as_issue(finding)),
            }
        }
        self.valid = self.valid && findings.is_empty();
        top_level
    }
}

/// The parsed result of one model answer, before verification.
#[derive(Debug, Clone)]
pub struct ParsedDashboardDraft {
    pub draft: Option<DashboardDraft>,
    /// Whole-answer or per-card shape issues. Per-card validation findings live
    /// on the card and are repeated by the verification path as typed findings.
    pub issues: Vec<ReportAuthoringIssue>,
}

#[derive(Debug, Deserialize, Default)]
struct RawDashboardEnvelope {
    #[serde(default)]
    name: Option<String>,
}

fn clip_name(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .chars()
        .take(200)
        .collect::<String>()
        .trim()
        .to_string()
}

fn normalized_names(names: Vec<Option<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(names.len());
    for (index, raw) in names.into_iter().enumerate() {
        let base = raw
            .as_deref()
            .map(clip_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("Untitled card {}", index + 1));
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while out.contains(&candidate) {
            let tail = format!(" {suffix}");
            let room = 200usize.saturating_sub(tail.chars().count());
            let stem = base.chars().take(room).collect::<String>();
            candidate = format!("{}{}", stem.trim_end(), tail);
            suffix += 1;
        }
        out.push(candidate);
    }
    out
}

/// Canonicalizes the model's order against the parsed cards:
/// drop bad references, keep the first duplicate, append omitted cards in
/// draft order, and copy the validated size from each card. Never panics.
pub fn normalize_arrangement(
    proposed: Option<&Value>,
    cards: &[DashboardCardDraft],
) -> (Vec<DashboardPlacement>, Vec<ArrangementAdjustment>) {
    let mut adjustments = Vec::new();
    let mut order: Vec<usize> = Vec::with_capacity(cards.len());
    let mut seen = vec![false; cards.len()];

    match proposed.and_then(Value::as_array) {
        Some(entries) => {
            for entry in entries {
                let Some(raw_index) = entry.as_u64() else {
                    adjustments.push(ArrangementAdjustment {
                        kind: "invalid_reference".to_string(),
                        card_index: None,
                        message: "The proposed order contained a value that is not a card index; it was ignored.".to_string(),
                    });
                    continue;
                };
                let index = raw_index as usize;
                if index >= cards.len() {
                    adjustments.push(ArrangementAdjustment {
                        kind: "out_of_range".to_string(),
                        card_index: None,
                        message: format!(
                            "The proposed order named card {} but the draft has {} card(s); it was ignored.",
                            index + 1,
                            cards.len()
                        ),
                    });
                    continue;
                }
                if seen[index] {
                    adjustments.push(ArrangementAdjustment {
                        kind: "duplicate".to_string(),
                        card_index: Some(index),
                        message: format!(
                            "Card {} appeared more than once in the order; later copies were removed.",
                            index + 1
                        ),
                    });
                    continue;
                }
                seen[index] = true;
                order.push(index);
            }
        }
        None => adjustments.push(ArrangementAdjustment {
            kind: "empty".to_string(),
            card_index: None,
            message: "The draft did not propose an order; cards are kept in draft order."
                .to_string(),
        }),
    }

    for index in 0..cards.len() {
        if !seen[index] {
            seen[index] = true;
            order.push(index);
            adjustments.push(ArrangementAdjustment {
                kind: "missing".to_string(),
                card_index: Some(index),
                message: format!(
                    "Card {} was not in the proposed order and was appended in draft order.",
                    index + 1
                ),
            });
        }
    }

    let arrangement = order
        .into_iter()
        .filter_map(|index| {
            let card = cards.get(index)?;
            Some(DashboardPlacement {
                card_index: index,
                span: card.card.size.span.slug().to_string(),
                height: card.card.size.height.slug().to_string(),
            })
        })
        .collect();
    (arrangement, adjustments)
}

/// Parses, validates and canonicalizes one dashboard answer. A bad JSON shape
/// returns typed issues with the card index when known; a valid shape keeps
/// per-card validation issues on the cards so the UI and repair loop can name
/// them.
pub fn parse_dashboard_output(
    raw: &str,
    scope: core_reports::Scope,
    now: chrono::DateTime<chrono::Utc>,
) -> ParsedDashboardDraft {
    let Some(value) = extract_json_object(raw) else {
        return ParsedDashboardDraft {
            draft: None,
            issues: vec![ReportAuthoringIssue::new(
                "not_json",
                None,
                "the model's answer contained no JSON object".to_string(),
            )],
        };
    };
    let envelope: RawDashboardEnvelope = serde_json::from_value(value.clone()).unwrap_or_default();
    let Some(raw_cards) = value.get("cards").and_then(Value::as_array) else {
        return ParsedDashboardDraft {
            draft: None,
            issues: vec![ReportAuthoringIssue::new(
                "no_draft",
                Some("cards".to_string()),
                "the JSON object carried no `cards` array".to_string(),
            )],
        };
    };
    if raw_cards.is_empty() {
        return ParsedDashboardDraft {
            draft: None,
            issues: vec![ReportAuthoringIssue::new(
                "no_draft",
                Some("cards".to_string()),
                "the dashboard draft carried no cards".to_string(),
            )],
        };
    }
    if raw_cards.len() > MAX_DASHBOARD_CARDS {
        return ParsedDashboardDraft {
            draft: None,
            issues: vec![ReportAuthoringIssue::new(
                "too_many_cards",
                Some("cards".to_string()),
                format!(
                    "a dashboard draft may contain at most {MAX_DASHBOARD_CARDS} cards, got {}",
                    raw_cards.len()
                ),
            )],
        };
    }

    let mut parsed_cards: Vec<(Option<String>, ReportSpec, CardSpec)> =
        Vec::with_capacity(raw_cards.len());
    let mut issues = Vec::new();
    for (index, item) in raw_cards.iter().enumerate() {
        let name = item.get("name").and_then(Value::as_str).map(str::to_string);
        let spec = match item
            .get("spec")
            .cloned()
            .and_then(|value| serde_json::from_value::<ReportSpec>(value).ok())
        {
            Some(spec) => spec,
            None => {
                issues.push(ReportAuthoringIssue::for_card(
                    "bad_spec_shape",
                    Some(format!("cards[{index}].spec")),
                    index,
                    format!("card {} has no readable `spec` object", index + 1),
                ));
                continue;
            }
        };
        let card = match item
            .get("card")
            .cloned()
            .and_then(|value| serde_json::from_value::<CardSpec>(value).ok())
        {
            Some(card) => card,
            None => {
                issues.push(ReportAuthoringIssue::for_card(
                    "bad_card_shape",
                    Some(format!("cards[{index}].card")),
                    index,
                    format!("card {} has no readable `card` object", index + 1),
                ));
                continue;
            }
        };
        parsed_cards.push((name, spec, card));
    }
    if !issues.is_empty() || parsed_cards.len() != raw_cards.len() {
        return ParsedDashboardDraft {
            draft: None,
            issues,
        };
    }

    let names = normalized_names(
        parsed_cards
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect(),
    );
    let mut cards = Vec::with_capacity(parsed_cards.len());
    for (index, ((_, spec, card), name)) in
        parsed_cards.into_iter().zip(names.into_iter()).enumerate()
    {
        let mut card_issues = validate_candidate(&spec, Some(&card), scope, now);
        for issue in &mut card_issues {
            issue.card_index = Some(index);
        }
        let shape = CardShape::of(&spec).slug().to_string();
        let reads = describe_report(&spec, &card);
        let diff = diff_drafts(
            None,
            &ReportDraft {
                name: Some(name.clone()),
                spec: spec.clone(),
                card: card.clone(),
                shape: shape.clone(),
                reads: reads.clone(),
            },
        );
        cards.push(DashboardCardDraft {
            card_index: index,
            name,
            spec,
            card,
            shape,
            reads,
            valid: card_issues.is_empty(),
            issues: card_issues,
            diff,
        });
    }

    let (arrangement, arrangement_adjustments) =
        normalize_arrangement(value.get("arrangement"), &cards);
    let valid = cards.iter().all(|card| card.valid);
    ParsedDashboardDraft {
        draft: Some(DashboardDraft {
            name: envelope
                .name
                .map(|name| clip_name(&name))
                .filter(|name| !name.is_empty()),
            cards,
            arrangement,
            arrangement_adjustments,
            valid,
        }),
        issues: Vec::new(),
    }
}

/// Adds arrangement adjustments to a repair prompt when the model is already
/// being asked to correct card findings.
pub fn arrangement_feedback(adjustments: &[ArrangementAdjustment]) -> Vec<String> {
    adjustments
        .iter()
        .map(|adjustment| match adjustment.card_index {
            Some(index) => format!("{index}:{}", adjustment.message.replace('\n', " ")),
            None => format!("arrangement:{}", adjustment.message.replace('\n', " ")),
        })
        .collect()
}
