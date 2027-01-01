//! Unified issue report — single query that surfaces every actionable
//! problem in the graph, so an AI agent can discover "what needs fixing"
//! in a single round-trip instead of composing four separate queries.
//!
//! All collectors defer to existing functions; this module is pure
//! composition and adds a summary aggregate.

use globset::GlobMatcher;
use jiff::civil::Date;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

use crate::config::{Config, UnresolvedPolicyRuleConfig, UnresolvedSeverity};
use crate::model::{
    Edge, Graph, Node, ResolvedTarget, TargetHistory, TargetRecord, UnresolvedCause,
};
use crate::rules::{RuleCoverage, SkippedRule, Violation, check_with_unresolved};

use super::detect::{OrphanEntry, StaleEntry, find_orphans, find_stale};

/// Stable category keys used in [`IssueSummary::by_category`] —
/// re-exported from the model so the config validator (reserved
/// `[[detection.unresolved_policy]]` row names) and this report read
/// one vocabulary.
pub use crate::model::edge::categories;

/// A single unresolved outgoing edge. Surfaced so the agent can fix the
/// dangling reference (rename, create missing doc, or delete the link).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct UnresolvedEdge {
    pub syntax: crate::model::edge::ReferenceSyntax,
    pub sought: Vec<String>,
    pub source: String,
    pub source_path: String,
    pub relation: String,
    pub raw_target: String,
    /// Human prose for [`UnresolvedEdge::cause`] — its `Display`
    /// rendering, so the typed cause and the prose can never disagree.
    pub reason: String,
    pub location: String,
    /// Typed classification of *why* the target failed to resolve.
    /// Lets consumers dispatch on cause without parsing
    /// [`UnresolvedEdge::reason`] strings — `Missing` vs.
    /// `ExcludedFromScope` drive different remediation (create vs.
    /// re-include / delete link), and frontmatter-id relations carry
    /// `IdNotFound` since they never had a path to stat. Named `cause`
    /// (not `kind`) to avoid colliding with a document's `kind`.
    pub cause: UnresolvedCause,
    pub source_protection: crate::model::ReferenceProtection,
    pub sources: Vec<crate::model::ReferenceSource>,
    /// What the project's history holds of the target: present where a policy
    /// row reads history and the project holds the target nowhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<TargetRecord>,
    /// Effective severity: the matching policy row's, else the unmatched
    /// `unresolved_reference` rule's as `rules.severity` and
    /// `rules.default_severity` place it.
    pub severity: UnresolvedSeverity,
    /// Name of the matching policy row; absent for the unmatched rule.
    /// Informational severity always names a policy row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_name: Option<String>,
}

/// Aggregate of actionable findings and informational references.
///
/// Typed listings and violations describe the same findings. Each warning or
/// error finding contributes once through its violation under `violation_<rule_id>`.
/// Every one from an unresolved edge also appears in `unresolved_edges`. An
/// informational reference is counted under its policy row's name, outside
/// `summary.total`, and `nodex query issues` lists it only under `--info`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueReport {
    pub orphans: Vec<OrphanEntry>,
    /// Absent where `[detection].stale_days` is not set, and staleness is not
    /// tracked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale: Option<Vec<StaleEntry>>,
    pub unresolved_edges: Vec<UnresolvedEdge>,
    /// What the rules that judge a record against its past compared it with.
    /// Absent where they compared it with no commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<crate::rules::ComparedWith>,
    pub violations: Vec<Violation>,
    /// Rules that the runner declined to evaluate, with their reason.
    /// Surfaced alongside violations so a consumer never has to guess
    /// "did this rule pass, or did it never run?".
    pub skipped_rules: Vec<SkippedRule>,
    /// What each evaluated rule had to run over — the other half of the
    /// registry census `skipped_rules` starts.
    pub rule_coverage: Vec<RuleCoverage>,
    pub summary: IssueSummary,
}

/// Counts by category for quick triage. Uses [`BTreeMap`] so the
/// serialized JSON key order is deterministic.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueSummary {
    pub total: usize,
    pub by_category: BTreeMap<String, usize>,
}

/// Build the full issue report — orphans, stale, unresolved edges, and
/// rule violations — in a single call. This composition exists so the
/// common AI-agent question "what's broken?" resolves in one round-trip
/// instead of four separate queries; every field can also be computed
/// by an external caller using the underlying APIs.
///
/// **Filesystem side effect.** Despite the "pure composition" framing,
/// this function is *not* pure over the graph alone: classifying
/// unresolved edges calls [`find_unresolved_edges`], which probes the
/// filesystem to distinguish "target file missing on disk" (`Missing`)
/// from "target file present but outside scan scope" (`ExcludedFromScope`). The probe
/// joins paths against `root` (and the source file's parent directory)
/// and never reads file contents; it cannot reach beyond the project
/// root by construction. The rule pass also runs every external rule's
/// program over the documents of its kinds, and fails where one could not
/// answer ([`crate::rules::external`]). Callers that need a graph-only
/// computation can read the individual sub-reports (`find_orphans`,
/// `find_stale`) directly.
pub fn find_issues(
    graph: &Graph,
    config: &Config,
    root: &Path,
    history: &crate::history::ProjectHistory,
    baseline: Option<&crate::rules::Comparison>,
    steps: Option<&[crate::ancestry::Step]>,
    today: Date,
) -> crate::error::Result<IssueReport> {
    let orphans = find_orphans(graph, config, today).entries;
    let stale = find_stale(graph, config, today).map(|outcome| outcome.entries);
    let probe = crate::builder::file_probe::FileProbe::default();
    let files = crate::builder::scanner::ProjectFiles::working_tree(root).with_probe(&probe);
    let diff = baseline.map(crate::rules::Comparison::diff);
    let unresolved_edges = find_unresolved_edges(graph, config, files, history, diff, steps);
    // The caller supplies the same baseline `check` runs under (the
    // CLI resolves `rules.immutable_baseline` exactly as `nodex check`
    // does), so the violations reported here and by a default `check`
    // never diverge; `None` leaves the diff-aware rules self-reporting
    // as skipped, same as a baseline-less `check`. The classification
    // computed above seeds the rule pass, so the per-row
    // `unresolved_reference` stat probes run once per report and the
    // violations derive from exactly the edges this report lists.
    let report = check_with_unresolved(
        graph,
        config,
        files,
        history,
        baseline.map_or(crate::rules::Since::None, crate::rules::Since::Baseline),
        steps,
        unresolved_edges.clone(),
        today,
    )?;

    let mut by_category: BTreeMap<String, usize> = BTreeMap::new();
    // Warning and error findings count through their violations. Informational
    // references have no rule record and count only under their policy name.
    for edge in &unresolved_edges {
        match edge.severity {
            UnresolvedSeverity::Warning => {}
            UnresolvedSeverity::Info => {
                let name = edge.policy_name.clone().expect(
                    "info severity is only assigned by a policy row, never the fallthrough",
                );
                *by_category.entry(name).or_insert(0) += 1;
            }
            UnresolvedSeverity::Error => {}
        }
    }
    for v in &report.violations {
        let key = format!("{}{}", categories::VIOLATION_PREFIX, v.rule_id);
        *by_category.entry(key).or_insert(0) += 1;
    }

    let total = report.violations.len();

    Ok(IssueReport {
        orphans,
        stale,
        unresolved_edges,
        baseline: report.baseline,
        violations: report.violations,
        skipped_rules: report.skipped_rules,
        rule_coverage: report.rule_coverage,
        summary: IssueSummary { total, by_category },
    })
}

/// Collect every edge whose target failed to resolve during build.
///
/// Walks every unresolved edge, refines its resolver-recorded
/// [`UnresolvedCause`] — consulting [`Graph::parse_failures`]
/// (`TargetUnparsed`) and a filesystem stat (`ExcludedFromScope` vs.
/// `Missing`) for body-link targets — and assigns each edge its
/// `[[detection.unresolved_policy]]` severity: rows are tried in
/// declared order, the first whose `cause` matches and whose `glob`
/// (when present) matches a normalized resolution candidate wins, and
/// an unmatched edge falls through to `warning`. Row globs were
/// compiled once at `Config::load`; the recompile here cannot fail.
pub fn find_unresolved_edges(
    graph: &Graph,
    config: &Config,
    files: crate::builder::scanner::ProjectFiles<'_>,
    history: &crate::history::ProjectHistory,
    diff: Option<&crate::diff::GraphDiff>,
    steps: Option<&[crate::ancestry::Step]>,
) -> Vec<UnresolvedEdge> {
    let probe = crate::builder::file_probe::FileProbe::default();
    let files = files.with_probe(&probe);
    let policy = Policy::of(config);
    let mut locks =
        crate::rules::reference_protection::ReferenceLocks::new(graph, config, diff, steps);
    let mut entries: Vec<UnresolvedEdge> = graph
        .edges()
        .iter()
        .filter_map(|edge| {
            unresolved_from(
                graph,
                edge,
                config,
                files,
                history.recorded(),
                &policy,
                &mut locks,
            )
        })
        .collect();

    entries.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.relation.cmp(&b.relation))
            .then_with(|| a.raw_target.cmp(&b.raw_target))
    });

    entries
}

fn unresolved_from(
    graph: &Graph,
    edge: &Edge,
    config: &Config,
    files: crate::builder::scanner::ProjectFiles<'_>,
    recorded: Option<&crate::builder::resolver::Bindings>,
    policy: &Policy<'_>,
    locks: &mut crate::rules::reference_protection::ReferenceLocks<'_>,
) -> Option<UnresolvedEdge> {
    let source_node = graph.nodes().get(&edge.source);
    let Classified {
        raw,
        sought,
        cause,
        history,
        row,
    } = classify(edge, source_node, config, files, recorded, policy)?;
    let source_path = source_node
        .map(|n| crate::path_guard::forward_string(&n.path))
        .unwrap_or_default();
    let sources = locks.sources(edge);
    let source_protection = crate::rules::reference_protection::protection(&sources);
    let severity = row.map_or_else(
        || match crate::rules::unresolved_reference::unmatched_severity(config) {
            crate::rules::Severity::Error => UnresolvedSeverity::Error,
            crate::rules::Severity::Warning => UnresolvedSeverity::Warning,
        },
        |row| row.severity,
    );
    Some(UnresolvedEdge {
        syntax: edge.syntax(),
        sought: sought.names().to_vec(),
        source: edge.source.clone(),
        source_path,
        relation: edge.relation.clone(),
        raw_target: raw.to_string(),
        reason: cause.to_string(),
        location: edge.location.clone(),
        cause,
        source_protection,
        sources,
        history,
        severity,
        policy_name: row.map(|row| row.name.clone()),
    })
}

/// What an unresolved edge is, and the policy row that claims it.
struct Classified<'a> {
    raw: &'a str,
    sought: crate::builder::resolver::Sought,
    cause: UnresolvedCause,
    history: Option<TargetRecord>,
    row: Option<&'a UnresolvedPolicyRuleConfig>,
}

/// `None` where `edge` resolves.
fn classify<'a>(
    edge: &'a Edge,
    source_node: Option<&Node>,
    config: &Config,
    files: crate::builder::scanner::ProjectFiles<'_>,
    recorded: Option<&crate::builder::resolver::Bindings>,
    policy: &Policy<'a>,
) -> Option<Classified<'a>> {
    let ResolvedTarget::Unresolved { raw, cause } = &edge.target else {
        return None;
    };
    let (sought, cause) = refine_unresolved(edge, raw, *cause, source_node, config, files);
    // Whether the build's own lookup, run against every binding a recorded
    // revision offered, would have bound the reference.
    let history = recorded.filter(|_| cause.target_absent()).map(|recorded| {
        let source_dir = source_node
            .and_then(|node| node.path.parent())
            .unwrap_or_else(|| Path::new(""));
        match crate::builder::resolver::resolve_target(
            edge.syntax(),
            raw,
            &edge.relation,
            source_dir,
            recorded,
            &config.parser.extensions,
        ) {
            ResolvedTarget::Resolved { id } => TargetRecord::Recorded { id },
            ResolvedTarget::Unresolved { .. } => TargetRecord::Unrecorded,
        }
    });
    let row = policy.claiming(
        cause,
        &edge.relation,
        sought.names(),
        source_node,
        history.as_ref().map(TargetRecord::history),
    );
    Some(Classified {
        raw,
        sought,
        cause,
        history,
        row,
    })
}

/// The `[[detection.unresolved_policy]]` rows in declared order, each with its
/// glob compiled.
struct Policy<'a>(Vec<(&'a UnresolvedPolicyRuleConfig, Option<GlobMatcher>)>);

impl<'a> Policy<'a> {
    fn of(config: &'a Config) -> Self {
        let rows = config.detection.unresolved_policy.iter();
        Self(
            rows.map(|row| {
                let matcher = row.glob.as_deref().map(|glob| {
                    globset::Glob::new(glob)
                        .expect("validated by Config::load")
                        .compile_matcher()
                });
                (row, matcher)
            })
            .collect(),
        )
    }

    /// The first row every axis of which admits the edge: `cause` (why the
    /// lookup failed), `relations` (which relation carries the reference —
    /// empty admits every one), `glob` (which name the resolution sought,
    /// matching any of them; load-time validation confines a glob to causes
    /// that sought a name at all), `source_kinds` and `source_statuses` (the
    /// kind and status of the document holding the reference), and `history`
    /// (what the project's history holds of a target the project holds
    /// nowhere).
    fn claiming(
        &self,
        cause: UnresolvedCause,
        relation: &str,
        sought: &[String],
        source: Option<&Node>,
        history: Option<TargetHistory>,
    ) -> Option<&'a UnresolvedPolicyRuleConfig> {
        self.0.iter().find_map(|(row, matcher)| {
            (row.cause == cause
                && row.matches_relation(relation)
                && row.admits_source_kind(source.map(|node| node.kind.as_str()))
                && row.admits_source_status(source.map(|node| node.status.as_str()))
                && row.admits_history(history)
                && matcher
                    .as_ref()
                    .is_none_or(|matcher| sought.iter().any(|name| matcher.is_match(name))))
            .then_some(*row)
        })
    }
}

/// The references a move leaves as they are written: those that, left, a row
/// saying `rename = "keep"` claims in the project the move makes. Asked of the
/// classification `check` reports by, so a reference is kept exactly where the
/// row then speaks for it.
pub struct KeptReferences<'a> {
    config: &'a Config,
    policy: Policy<'a>,
    history: &'a crate::history::ProjectHistory,
    files: crate::builder::scanner::ProjectFiles<'a>,
    after: &'a crate::builder::resolver::Bindings,
}

impl<'a> KeptReferences<'a> {
    /// `files` and `after` are the project the move makes, and what it offers
    /// a reference to bind to.
    pub fn new(
        config: &'a Config,
        history: &'a crate::history::ProjectHistory,
        files: crate::builder::scanner::ProjectFiles<'a>,
        after: &'a crate::builder::resolver::Bindings,
    ) -> Self {
        Self {
            config,
            policy: Policy::of(config),
            history,
            files,
            after,
        }
    }

    /// Whether the text of `source` stays naming `path`: a path no syntax makes
    /// a reference is asked about as the plainest one.
    pub fn keeps_mention(&self, source: &Node, path: &str) -> bool {
        let relation = crate::model::edge::BODY_REFERENCE_RELATION.to_string();
        self.keeps(
            source,
            crate::model::RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: path.to_string(),
                location: crate::model::ReferenceLocation::Frontmatter {
                    field: relation.clone(),
                },
                relation,
            },
        )
    }

    /// Whether `reference`, written in `source`, stays as it is.
    pub(crate) fn keeps(&self, source: &Node, reference: crate::model::RawEdge) -> bool {
        crate::builder::resolver::resolve_edges(
            &source.id,
            vec![reference],
            &source.path,
            self.after,
            &self.config.parser.extensions,
        )
        .iter()
        .filter_map(|edge| {
            classify(
                edge,
                Some(source),
                self.config,
                self.files,
                self.history.recorded(),
                &self.policy,
            )?
            .row
            .map(|row| row.rename)
        })
        .any(|rename| rename == crate::config::RepointPolicy::Keep)
    }
}

/// What the resolution of `edge`, a reference to `raw` left unresolved with
/// `cause`, looked up, and the cause as every surface reports it. The names
/// come from the resolver's own dispatch, in the plane the relation resolves
/// in, so no caller disagrees with the build about what the reference was for.
pub(crate) fn refine_unresolved(
    edge: &Edge,
    raw: &str,
    cause: UnresolvedCause,
    source: Option<&Node>,
    config: &Config,
    files: crate::builder::scanner::ProjectFiles<'_>,
) -> (crate::builder::resolver::Sought, UnresolvedCause) {
    let sought = crate::builder::resolver::sought_names(
        edge.syntax(),
        raw,
        &edge.relation,
        source.map(|node| node.path.as_path()),
        &config.parser.extensions,
    );
    let cause = classify_unresolved(
        cause,
        sought.paths(),
        files,
        crate::model::edge::is_path_only_relation(&edge.relation),
    );
    (sought, cause)
}

/// Refine the build-recorded [`UnresolvedCause`]. Only the path-shaped
/// [`UnresolvedCause::Missing`] — a path that is no document of the graph,
/// graphed or not (the build records an unparsed one as `TargetUnparsed`) —
/// is refined, through the one probe that stats the disk: content that
/// exists there is exclusion (for the path-only relation, a covered directory, which
/// is out-of-graph by nature); the fall-through remains `Missing`. Every other cause is final
/// at the refusal site.
fn classify_unresolved(
    cause: UnresolvedCause,
    candidates: &[String],
    files: crate::builder::scanner::ProjectFiles<'_>,
    admit_dirs: bool,
) -> UnresolvedCause {
    match cause {
        UnresolvedCause::Missing if target_exists_on_disk(candidates, files, admit_dirs) => {
            UnresolvedCause::ExcludedFromScope
        }
        cause => cause,
    }
}

/// True if any normalized resolution candidate exists under `root` —
/// a regular file, or (for the path-only relation) a directory. The
/// candidates are the exact set the resolver tried
/// ([`crate::builder::resolver::normalized_resolution_candidates`]) —
/// already root-contained (escaping interpretations are dropped at
/// candidate generation, so a `../sibling.md` link can never stat a
/// file *outside* the project and be misclassified as
/// `ExcludedFromScope`), so an extension-less `[[guide]]` whose
/// `guide.md` is excluded from scope classifies as `ExcludedFromScope`,
/// not a generic `Missing`. The probe itself is the shared
/// case-sensitive ladder probe
/// ([`crate::builder::resolver::first_candidate_on_disk`]).
fn target_exists_on_disk(
    candidates: &[String],
    files: crate::builder::scanner::ProjectFiles<'_>,
    admit_dirs: bool,
) -> bool {
    crate::builder::resolver::first_candidate_on_disk(candidates, files, admit_dirs).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GraphMeta, Kind, Node, Status};
    use indexmap::IndexMap;
    use jiff::ToSpan;
    use std::path::PathBuf;

    fn node(id: &str) -> Node {
        node_at(id, &format!("{id}.md"))
    }

    fn node_at(id: &str, path: &str) -> Node {
        Node {
            id: id.to_string(),
            path: PathBuf::from(path),
            title: id.to_string(),
            kind: Kind::new("generic"),
            status: Status::new("active"),
            created: None,
            updated: None,
            reviewed: None,
            owner: None,
            supersedes: vec![],
            superseded_by: None,
            implements: vec![],
            related: vec![],
            tags: vec![],
            covers: vec![],
            orphan_ok: true, // skip orphan detection
            attrs: Default::default(),
            frontmatter_relations: Default::default(),
            body_hash: String::new(),
            body_lines_hash: Vec::new(),
            body_start_line: 1,
            content_hash: String::new(),
            parse_issues: vec![],
            inferred_fields: vec![],
        }
    }

    fn graph_of(nodes: Vec<Node>, edges: Vec<Edge>) -> Graph {
        let mut map = IndexMap::new();
        for n in nodes {
            map.insert(n.id.clone(), n);
        }
        Graph::new(map, edges, Vec::new(), GraphMeta::default())
    }

    fn dangling(source: &str, raw: &str, relation: &str) -> Edge {
        Edge::authored(
            source,
            ResolvedTarget::unresolved(raw, UnresolvedCause::Missing),
            relation,
            "L1",
        )
    }

    /// An id relation naming no node — what the builder leaves for a
    /// `supersedes:` / `related:` / `superseded_by:` value it cannot bind.
    fn dangling_id(source: &str, raw: &str, relation: &str) -> Edge {
        Edge::authored(
            source,
            ResolvedTarget::unresolved(raw, UnresolvedCause::IdNotFound),
            relation,
            format!("frontmatter:{relation}"),
        )
    }

    fn row(
        name: &str,
        cause: UnresolvedCause,
        glob: Option<&str>,
        severity: UnresolvedSeverity,
    ) -> UnresolvedPolicyRuleConfig {
        row_for(name, cause, &[], glob, severity)
    }

    fn row_for(
        name: &str,
        cause: UnresolvedCause,
        relations: &[&str],
        glob: Option<&str>,
        severity: UnresolvedSeverity,
    ) -> UnresolvedPolicyRuleConfig {
        UnresolvedPolicyRuleConfig {
            name: name.to_string(),
            cause,
            relations: relations.iter().map(|r| (*r).to_string()).collect(),
            glob: glob.map(str::to_string),
            source_kinds: Vec::new(),
            source_statuses: Vec::new(),
            history: None,
            rename: Default::default(),
            severity,
        }
    }

    fn policy_config(rows: Vec<UnresolvedPolicyRuleConfig>) -> Config {
        let mut config = Config::default();
        config.detection.unresolved_policy = rows;
        config
    }

    /// Whether `raw`, written from `source`, names a file on disk —
    /// builds the shared candidate ladder and runs the classifier's
    /// disk probe over it, so the tests below assert exactly what the
    /// classifier sees.
    fn on_disk(
        raw: &str,
        source: Option<&Path>,
        root: &Path,
        extensions: &[String],
        document_ref: bool,
    ) -> bool {
        let candidates = crate::builder::resolver::normalized_resolution_candidates(
            crate::model::edge::ReferenceSyntax::Pattern,
            raw,
            source,
            extensions,
            document_ref,
        );
        target_exists_on_disk(
            &candidates,
            crate::builder::scanner::ProjectFiles::working_tree(root),
            !document_ref,
        )
    }

    fn classify(
        cause: UnresolvedCause,
        raw: &str,
        source: Option<&Path>,
        root: &Path,
        extensions: &[String],
        document_ref: bool,
    ) -> UnresolvedCause {
        let candidates = crate::builder::resolver::normalized_resolution_candidates(
            crate::model::edge::ReferenceSyntax::Pattern,
            raw,
            source,
            extensions,
            document_ref,
        );
        classify_unresolved(
            cause,
            &candidates,
            crate::builder::scanner::ProjectFiles::working_tree(root),
            !document_ref,
        )
    }

    /// The classifier answers about the project its graph describes, not
    /// the tree on disk.
    ///
    /// A write gate judges a proposal before anything is written, so for
    /// every path the proposal speaks about the two disagree by
    /// construction — and the disagreement is not cosmetic: it decides
    /// which `[[detection.unresolved_policy]]` row an edge lands on, and so
    /// whether the seam refuses the write or waves it through. `rename`
    /// removing a document is the case that matters: the file is still
    /// there while the gate runs.
    #[test]
    fn the_disk_probe_answers_about_the_proposed_project() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(root.path().join("docs")).unwrap();
        std::fs::write(root.path().join("docs/target.md"), "x").unwrap();
        let extensions = vec![".md".to_string()];
        let source = PathBuf::from("docs/ref.md");

        let probe = |overlay: &[(PathBuf, crate::builder::scanner::Proposed)]| {
            let candidates = crate::builder::resolver::normalized_resolution_candidates(
                crate::model::edge::ReferenceSyntax::Pattern,
                "target.md",
                Some(source.as_path()),
                &extensions,
                true,
            );
            classify_unresolved(
                UnresolvedCause::Missing,
                &candidates,
                crate::builder::scanner::ProjectFiles::proposed(root.path(), overlay),
                false,
            )
        };

        // On disk and unspoken for: something is there the graph excludes.
        assert_eq!(probe(&[]), UnresolvedCause::ExcludedFromScope);
        // The proposal takes it away, and the proposal is what is judged.
        assert_eq!(
            probe(&[(
                PathBuf::from("docs/target.md"),
                crate::builder::scanner::Proposed::Absent,
            )]),
            UnresolvedCause::Missing
        );
        // And the other direction: a path the proposal creates is there for
        // every question asked of the project it produces.
        assert!(!root.path().join("docs/fresh.md").exists());
        let candidates = crate::builder::resolver::normalized_resolution_candidates(
            crate::model::edge::ReferenceSyntax::Pattern,
            "fresh.md",
            Some(source.as_path()),
            &extensions,
            true,
        );
        assert_eq!(
            classify_unresolved(
                UnresolvedCause::Missing,
                &candidates,
                crate::builder::scanner::ProjectFiles::proposed(
                    root.path(),
                    &[(
                        PathBuf::from("docs/fresh.md"),
                        crate::builder::scanner::Proposed::Content(String::new()),
                    )],
                ),
                false,
            ),
            UnresolvedCause::ExcludedFromScope
        );
    }

    #[test]
    fn escaping_link_is_not_classified_as_on_disk() {
        // A `../secret.md` link must NOT be reported as on-disk (and so
        // `ExcludedFromScope`) just because a same-named file exists as a
        // sibling of the project root — that would hide a broken link
        // from the issue count. The escaping candidate is rejected; only
        // the in-root interpretation may stat.
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(base.path().join("secret.md"), "x").unwrap();

        assert!(
            !on_disk(
                "../secret.md",
                Some(Path::new("a.md")),
                &root,
                &[".md".to_string()],
                true,
            ),
            "a link escaping the project root must not count as on-disk"
        );

        // The in-root interpretation still resolves through `..`.
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/real.md"), "x").unwrap();
        assert!(
            on_disk(
                "../docs/real.md",
                Some(Path::new("guides/g.md")),
                &root,
                &[".md".to_string()],
                true,
            ),
            "an in-root `..` path must still resolve"
        );
    }

    #[test]
    fn target_exists_on_disk_is_case_sensitive() {
        // A link whose spelling differs only in letter case from a real
        // file is a broken link, not an excluded-from-scope one — on a
        // case-insensitive filesystem `is_file` would falsely match it
        // and the cause classifier would hide it from the broken count.
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("proj");
        std::fs::create_dir_all(root.join("docs/guides")).unwrap();
        std::fs::write(root.join("docs/guides/intro.md"), "x").unwrap();

        // Exact spelling: present on disk.
        assert!(on_disk(
            "docs/guides/intro.md",
            None,
            &root,
            &[".md".to_string()],
            true,
        ));
        // Case-mismatched parent component: NOT a match (broken link),
        // on case-sensitive and case-insensitive filesystems alike.
        assert!(!on_disk(
            "docs/GUIDES/intro.md",
            None,
            &root,
            &[".md".to_string()],
            true,
        ));
        assert_eq!(
            classify(
                UnresolvedCause::Missing,
                "docs/GUIDES/intro.md",
                None,
                &root,
                &[".md".to_string()],
                true,
            ),
            UnresolvedCause::Missing,
        );
    }

    #[test]
    fn target_exists_on_disk_applies_the_extension_ladder() {
        // An extension-less `[[guide]]` whose `guide.md` is on disk (but
        // excluded from the graph) must be seen as on-disk — the probe
        // mirrors the resolver's extension append, so the cause classifies
        // as `ExcludedFromScope`, not a generic `Missing`.
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("proj");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/guide.md"), "x").unwrap();

        assert!(
            on_disk("docs/guide", None, &root, &[".md".to_string()], true),
            "an extension-less target must match `docs/guide.md` via the extension ladder"
        );
        assert_eq!(
            classify(
                UnresolvedCause::Missing,
                "docs/guide",
                None,
                &root,
                &[".md".to_string()],
                true,
            ),
            UnresolvedCause::ExcludedFromScope,
        );

        // A `covers` target (document_ref = false) is path-only: it must
        // NOT extension-append, so `docs/guide` does not match
        // `docs/guide.md` — mirroring the resolver's `covers` handling
        // exactly via the shared candidate generator.
        assert!(
            !on_disk("docs/guide", None, &root, &[".md".to_string()], false),
            "covers must not extension-append in the disk probe"
        );
    }

    #[test]
    fn finds_unresolved_edges() {
        let graph = graph_of(
            vec![node("a")],
            vec![Edge::authored(
                "a",
                ResolvedTarget::unresolved("missing.md", UnresolvedCause::Missing),
                "references",
                "L42",
            )],
        );

        let unresolved = find_unresolved_edges(
            &graph,
            &Config::default(),
            crate::builder::scanner::ProjectFiles::working_tree(Path::new(".")),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].source, "a");
        assert_eq!(unresolved[0].raw_target, "missing.md");
        // The target doesn't exist on disk under the test root, so the
        // probes leave `Missing` standing; `reason` is its prose.
        assert_eq!(unresolved[0].cause, UnresolvedCause::Missing);
        assert_eq!(unresolved[0].reason, UnresolvedCause::Missing.to_string());
    }

    /// Every finding the report lists is gated by a rule, and counted
    /// through that rule exactly once. The typed listings are detail
    /// attached to violations, not a second set of findings — and this
    /// is where that stays true, because the type cannot hold it: a
    /// detector added to [`IssueReport`] without a rule to gate it
    /// would go uncounted, and one added to `summary.total` beside its
    /// rule would be counted twice, which is what the report did to
    /// `stale` before `orphan` joined it.
    ///
    /// The fixture makes both errors visible at once: one document is
    /// orphaned *and* stale, so a double count reads 4 where the truth
    /// is 2, and an uncounted detector reads 1.
    #[test]
    fn every_listed_finding_is_counted_once_through_its_rule() {
        let today = crate::test_today();
        let mut config = Config::default();
        config.detection.stale_days = Some(180);
        let mut both = node("both-problems");
        both.orphan_ok = false;
        both.reviewed = Some(today - 300.days());
        let graph = graph_of(
            vec![both],
            vec![Edge::authored(
                "both-problems",
                ResolvedTarget::unresolved("gone.md", UnresolvedCause::Missing),
                "references",
                "L1",
            )],
        );
        let report = find_issues(
            &graph,
            &config,
            Path::new("."),
            &crate::rules::UNMEASURED,
            None,
            None,
            today,
        )
        .unwrap();

        let gated = |rule: &str| -> Vec<&str> {
            report
                .violations
                .iter()
                .filter(|v| v.rule_id == rule)
                .map(|v| {
                    v.node_id
                        .as_deref()
                        .unwrap_or_else(|| panic!("{rule} finding names no document: {v:?}"))
                })
                .collect()
        };
        let orphans: Vec<&str> = report.orphans.iter().map(|o| o.node.id.as_str()).collect();
        let stale: Vec<&str> = report
            .stale
            .iter()
            .flatten()
            .map(|s| s.node.id.as_str())
            .collect();
        assert_eq!(
            gated("orphan"),
            orphans,
            "every listed orphan has its gate record"
        );
        assert_eq!(
            gated("stale_review"),
            stale,
            "every listed stale document has its gate record"
        );

        let counted: usize = report
            .summary
            .by_category
            .iter()
            .filter(|(key, _)| {
                key.starts_with(categories::VIOLATION_PREFIX) || *key == categories::UNRESOLVED_EDGE
            })
            .map(|(_, count)| count)
            .sum();
        assert_eq!(
            report.summary.total, counted,
            "total is the counted categories and nothing else: {:?}",
            report.summary
        );
        assert_eq!(
            report.summary.total, 3,
            "one orphan + one stale + one unresolved edge, each once: {:?}",
            report.summary
        );
    }

    #[test]
    fn empty_graph_has_no_issues() {
        let graph = graph_of(vec![], vec![]);
        let report = find_issues(
            &graph,
            &Config::default(),
            Path::new("."),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(report.summary.total, 0);
        assert!(report.summary.by_category.is_empty());
    }

    #[test]
    fn summary_counts_are_additive() {
        let graph = graph_of(
            vec![node("a")],
            vec![
                Edge::authored(
                    "a",
                    ResolvedTarget::unresolved("x.md", UnresolvedCause::Missing),
                    "references",
                    "L1",
                ),
                Edge::authored(
                    "a",
                    ResolvedTarget::unresolved("y.md", UnresolvedCause::Missing),
                    "references",
                    "L2",
                ),
            ],
        );
        let report = find_issues(
            &graph,
            &Config::default(),
            Path::new("."),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(report.unresolved_edges.len(), 2);
        assert_eq!(
            report.summary.by_category["violation_unresolved_reference"],
            2
        );
    }

    #[test]
    fn policy_first_match_wins() {
        // Two rows match the same edge; declaration order decides.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node("a")],
            vec![dangling("a", "specs/x.md", "references")],
        );

        let narrow_first = policy_config(vec![
            row(
                "ephemeral-specs",
                UnresolvedCause::Missing,
                Some("specs/**"),
                UnresolvedSeverity::Info,
            ),
            row(
                "any-missing",
                UnresolvedCause::Missing,
                Some("**"),
                UnresolvedSeverity::Error,
            ),
        ]);
        let edges = find_unresolved_edges(
            &graph,
            &narrow_first,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(edges[0].severity, UnresolvedSeverity::Info);
        assert_eq!(edges[0].policy_name.as_deref(), Some("ephemeral-specs"));

        let broad_first = policy_config(vec![
            row(
                "any-missing",
                UnresolvedCause::Missing,
                Some("**"),
                UnresolvedSeverity::Error,
            ),
            row(
                "ephemeral-specs",
                UnresolvedCause::Missing,
                Some("specs/**"),
                UnresolvedSeverity::Info,
            ),
        ]);
        let edges = find_unresolved_edges(
            &graph,
            &broad_first,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(edges[0].severity, UnresolvedSeverity::Error);
        assert_eq!(edges[0].policy_name.as_deref(), Some("any-missing"));
    }

    #[test]
    fn a_relation_row_separates_a_structural_edge_from_a_prose_citation() {
        // The two references name the same dead id for the same reason,
        // and only the relation tells them apart: a project keeps a
        // point-in-time citation informational while a successor that
        // does not exist stays a defect. No other axis can express it —
        // the cause is one and the target is the same string.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node_at("a", "docs/a.md"), node_at("b", "docs/b.md")],
            vec![
                dangling("a", "spec-old", "references"),
                dangling_id("b", "spec-old", "superseded_by"),
            ],
        );
        let config = policy_config(vec![
            row_for(
                "dead-successor",
                UnresolvedCause::IdNotFound,
                &["superseded_by"],
                None,
                UnresolvedSeverity::Error,
            ),
            row_for(
                "point-in-time",
                UnresolvedCause::Missing,
                &["references"],
                Some("docs/spec-*"),
                UnresolvedSeverity::Info,
            ),
        ]);

        let edges = find_unresolved_edges(
            &graph,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        let by_source = |source: &str| {
            edges
                .iter()
                .find(|e| e.source == source)
                .expect("edge reported")
        };
        assert_eq!(by_source("a").severity, UnresolvedSeverity::Info);
        assert_eq!(by_source("a").policy_name.as_deref(), Some("point-in-time"));
        assert_eq!(by_source("b").severity, UnresolvedSeverity::Error);
        assert_eq!(
            by_source("b").policy_name.as_deref(),
            Some("dead-successor")
        );
    }

    #[test]
    fn a_relation_row_declines_an_edge_of_another_relation() {
        // Narrowing is a filter, not a preference: an edge outside the
        // row's relations falls through to the next row, and to the
        // built-in warning when no row claims it.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node_at("a", "docs/a.md")],
            vec![dangling_id("a", "spec-old", "related")],
        );
        let config = policy_config(vec![row_for(
            "dead-successor",
            UnresolvedCause::IdNotFound,
            &["superseded_by"],
            None,
            UnresolvedSeverity::Error,
        )]);

        let edges = find_unresolved_edges(
            &graph,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(edges[0].severity, UnresolvedSeverity::Warning);
        assert_eq!(edges[0].policy_name, None);
    }

    #[test]
    fn policy_glob_matches_the_id_an_id_relation_sought() {
        // An id relation looks up one name and it is the id verbatim, so
        // the glob selects on it exactly as it selects on a path — a
        // project can retire a family of purged records by name without
        // demoting every dangling id it has.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node_at("a", "docs/a.md")],
            vec![
                dangling_id("a", "spec-old", "related"),
                dangling_id("a", "adr-gone", "implements"),
            ],
        );
        let config = policy_config(vec![row(
            "purged-specs",
            UnresolvedCause::IdNotFound,
            Some("spec-*"),
            UnresolvedSeverity::Info,
        )]);

        let edges = find_unresolved_edges(
            &graph,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        let by_target = |raw: &str| {
            edges
                .iter()
                .find(|e| e.raw_target == raw)
                .expect("edge reported")
        };
        assert_eq!(by_target("spec-old").severity, UnresolvedSeverity::Info);
        assert_eq!(
            by_target("spec-old").policy_name.as_deref(),
            Some("purged-specs")
        );
        assert_eq!(by_target("adr-gone").severity, UnresolvedSeverity::Warning);
        assert_eq!(by_target("adr-gone").policy_name, None);
    }

    #[test]
    fn policy_glob_matches_normalized_source_relative_candidate() {
        // `../docs/x.md` written from `designs/a.md` *means* `docs/x.md`
        // — the glob matches the normalized root-relative resolution
        // candidate, which raw-target prefix matching gets wrong.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node_at("a", "designs/a.md")],
            vec![dangling("a", "../docs/x.md", "references")],
        );
        let config = policy_config(vec![row(
            "ephemeral-docs",
            UnresolvedCause::Missing,
            Some("docs/**"),
            UnresolvedSeverity::Info,
        )]);

        let edges = find_unresolved_edges(
            &graph,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].cause, UnresolvedCause::Missing);
        assert_eq!(edges[0].severity, UnresolvedSeverity::Info);
        assert_eq!(edges[0].policy_name.as_deref(), Some("ephemeral-docs"));
    }

    #[test]
    fn policy_glob_applies_extension_ladder_and_skips_it_for_covers() {
        // An extension-less document reference expands through the
        // extension ladder, so `docs/guide` matches a `docs/guide.md`
        // glob; a `covers` target is path-only and must not.
        let root = tempfile::tempdir().expect("tempdir");
        let config = policy_config(vec![row(
            "guide-links",
            UnresolvedCause::Missing,
            Some("docs/guide.md"),
            UnresolvedSeverity::Info,
        )]);

        let mut wikilink = dangling("a", "docs/guide", "references");
        for reference in &mut wikilink.references {
            reference.syntax = crate::model::edge::ReferenceSyntax::Wikilink;
        }
        let reference = graph_of(vec![node("a")], vec![wikilink]);
        let edges = find_unresolved_edges(
            &reference,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(edges[0].policy_name.as_deref(), Some("guide-links"));
        assert_eq!(edges[0].severity, UnresolvedSeverity::Info);

        let covers = graph_of(vec![node("a")], vec![dangling("a", "docs/guide", "covers")]);
        let edges = find_unresolved_edges(
            &covers,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(root.path()),
            &crate::rules::UNMEASURED,
            None,
            None,
        );
        assert_eq!(
            edges[0].policy_name, None,
            "covers must not extension-append into the row's glob"
        );
        assert_eq!(edges[0].severity, UnresolvedSeverity::Warning);
    }

    #[test]
    fn fallthrough_takes_the_unmatched_rules_severity_unattributed() {
        // Default policy has only the excluded_target row; a Missing
        // edge matches no row → warning, no policy_name, counted in
        // `summary.total` through `violation_unresolved_reference`.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node("a")],
            vec![dangling("a", "docs/x.md", "references")],
        );
        let report = find_issues(
            &graph,
            &Config::default(),
            root.path(),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();

        assert_eq!(report.unresolved_edges.len(), 1);
        assert_eq!(
            report.unresolved_edges[0].severity,
            UnresolvedSeverity::Warning
        );
        assert_eq!(report.unresolved_edges[0].policy_name, None);
        assert_eq!(
            report.summary.by_category["violation_unresolved_reference"],
            1
        );
        assert_eq!(report.summary.total, 1);

        let mut placed = Config::default();
        placed.rules.default_severity = crate::rules::Severity::Error;
        let report = find_issues(
            &graph,
            &placed,
            root.path(),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(
            report.unresolved_edges[0].severity,
            UnresolvedSeverity::Error
        );
    }

    #[test]
    fn info_edges_count_under_row_name_out_of_total() {
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node("a")],
            vec![dangling("a", "specs/x.md", "references")],
        );
        let config = policy_config(vec![row(
            "ephemeral-specs",
            UnresolvedCause::Missing,
            Some("specs/**"),
            UnresolvedSeverity::Info,
        )]);
        let report = find_issues(
            &graph,
            &config,
            root.path(),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();

        assert_eq!(report.unresolved_edges.len(), 1, "edge stays visible");
        assert_eq!(report.summary.by_category["ephemeral-specs"], 1);
        assert!(
            !report
                .summary
                .by_category
                .contains_key(categories::UNRESOLVED_EDGE)
        );
        assert_eq!(report.summary.total, 0, "info edges stay out of total");
    }

    #[test]
    fn error_edges_count_once_via_violation() {
        // An error-classified edge is gated through its violation —
        // listed in BOTH `unresolved_edges` (detail record) and
        // `violations` (gate record), but only the violation
        // increments `total`.
        let root = tempfile::tempdir().expect("tempdir");
        let graph = graph_of(
            vec![node("a")],
            vec![dangling("a", "docs/x.md", "references")],
        );
        let config = policy_config(vec![row(
            "broken-docs-link",
            UnresolvedCause::Missing,
            Some("docs/**"),
            UnresolvedSeverity::Error,
        )]);
        let report = find_issues(
            &graph,
            &config,
            root.path(),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();

        assert_eq!(report.unresolved_edges.len(), 1);
        assert_eq!(
            report.unresolved_edges[0].severity,
            UnresolvedSeverity::Error
        );
        assert_eq!(
            report.unresolved_edges[0].policy_name.as_deref(),
            Some("broken-docs-link")
        );
        let gate: Vec<_> = report
            .violations
            .iter()
            .filter(|v| v.rule_id == "unresolved_reference/broken-docs-link")
            .collect();
        assert_eq!(gate.len(), 1);
        assert!(
            !report
                .summary
                .by_category
                .contains_key(categories::UNRESOLVED_EDGE),
            "the error edge must not also count as a warning edge"
        );
        assert_eq!(
            report.summary.by_category["violation_unresolved_reference/broken-docs-link"],
            1
        );
        assert_eq!(report.summary.total, 1, "counted once, via the violation");
    }

    #[test]
    fn parse_failed_target_classifies_target_unparsed() {
        // The target exists on disk AND failed to parse — it is an in-scope
        // document that dropped, never `ExcludedFromScope` (the default info
        // row must not file a genuinely broken reference out of the total).
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(root.path().join("docs")).unwrap();
        std::fs::write(root.path().join("docs/broken.md"), "---\nbad").unwrap();
        std::fs::write(
            root.path().join("docs/a.md"),
            "---\nid: a\ntitle: A\n---\n[b](broken.md)\n",
        )
        .unwrap();
        let config = Config::default();
        let graph = crate::builder::build(root.path(), &config, true)
            .unwrap()
            .graph;

        let report = find_issues(
            &graph,
            &config,
            root.path(),
            &crate::rules::UNMEASURED,
            None,
            None,
            crate::test_today(),
        )
        .unwrap();
        let edge = report
            .unresolved_edges
            .iter()
            .find(|e| e.raw_target == "broken.md")
            .expect("edge reported");
        assert_eq!(edge.cause, UnresolvedCause::TargetUnparsed);
        // No default row matches it → counted fallthrough, like Missing.
        assert_eq!(edge.severity, UnresolvedSeverity::Warning);
        assert_eq!(edge.policy_name, None);
        assert_eq!(
            report.summary.by_category["violation_unresolved_reference"],
            1
        );
    }
}
