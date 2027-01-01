use serde_json::{Map, Value, json};

use super::{
    Rule, RuleContext, RuleRun, Severity, SubjectUnit, Violation, ViolationDetails,
    detail::Evidence,
};

/// Warn about active documents not reviewed within the horizon it was
/// registered with, the project's `detection.stale_days`.
pub struct StaleReviewRule {
    stale_days: u32,
}

impl StaleReviewRule {
    pub fn new(stale_days: u32) -> Self {
        Self { stale_days }
    }
}

impl Rule for StaleReviewRule {
    fn id(&self) -> &str {
        "stale_review"
    }

    fn severity(&self) -> Severity {
        Severity::Warning
    }

    fn description(&self) -> &str {
        "Active docs are flagged when `reviewed` is older than `detection.stale_days`"
    }

    fn params(&self, _config: &crate::config::Config) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("stale_days".into(), json!(self.stale_days));
        m
    }

    fn subject_unit(&self) -> SubjectUnit {
        SubjectUnit::Nodes
    }

    /// The predicate lives in `query::detect::find_stale_past`, which
    /// `query stale`, `query issues` and the `GRAPH.md` report reach through
    /// [`crate::query::detect::find_stale`] — one definition
    /// of "past the horizon", so the gate and the listings cannot describe
    /// different corpora. The rule supplies the severity, the message and
    /// the threshold the finding carries; the reach is the reviewable
    /// population that same pass counted.
    fn check(&self, ctx: &RuleContext<'_>) -> RuleRun {
        let outcome = crate::query::detect::find_stale_past(
            ctx.graph,
            ctx.config,
            self.stale_days,
            ctx.today,
        );
        let violations = outcome
            .entries
            .into_iter()
            .map(|entry| {
                Violation::new(
                    self.id(),
                    self.severity(),
                    Some(entry.node.id),
                    Some(entry.node.path),
                    ViolationDetails::StaleReview {
                        days: Evidence(i64::from(entry.days_since)),
                        threshold_days: self.stale_days,
                    },
                )
            })
            .collect();
        RuleRun::new(outcome.subjects, violations).unjudged(outcome.unjudged)
    }
}

/// A date of something already done that lies ahead. No check counts its age
/// until it comes, so a mistyped year exempts a document for decades.
///
/// A retired document is no longer measured. A day ahead is today where the
/// clock is further east, as it can be between an author and CI.
pub struct FutureDateRule;

impl Rule for FutureDateRule {
    fn id(&self) -> &str {
        "future_date"
    }

    fn severity(&self) -> Severity {
        Severity::Warning
    }

    fn description(&self) -> &str {
        "`created`, `updated` and `reviewed` of a live document must not lie more than a day ahead"
    }

    fn subject_unit(&self) -> SubjectUnit {
        SubjectUnit::Nodes
    }

    fn check(&self, ctx: &RuleContext<'_>) -> RuleRun {
        let live = (ctx.graph.nodes().values())
            .filter(|node| !ctx.config.is_terminal(node.status.as_str()));
        let mut subjects = 0;
        let mut violations = Vec::new();
        for node in live {
            subjects += 1;
            for (field, date) in [
                ("created", node.created),
                ("updated", node.updated),
                ("reviewed", node.reviewed),
            ] {
                let Some(date) = date.filter(|date| (*date - ctx.today).get_days() > 1) else {
                    continue;
                };
                violations.push(Violation::new(
                    self.id(),
                    self.severity(),
                    Some(node.id.clone()),
                    Some(crate::path_guard::forward_string(&node.path)),
                    ViolationDetails::FutureDate {
                        field: field.to_string(),
                        date: Evidence(date.to_string()),
                    },
                ));
            }
        }
        RuleRun::new(subjects, violations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::{Graph, Kind, Node, Status};
    use indexmap::IndexMap;
    use jiff::ToSpan;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    /// The gate and the listings answer for one predicate, and this is
    /// the assertion that keeps them one: a rule that restated the
    /// predicate could drift from `query stale` and the `GRAPH.md`
    /// report an edit at a time, with the reach counted by one reading
    /// and the findings produced by another.
    #[test]
    fn the_rule_reports_exactly_what_the_listing_finds() {
        let today = crate::test_today();
        let mut config = Config::default();
        config.detection.stale_days = Some(180);

        let doc = |id: &str, status: &str, reviewed: Option<jiff::civil::Date>| Node {
            id: id.to_string(),
            path: PathBuf::from(format!("docs/{id}.md")),
            title: id.to_string(),
            kind: Kind::new("generic"),
            status: Status::new(status),
            created: None,
            updated: None,
            reviewed,
            owner: None,
            supersedes: vec![],
            superseded_by: None,
            implements: vec![],
            related: vec![],
            tags: vec![],
            covers: vec![],
            orphan_ok: false,
            attrs: BTreeMap::new(),
            frontmatter_relations: Default::default(),
            body_hash: String::new(),
            body_lines_hash: Vec::new(),
            body_start_line: 1,
            content_hash: String::new(),
            parse_issues: vec![],
            inferred_fields: vec![],
        };
        let mut nodes = IndexMap::new();
        for n in [
            doc("past", "active", Some(today - 300.days())),
            doc("fresh", "active", Some(today - 1.days())),
            doc("undated", "active", None),
            doc("retired", "archived", Some(today - 300.days())),
        ] {
            nodes.insert(n.id.clone(), n);
        }
        let graph = Graph::new(nodes, vec![], vec![], crate::model::GraphMeta::default());

        let listing =
            crate::query::detect::find_stale(&graph, &config, today).expect("a declared horizon");
        let run = StaleReviewRule::new(180).check(&RuleContext {
            today,
            graph: &graph,
            config: &config,
            files: crate::builder::scanner::ProjectFiles::working_tree(Path::new(".")),
            history: &crate::rules::UNMEASURED,
            since: None,
            steps: None,
            external: &crate::rules::UNASKED,
            broken_citations: None,
        });

        assert_eq!(
            run.subjects, listing.subjects,
            "the reach is the population that one pass counted"
        );
        let flagged: Vec<Option<&str>> = run
            .violations
            .iter()
            .map(|v| v.node_id.as_deref())
            .collect();
        let listed: Vec<Option<&str>> = listing
            .entries
            .iter()
            .map(|e| Some(e.node.id.as_str()))
            .collect();
        assert_eq!(flagged, listed, "the findings are the same documents");
        assert_eq!(listed, vec![Some("past")]);
    }

    /// An author east of CI writes a day CI has not reached.
    #[test]
    fn a_date_more_than_a_day_ahead_is_reported_while_the_document_is_live() {
        let today = crate::test_today();
        let config = Config::default();
        let ahead = |days: i64, status: &str| {
            let text = format!(
                "---\nstatus: {status}\nreviewed: {}\n---\n",
                today + days.days()
            );
            let parse = crate::parser::ParseConfig::new(&config);
            let node = crate::parser::parse_document(Path::new("a.md"), &text, &parse)
                .expect("a document that parses")
                .node;
            let graph = Graph::new(
                IndexMap::from([(node.id.clone(), node)]),
                vec![],
                vec![],
                crate::model::GraphMeta::default(),
            );
            let mut ctx = crate::rules::test_ctx(&graph, &config);
            ctx.today = today;
            FutureDateRule.check(&ctx).violations.len()
        };
        assert_eq!(ahead(1, "active"), 0);
        assert_eq!(ahead(2, "active"), 1);
        assert_eq!(ahead(2, "archived"), 0);
    }
}
