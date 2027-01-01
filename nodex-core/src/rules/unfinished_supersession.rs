//! A document another has replaced and nobody retired.
//!
//! A succession is two records: the successor says what it replaces, and the
//! document it replaces stops being in force. Where only the first is written,
//! a reader meets two documents that both hold.
//!
//! The sign of it is a status they share. A project names its statuses as it
//! likes, and nothing says which of them come before acceptance: a successor
//! at another live status may be a proposal, beside which the predecessor is
//! rightly in force. A predecessor that may move to no terminal status cannot
//! be retired, so nothing is asked of it.

use std::collections::BTreeSet;

use crate::config::Config;
use crate::diff::Touched;
use crate::model::{Graph, Node};
use crate::query::structure::{Direction, adjacent};

use super::superseded_reference::SUCCESSION;
use super::{
    Rule, RuleContext, RuleRun, Severity, SubjectUnit, Violation, ViolationDetails,
    detail::Evidence,
};

pub struct UnfinishedSupersessionRule;

impl Rule for UnfinishedSupersessionRule {
    fn id(&self) -> &str {
        "unfinished_supersession"
    }

    fn severity(&self) -> Severity {
        Severity::Warning
    }

    fn description(&self) -> &str {
        "A superseded document must not hold the live status its successor holds"
    }

    fn subject_unit(&self) -> SubjectUnit {
        SubjectUnit::Nodes
    }

    /// What leaves a predecessor behind is an edit elsewhere in its
    /// succession, such as the one that accepts the successor, so a diff that
    /// touched any of it answers for the finding.
    fn touched_by(&self, ctx: &RuleContext<'_>, since: &Touched, violation: &Violation) -> bool {
        let Some(node) = (violation.node_id.as_deref()).and_then(|id| ctx.graph.node(id)) else {
            unreachable!("unfinished_supersession reports a document of the graph")
        };
        let Succession { equals, between } = Succession::of(ctx.graph, ctx.config, node);
        std::iter::once(node.id.as_str())
            .chain(equals)
            .chain(between)
            .any(|id| since.document(id) || since.relinked(id))
    }

    fn check(&self, ctx: &RuleContext<'_>) -> RuleRun {
        let mut subjects = 0;
        let mut violations = Vec::new();
        for node in ctx.graph.nodes().values() {
            let retired = ctx.config.is_terminal(node.status.as_str());
            if successors(ctx.graph, &node.id).is_empty()
                || !(retired || can_be_retired(ctx.config, node))
            {
                continue;
            }
            subjects += 1;
            if retired {
                continue;
            }
            let equals = Succession::of(ctx.graph, ctx.config, node).equals;
            if equals.is_empty() {
                continue;
            }
            violations.push(Violation::new(
                self.id(),
                self.severity(),
                Some(node.id.clone()),
                Some(crate::path_guard::forward_string(&node.path)),
                ViolationDetails::UnfinishedSupersession {
                    status: Evidence(node.status.as_str().to_string()),
                    successors: Evidence(equals.into_iter().map(str::to_string).collect()),
                },
            ));
        }
        RuleRun::new(subjects, violations)
    }
}

/// Whether `node` may move to a status that ends its being in force.
fn can_be_retired(config: &Config, node: &Node) -> bool {
    let (kind, status) = (node.kind.as_str(), node.status.as_str());
    let any_terminal = |statuses: &[String]| statuses.iter().any(|s| config.is_terminal(s));
    match config.status_flow_for(kind) {
        Some(flow) => any_terminal(super::status_flow::declared(flow, status)),
        None => any_terminal(&config.allowed_statuses_for(kind)),
    }
}

/// The documents that supersede `id` themselves.
fn successors<'g>(graph: &'g Graph, id: &str) -> Vec<&'g str> {
    let succession = BTreeSet::from([SUCCESSION]);
    adjacent(graph, id, Direction::Incoming, Some(&succession))
}

/// Where the succession of a document leads.
struct Succession<'g> {
    /// On each path forward, the first document at its status.
    equals: BTreeSet<&'g str>,
    /// The documents passed on the way: one retired, or a proposal replaced
    /// before it was accepted, leaves the document replaced all the same.
    between: BTreeSet<&'g str>,
}

impl<'g> Succession<'g> {
    /// No live document at another status is a proposal to one that is itself
    /// where documents start, so a path ends there: what a later draft would
    /// replace is the document in force, not this one.
    fn of(graph: &'g Graph, config: &Config, node: &Node) -> Self {
        let starts = node.status.as_str() == config.initial_status_for(node.kind.as_str());
        let mut equals = BTreeSet::new();
        let mut between = BTreeSet::new();
        let mut frontier = successors(graph, &node.id);
        while let Some(next) = frontier.pop() {
            let Some(successor) = graph.node(next) else {
                continue;
            };
            if successor.status == node.status {
                equals.insert(next);
            } else if starts && !config.is_terminal(successor.status.as_str()) {
                continue;
            } else if between.insert(next) {
                frontier.extend(successors(graph, next));
            }
        }
        Self { equals, between }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, Graph, GraphMeta, ResolvedTarget};

    /// Documents `d0`, `d1`, … at these statuses, each superseding the one
    /// before it.
    fn chain(statuses: &[&str]) -> Graph {
        let config = Config::default();
        let parse = crate::parser::ParseConfig::new(&config);
        let doc = |(at, status): (usize, &&str)| {
            let text = format!("---\nid: d{at}\nstatus: {status}\n---\n");
            let path = std::path::PathBuf::from(format!("d{at}.md"));
            let parsed = crate::parser::parse_document(&path, &text, &parse);
            (
                format!("d{at}"),
                parsed.expect("a document that parses").node,
            )
        };
        let succeeds = |at: usize| {
            let older = ResolvedTarget::resolved(format!("d{}", at - 1));
            Edge::authored(
                format!("d{at}"),
                older,
                "supersedes",
                "frontmatter:supersedes",
            )
        };
        Graph::new(
            statuses.iter().enumerate().map(doc).collect(),
            (1..statuses.len()).map(succeeds).collect(),
            vec![],
            GraphMeta::default(),
        )
    }

    fn reported(graph: &Graph, config: &Config) -> Vec<String> {
        let ctx = crate::rules::test_ctx(graph, config);
        (UnfinishedSupersessionRule
            .check(&ctx)
            .violations
            .into_iter())
        .filter_map(|finding| finding.node_id)
        .collect()
    }

    /// Which live statuses come before acceptance is the project's own
    /// knowledge, so a successor at another one is left alone.
    #[test]
    fn a_predecessor_is_reported_while_its_succession_leads_to_its_own_status() {
        let config: Config = toml::from_str(
            "[statuses]\nallowed = [\"draft\", \"active\", \"superseded\"]\n\
             terminal = [\"superseded\"]\n",
        )
        .expect("a config that parses");
        for (statuses, found) in [
            (&["active", "active"][..], &["d0"][..]),
            (&["draft", "draft"], &["d0"]),
            (&["active", "draft"], &[]),
            (&["draft", "active"], &[]),
            (&["superseded", "active"], &[]),
            (&["active", "superseded"], &[]),
            (&["active", "superseded", "active"], &["d0"]),
            (&["active", "draft", "active"], &["d0"]),
            (&["draft", "active", "draft"], &[]),
            (&["draft", "superseded", "draft"], &["d0"]),
            (&["active", "active", "active"], &["d0", "d1"]),
        ] {
            assert_eq!(reported(&chain(statuses), &config), found, "{statuses:?}");
        }
    }

    /// A zero says the rule was handed nothing, which a project that finished
    /// every succession did not do.
    #[test]
    fn a_finished_supersession_is_one_it_judged() {
        let config = Config::default();
        let graph = chain(&["superseded", "active"]);
        let run = UnfinishedSupersessionRule.check(&crate::rules::test_ctx(&graph, &config));
        assert_eq!((run.subjects, run.violations.len()), (1, 0));
    }

    #[test]
    fn a_document_that_may_not_be_retired_is_asked_nothing() {
        let kind =
            "[[schema.overrides]]\nkinds = [\"generic\"]\nenums = { status = [\"active\"] }\n";
        let flow = "[statuses]\nallowed = [\"active\", \"deprecated\", \"superseded\"]\n\
                    terminal = [\"superseded\"]\n\
                    [[statuses.flow]]\ntransitions = { active = [\"deprecated\"] }\n";
        for config in [kind, flow] {
            let config: Config = toml::from_str(config).expect("a config that parses");
            let found = reported(&chain(&["active", "active"]), &config);
            assert!(found.is_empty(), "{found:?}");
        }
    }

    /// The pull request that accepts the successor leaves the predecessor's
    /// own record alone.
    #[test]
    fn a_diff_that_accepts_the_successor_answers_for_its_predecessor() {
        let config: Config = toml::from_str(
            "[statuses]\nallowed = [\"draft\", \"active\", \"superseded\"]\n\
             terminal = [\"superseded\"]\n",
        )
        .expect("a config that parses");
        let (before, after) = (chain(&["active", "draft"]), chain(&["active", "active"]));
        assert!(reported(&before, &config).is_empty());
        let ctx = crate::rules::test_ctx(&after, &config);
        let run = UnfinishedSupersessionRule.check(&ctx);
        let answered = |before| {
            let since =
                crate::diff::compute_diff(before, &after).touched("HEAD", &Default::default());
            UnfinishedSupersessionRule.touched_by(&ctx, &since, &run.violations[0])
        };
        assert!(answered(&before));
        assert!(!answered(&after));
    }
}
