use schemars::JsonSchema;
use serde_json::{Map, Value};

pub mod body_immutable;
pub mod detail;
pub mod external;
pub mod freshness;
pub mod frontmatter_immutable;
pub mod git_drift;
pub mod graph_invariants;
pub mod naming;
pub mod orphan;
pub mod parse;
pub mod reference_protection;
pub mod removed_citation;
pub mod schema;
pub mod status_flow;
pub mod superseded_reference;
pub mod unfinished_supersession;
pub mod unresolved_reference;

use jiff::civil::Date;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use crate::builder::scanner::ProjectFiles;
use crate::config::Config;
use crate::diff::{GraphDiff, Touched};
use crate::error::{Error, Result};
use crate::model::Graph;

pub use detail::{DocumentPart, DriftHotspot, Evidence, ValueKind, ViolationDetails};

/// The project a pass is compared with: what changed since it, and the
/// documents it holds, which an external rule's program is handed.
#[derive(Debug, Clone)]
pub struct Comparison {
    diff: GraphDiff,
    documents: Arc<external::PriorDocuments>,
    /// The commit `before` was read from, and the ref naming it. `None` where
    /// it is the working tree a proposal is made on.
    at: Option<(String, String)>,
}

/// A commit a project was compared with.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct ComparedWith {
    /// The ref, as the config or the flag names it.
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// The commit read for it.
    pub commit: String,
    /// How many documents differ from that commit. At 0 every record was
    /// compared with itself, and nothing could have been found.
    pub changed: usize,
}

impl Comparison {
    /// `after` compared with `before`, whose documents are `documents`.
    pub fn new(before: &Graph, after: &Graph, documents: Arc<external::PriorDocuments>) -> Self {
        Self {
            diff: crate::diff::compute_diff(before, after),
            documents,
            at: None,
        }
    }

    /// This comparison, `before` having been read from `commit` as `git_ref`
    /// names it.
    pub fn with_commit(mut self, git_ref: &str, commit: &str) -> Self {
        self.at = Some((git_ref.to_string(), commit.to_string()));
        self
    }

    pub fn diff(&self) -> &GraphDiff {
        &self.diff
    }

    /// The commit the project was compared with, where it was one.
    pub fn compared_with(&self) -> Option<ComparedWith> {
        let (git_ref, commit) = self.at.clone()?;
        Some(ComparedWith {
            git_ref,
            commit,
            changed: self.diff.changed_ids().len(),
        })
    }
}

/// The diff a pass reads, and what the report answers over.
///
/// A diff does two jobs and a run may want either without the other.
/// It *activates* the diff-aware rules — a lock has to know what moved
/// — and it can *narrow* the report to the findings the diff answers
/// for, which is what an explicit `check --since <ref>` asks. A default
/// `check` under `rules.immutable_baseline` reads a diff to arm the
/// locks and still reports the whole project, so the two are not one
/// flag; and the reach (`RuleRun::subjects`) is never narrowed either
/// way, because a rule guards what it guards whatever slice is shown.
#[derive(Debug, Clone, Copy)]
pub enum Since<'a> {
    /// No diff: diff-aware rules skip and say so; the report is whole.
    None,
    /// A diff arms the diff-aware rules; the report is whole.
    Baseline(&'a Comparison),
    /// `baseline` feeds prior-state rules; `changes` independently narrows the
    /// report through `Rule::touched_by`. `since` names the report's source
    /// so Git-backed rules can ask about the selected commit range, and `gone`
    /// every file the change removed, in the graph or not.
    Narrowed {
        baseline: Option<&'a Comparison>,
        changes: &'a GraphDiff,
        since: &'a str,
        gone: &'a BTreeSet<String>,
    },
    /// The same two, for a report that answers for `changes`, a range or a
    /// proposal, by subtracting what its start carried: nothing is narrowed.
    Introduced {
        baseline: Option<&'a Comparison>,
        changes: &'a GraphDiff,
    },
}

impl<'a> Since<'a> {
    /// What the prior-state rules compare with, whether or not it narrows.
    fn baseline(self) -> Option<&'a Comparison> {
        match self {
            Since::None => None,
            Since::Baseline(baseline) => Some(baseline),
            Since::Narrowed { baseline, .. } | Since::Introduced { baseline, .. } => baseline,
        }
    }

    /// The diff those rules read.
    pub fn diff(self) -> Option<&'a GraphDiff> {
        self.baseline().map(Comparison::diff)
    }

    /// The change the report is asked about: a range's or a proposal's, else
    /// the one from the baseline.
    pub fn changes(self) -> Option<&'a GraphDiff> {
        match self {
            Since::Narrowed { changes, .. } | Since::Introduced { changes, .. } => Some(changes),
            Since::None | Since::Baseline(_) => self.diff(),
        }
    }
}

/// Provenance of a [`Rule`] — distinguishes nodex-shipped built-ins
/// from rules a config block declares. Consumers of `nodex export rules` use
/// this to render UIs that say "this rule disappears if the config
/// block is removed".
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    /// Rule code is part of nodex (e.g. `required_field`,
    /// `frontmatter_immutable`). May still be inert when its driving
    /// config is absent — in which case `registered_rules` omits it
    /// from the registry entirely.
    Builtin,
    /// One rule per config block (`external/<name>`). Removing the
    /// block removes the rule from the registry.
    Config,
}

/// Verify the runtime prerequisites of every opt-in rule. Today only
/// `git_drift_threshold` has any (git on PATH + a git work tree
/// containing `root`). Call once after [`Config::load`] and before any
/// command that could exercise the rules — failures surface as
/// [`Error::Config`] so the operator sees `CONFIG_ERROR` and exit 2,
/// not a buried check violation.
///
/// Resolving the binding *is* the probe: [`crate::git::Repository`] has
/// no representation for an unusable environment, so the two states this
/// reports — no git, or no work tree — are exactly the two states in
/// which the rule cannot measure.
///
/// An `unresolved_policy` row's `history` is not checked here: only the
/// commands that classify unresolved references read it, and they refuse
/// where they read it ([`crate::history::ProjectHistory`]), so a command
/// that never asks — a search, a classification — still answers in a
/// clone that cannot.
pub fn preflight(config: &Config, root: &Path) -> Result<()> {
    if config.detection.git_drift_threshold.is_some() {
        let reason = match crate::git::Repository::discover(root) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => format!("no git work tree was found for {}", root.display()),
            Err(e) => format!("its repository could not be resolved ({e})"),
        };
        return Err(Error::Config(format!(
            "detection.git_drift_threshold is set but {reason}; \
             install git and run inside a git work tree, or remove the threshold"
        )));
    }
    Ok(())
}

/// Severity of a rule violation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

/// A single rule violation. Every field is built only from deterministic
/// graph and config data, so two passes over one project produce the same
/// findings — which is what lets the proposal gates diff them
/// ([`introduced_violations`], pairing on a `finding_identity` rather than
/// on the whole struct: a document that moved is the same document).
///
/// `message` is a rendered projection of `details`
/// ([`ViolationDetails::render_message`]); `details` is the typed,
/// machine-actionable cause an agent branches on. They are kept in lock
/// step by the single constructor [`Violation::new`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct Violation {
    pub rule_id: String,
    pub severity: Severity,
    pub node_id: Option<String>,
    pub path: Option<String>,
    pub message: String,
    pub details: ViolationDetails,
}

impl Violation {
    /// Build a violation from its typed cause, rendering the human
    /// `message` from `details` so the prose and the structured payload
    /// are one source. Every rule constructs violations through here.
    pub fn new(
        rule_id: impl Into<String>,
        severity: Severity,
        node_id: Option<String>,
        path: Option<String>,
        details: ViolationDetails,
    ) -> Self {
        let message = details.render_message();
        Self {
            rule_id: rule_id.into(),
            severity,
            node_id,
            path,
            message,
            details,
        }
    }

    /// State what this finding is about by the id `change` leaves its
    /// document with. `message` keeps the words the rule gave it.
    pub(crate) fn follow_id(&mut self, change: crate::mutate::IdChange<'_>) {
        if let Some(id) = &mut self.node_id
            && id == change.from
        {
            *id = change.to.to_string();
        }
        self.details.follow_id(change);
    }
}

/// Everything a [`Rule`] is allowed to read while evaluating. Bundling
/// these into a single context lets the trait grow new inputs (file
/// mtime cache, git history reader, …) without churning every
/// implementor's signature.
#[derive(Clone, Copy)]
pub struct RuleContext<'a> {
    pub graph: &'a Graph,
    pub config: &'a Config,
    /// Where the project's bytes are for this pass. A rule that probes the
    /// filesystem asks through this rather than joining `root` itself, so a
    /// pass over an overlay build's graph measures the project that graph
    /// describes instead of the tree on disk. `files.root()` is the root for
    /// everything else.
    pub files: ProjectFiles<'a>,
    /// What git says about the project, supplied by the caller rather than
    /// resolved per pass ([`crate::history::ProjectHistory`]).
    pub history: &'a crate::history::ProjectHistory,
    /// Structural delta from a past ref to the current graph. `None`
    /// when no diff context is available; `Some(_)` when `check` has one
    /// from `--since <ref>` or a configured `rules.immutable_baseline`.
    /// Rules whose semantic requires "this is what changed" (e.g.
    /// `frontmatter_immutable`) declare themselves non-applicable via
    /// [`Rule::is_applicable`] when this is `None`.
    pub since: Option<&'a GraphDiff>,
    /// History one step at a time, for the rules that judge how records
    /// move ([`Rule::judges_steps`]): the uncommitted change against the
    /// commits it will be committed onto, preceded by each commit a `--since`
    /// range adds. Proposals use the step their overlay would commit. `None`
    /// outside a Git work tree or when no applicable rule needs history.
    pub steps: Option<&'a [crate::ancestry::Step]>,
    /// The date every date-relative rule measures against, resolved once
    /// per pass by the caller. A rule reads this rather than the system
    /// clock so a pass is a pure function of its inputs: the same graph
    /// checked against the same date yields the same report, on any
    /// machine and on any day.
    pub today: Date,
    /// What each external rule's program answered for this pass, asked
    /// before any rule runs ([`external::ExternalAnswers`]).
    pub external: &'a external::ExternalAnswers,
    /// The citations the change broke, read before any rule runs; `None`
    /// where there is no change to ask.
    pub broken_citations: Option<&'a [crate::citations::BrokenCitation]>,
}

/// Whether a lock block holds a record of `kind` at `status`: its kind
/// filter admits the kind and [`Config::lock_arms`] arms it at the status.
/// The one reading of a block against a record — the locks' reach and
/// verdicts, the write seam refusing to destroy a frozen record, and
/// `superseded_reference` asking which citations a lock holds — each caller
/// passing the frame it judges in.
pub(crate) fn lock_holds(
    config: &Config,
    lock: crate::config::LockArming<'_>,
    kind: &str,
    status: &str,
) -> bool {
    crate::model::kind_allowed(lock.kinds, kind)
        && config.lock_arms(lock.trigger, lock.statuses, status)
}

/// Why a lock has no baseline to compare against this run, for both lock
/// families. A configured `rules.immutable_baseline` that supplied none is
/// inert for a reason the `baseline_inert` warning beside it names, so sending
/// the operator to set the key they already set would point at the wrong fix.
pub(crate) fn lock_skip_reason(config: &Config) -> String {
    match &config.rules.immutable_baseline {
        Some(baseline) => format!(
            "{} {baseline:?} supplied no baseline this run — the `baseline_inert` warning \
             says why",
            config.baseline_named_by().key()
        ),
        None => "no baseline to compare against — set `rules.immutable_baseline`, or pass \
                 `--baseline <ref>` or `--since <ref>`"
            .to_string(),
    }
}

/// How much a rule stood over and did not judge: `standing`, what no step in
/// the walk could answer, and `answered_elsewhere`, what this rule alone had
/// nothing to judge at a step. Only the second is taken back by another step
/// judging the same record — a record whose step this rule had no question
/// for was answered there by the rule that did, while a gap in the walk's own
/// reading leaves nothing behind but this count.
pub(crate) fn unjudged<T: Ord>(
    answered_elsewhere: impl Iterator<Item = T>,
    judged: &std::collections::BTreeSet<T>,
    standing: std::collections::BTreeSet<T>,
) -> usize {
    answered_elsewhere
        .filter(|id| !judged.contains(id))
        .chain(standing)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

fn lock_population(
    ctx: &RuleContext<'_>,
    lock: crate::config::LockArming<'_>,
) -> (
    std::collections::BTreeSet<String>,
    std::collections::BTreeSet<String>,
) {
    let Some(diff) = ctx.since else {
        return Default::default();
    };
    let added = diff.added_ids();
    let mut removed: std::collections::BTreeMap<&String, Vec<&crate::NodeRef>> =
        std::collections::BTreeMap::new();
    for prior in &diff.removed_nodes {
        if let Some(node) = ctx.graph.document_named(Path::new(&prior.path)) {
            removed.entry(&node.id).or_default().push(prior);
        }
    }
    let mut guarded = std::collections::BTreeSet::new();
    let mut unknown = std::collections::BTreeSet::new();
    for node in ctx.graph.nodes().values() {
        let holds = |kind: &str, status: &str| lock_holds(ctx.config, lock, kind, status);
        if let Some(priors) = removed.get(&node.id) {
            if priors.iter().any(|prior| holds(&prior.kind, &prior.status)) {
                guarded.insert(node.id.clone());
            }
        } else if holds(
            diff.before_kind(&node.id, node.kind.as_str()),
            diff.before_status(&node.id, node.status.as_str()),
        ) {
            match added.contains(node.id.as_str()) {
                true => unknown.insert(node.id.clone()),
                false => guarded.insert(node.id.clone()),
            };
        }
    }
    (guarded, unknown)
}

fn identity_refusals(
    ctx: &RuleContext<'_>,
    lock: crate::config::LockArming<'_>,
    rule_id: &str,
) -> Vec<Violation> {
    let Some(diff) = ctx.since else {
        return Vec::new();
    };
    diff.removed_nodes
        .iter()
        .filter_map(|before| {
            let after = ctx.graph.document_named(Path::new(&before.path))?;
            if !lock_holds(ctx.config, lock, &before.kind, &before.status) {
                return None;
            }
            Some(Violation::new(
                rule_id.to_string(),
                Severity::Error,
                Some(after.id.clone()),
                Some(before.path.clone()),
                ViolationDetails::FrontmatterFieldImmutable {
                    commit: None,
                    field: "id".to_string(),
                    trigger: lock.trigger,
                    before_status: (lock.trigger != crate::config::ImmutableTrigger::Creation)
                        .then(|| before.status.clone()),
                    current_status: (lock.trigger == crate::config::ImmutableTrigger::Creation)
                        .then(|| detail::Evidence(after.status.to_string())),
                },
            ))
        })
        .collect()
}

enum LockMerge {
    ChooseRevision,
    PreserveEveryRevision,
}

pub(crate) fn replaced_records(
    step: &crate::ancestry::Step,
) -> std::collections::BTreeMap<&Path, Vec<&str>> {
    let mut replaced: std::collections::BTreeMap<&Path, Vec<&str>> =
        std::collections::BTreeMap::new();
    for before in step.parents.iter().flat_map(|parent| parent.documents()) {
        if step.child.document(&before.id).is_empty() {
            replaced
                .entry(step.child.path_in_use(&before.path))
                .or_default()
                .push(&before.id);
        }
    }
    replaced
}

pub(crate) fn lock_priors<'a>(
    config: &Config,
    lock: crate::config::LockArming<'_>,
    step: &'a crate::ancestry::Step,
    node: &crate::model::Node,
    replaced: &std::collections::BTreeMap<&Path, Vec<&str>>,
    same_payload: &dyn Fn(&crate::model::Node, &crate::model::Node) -> bool,
) -> (Vec<&'a crate::model::Node>, bool) {
    let armed = |node: &crate::model::Node| {
        lock_holds(config, lock, node.kind.as_str(), node.status.as_str())
    };
    let equivalent = |before: &crate::model::Node, after: &crate::model::Node| {
        let before_armed = armed(before);
        before.id == after.id
            && before_armed == armed(after)
            && (!before_armed
                || !before.content_hash.is_empty()
                    && before.path == after.path
                    && before.content_hash == after.content_hash
                || same_payload(before, after))
    };
    let (mut priors, mut known) = step.document_priors(&node.id, &equivalent);
    if priors.is_empty() && known {
        for id in replaced.get(node.path.as_path()).into_iter().flatten() {
            let (held, answered) = step.document_priors(id, &equivalent);
            known &= answered;
            priors.extend(
                (held.into_iter())
                    .filter(|before| step.child.path_in_use(&before.path) == node.path),
            );
        }
    }
    (priors, known)
}

/// `run` joined by what each step to the project as it stands broke. `departed`
/// names the records whose locked part is not as the baseline holds it.
fn lock_steps(
    rule: &dyn Rule,
    ctx: &RuleContext<'_>,
    lock: crate::config::LockArming<'_>,
    mut run: RuleRun,
    departed: &std::collections::BTreeSet<String>,
    merge: LockMerge,
    same_payload: impl Fn(&crate::model::Node, &crate::model::Node) -> bool,
) -> RuleRun {
    if !rule.judges_steps(ctx.config) {
        return run;
    }
    let Some(steps) = ctx.steps else { return run };
    if ctx.since.is_none() {
        return run;
    }
    // A record the baseline holds no node for is answered by a step that
    // changed it: one that left it alone compared it with itself. One a step
    // could not read stays counted however a later step judges it
    // (`unjudged`).
    let (at_baseline, authored_since) = lock_population(ctx, lock);
    let mut guarded = at_baseline.clone();
    let mut standing = std::collections::BTreeSet::new();
    let armed = |node: &crate::model::Node| {
        lock_holds(ctx.config, lock, node.kind.as_str(), node.status.as_str())
    };
    for step in steps {
        let replaced = replaced_records(step);
        for node in step.child.documents() {
            if step.child.document(&node.id).len() != 1 {
                continue;
            }
            let (mut priors, known) =
                lock_priors(ctx.config, lock, step, node, &replaced, &same_payload);
            if !known {
                if lock_holds(ctx.config, lock, node.kind.as_str(), node.status.as_str()) {
                    standing.insert(node.id.clone());
                }
                continue;
            }
            // The uncommitted change that puts back what the baseline holds is
            // the repair of the commit that broke the lock, and refusing it
            // would keep the break. A merge has another side to lose, and an
            // append-only record lines the branch has added since.
            let mut permitted = matches!(merge, LockMerge::ChooseRevision)
                && step.commit.is_none()
                && step.parents.len() == 1
                && at_baseline.contains(&node.id)
                && !departed.contains(&node.id);
            let broken_since = |before: &crate::model::Node| {
                // By the name the child has for it, which a link can change.
                let graph = |node: &crate::model::Node| {
                    let mut node = node.clone();
                    node.path = step.child.path_in_use(&node.path).to_path_buf();
                    Graph::new(
                        indexmap::IndexMap::from([(node.id.clone(), node)]),
                        Vec::new(),
                        Vec::new(),
                        crate::model::GraphMeta::default(),
                    )
                };
                let prior = graph(before);
                let child = graph(node);
                let delta = crate::diff::compute_diff(&prior, &child);
                let reading = RuleContext {
                    graph: &child,
                    config: ctx.config,
                    files: ctx.files,
                    history: ctx.history,
                    since: Some(&delta),
                    steps: None,
                    today: ctx.today,
                    external: ctx.external,
                    broken_citations: ctx.broken_citations,
                };
                let mut verdict = rule.evaluate(&reading).violations;
                // Found at the path the record had: a link there leads elsewhere.
                if step.child.path_in_use(&before.path) != before.path {
                    for finding in &mut verdict {
                        finding.path = Some(crate::path_guard::forward_string(&before.path));
                    }
                }
                verdict
            };
            let mut findings = Vec::new();
            let has_a_past = priors.iter().any(|before| before.id == node.id);
            if priors.iter().any(|before| armed(before)) {
                priors.retain(|before| armed(before));
            }
            for before in priors {
                if !lock_holds(
                    ctx.config,
                    lock,
                    before.kind.as_str(),
                    before.status.as_str(),
                ) {
                    permitted = true;
                    continue;
                }
                let unchanged = before.id == node.id
                    && ((!before.content_hash.is_empty()
                        && before.path == node.path
                        && before.content_hash == node.content_hash)
                        || same_payload(before, node));
                if !(unchanged && authored_since.contains(&node.id)) {
                    guarded.insert(node.id.clone());
                }
                if unchanged {
                    permitted = true;
                    continue;
                }
                let verdict = broken_since(before);
                permitted |= verdict.is_empty();
                findings.extend(verdict);
            }
            if permitted && !matches!(merge, LockMerge::PreserveEveryRevision) {
                findings.clear();
            }
            // A record whose path became a link to this document went in its
            // place, whatever this document was before. Where a side of a merge
            // has the link already, that side's own step answers for it.
            let linked_before = |path: &Path| {
                (step.parents.iter()).any(|parent| parent.path_in_use(path) == node.path)
            };
            if has_a_past {
                let ids: std::collections::BTreeSet<_> =
                    (replaced.get(node.path.as_path()).into_iter().flatten()).collect();
                for before in (ids.into_iter())
                    .flat_map(|id| step.parents.iter().flat_map(move |p| p.document(id)))
                {
                    if before.path != node.path && !linked_before(&before.path) && armed(before) {
                        guarded.insert(node.id.clone());
                        findings.extend(broken_since(before));
                    }
                }
            }
            for mut finding in findings {
                if step.commit.is_some() {
                    let identity = finding_identity(&finding);
                    run.violations
                        .retain(|standing| finding_identity(standing) != identity);
                    finding.details.set_lock_commit(step.commit.clone());
                    finding.message = finding.details.render_message();
                }
                if !run.violations.contains(&finding) {
                    run.violations.push(finding);
                }
            }
        }
    }
    run.subjects = guarded.len();
    run.unjudged = unjudged(authored_since.into_iter(), &guarded, standing);
    run
}

/// One rule that the runner declined to evaluate, with a one-line reason.
/// Symmetric to [`Violation`] — silent skipping would let a strict-mode
/// rule appear to "pass" when it never actually ran.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct SkippedRule {
    pub rule_id: String,
    pub reason: String,
}

/// The unit a rule iterates. A closed vocabulary, so a coverage record
/// reads on its own — `subjects: 0` is only actionable when "0 what?"
/// has an answer that does not require the rules manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubjectUnit {
    Nodes,
    Edges,
    Files,
}

/// What one applied rule was given to judge, and what it found.
///
/// `subjects` is the population the rule guarded — the documents, edges or
/// files its declared scope selected, whether or not any of them turned out
/// to offend. It is deliberately not the offending subset: a rule that
/// guarded four hundred documents and a rule that guarded none both return
/// no violations, and telling those apart is the whole point. Read this way
/// zero has one meaning everywhere — the rule was handed nothing, so what it
/// enforces is not in effect here.
pub struct RuleRun {
    pub subjects: usize,
    pub unjudged: usize,
    pub violations: Vec<Violation>,
}

impl RuleRun {
    /// A run over `subjects` units that found nothing.
    pub fn clean(subjects: usize) -> Self {
        Self {
            subjects,
            unjudged: 0,
            violations: Vec::new(),
        }
    }

    pub fn new(subjects: usize, violations: Vec<Violation>) -> Self {
        Self {
            subjects,
            unjudged: 0,
            violations,
        }
    }

    /// Units this rule's declared scope selected and it could not judge,
    /// because what it judges them *against* is missing.
    ///
    /// Not a loss count, and what a non-zero asks of a reader is the rule's
    /// own question. A lock reading a record against a baseline counts one
    /// with no baseline record — most often a document authored since, which
    /// costs nothing and is the ordinary state of any run that adds one;
    /// `git_drift` counts a node whose every drift-relation edge went
    /// unmeasured, which is a reference to fix. Neither rule can tell its
    /// harmless case from the one that does cost something, and a count that
    /// guessed would be worth less than one that does not. What it is is the
    /// difference between what a rule stands over and what it could reach,
    /// said in the response that reports the reach rather than left to be
    /// inferred by comparing against a run the reader does not have.
    ///
    /// Only a rule that judges a unit against something outside the unit can
    /// have any: for the rest the scope selects exactly what gets judged, and
    /// zero is the honest answer rather than an unfilled field.
    pub fn unjudged(mut self, unjudged: usize) -> Self {
        self.unjudged = unjudged;
        self
    }
}

/// One applied rule's reach: the rule ran, and this is how much of the
/// project it had to run over.
///
/// A rule that examines nothing passes for the same reason a rule that
/// examines everything passes, and `violations` alone cannot tell the two
/// apart. A declared rule whose subject set is empty is inert config —
/// governance in the file, none in effect — and the only place that shows
/// is here.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct RuleCoverage {
    pub rule_id: String,
    pub unit: SubjectUnit,
    pub subjects: usize,
    /// How many units the rule's scope selected and it could not judge — see
    /// [`RuleRun::unjudged`]. Reported beside the reach so one response
    /// carries both, and read as a difference rather than a defect: what a
    /// non-zero points at is the rule's own question. For an immutability
    /// lock it rises with the documents a run adds, and those are recoverable
    /// as the ids the baseline holds no node for. For `git_drift` it is the
    /// documents whose every drift edge was unmeasurable, and those the rule
    /// names outright: a `git_drift_unmeasurable` violation carries the node
    /// and the targets, so the count says how many the rule does not gate and
    /// the findings say which.
    pub unjudged: usize,
}

/// Self-describing validation rule. The single source of truth for
/// everything that [`check`] runs *and* everything that
/// `export::export_rules` surfaces in the manifest — there is no
/// parallel hand-written description / params / source / diff-aware
/// list in `export.rs` to keep in sync.
///
/// Adding a new built-in rule: implement this trait and push it in
/// `rules_with_classification`, the list [`registered_rules`] returns.
pub trait Rule: Send + Sync {
    fn id(&self) -> &str;
    fn severity(&self) -> Severity;
    /// Judge the pass `ctx` describes. A consumer of findings calls
    /// [`Self::evaluate`]: what this returns carries [`Self::severity`],
    /// not the severity the project placed the rule at.
    ///
    /// There is no error to return, because a rule that could not read what
    /// it judges and answered [`RuleRun::clean`] would pass the gate on its
    /// own failure. A reading that can fail is taken before any rule runs and
    /// handed over on [`RuleContext`], as [`RuleContext::external`] is.
    fn check(&self, ctx: &RuleContext<'_>) -> RuleRun;

    /// The severity the project gives this rule: what `rules.severity` names,
    /// else `rules.default_severity` for a warning rule whose own block does
    /// not declare it, else [`Self::severity`].
    fn configured_severity(&self, config: &Config) -> Severity {
        if let Some(severity) = config.rules.severity.get(self.id()) {
            return *severity;
        }
        match self.severity() {
            Severity::Warning if !self.declares_severity() => config.rules.default_severity,
            severity => severity,
        }
    }

    /// Whether the rule's own config block states its severity, as an
    /// unresolved-reference policy row does, so no project-wide default
    /// overrides it.
    fn declares_severity(&self) -> bool {
        false
    }

    /// Apply project policy before either a read or a write interprets findings.
    fn evaluate(&self, ctx: &RuleContext<'_>) -> RuleRun {
        let probe = crate::builder::file_probe::FileProbe::default();
        let ctx = RuleContext {
            files: ctx.files.with_probe(&probe),
            ..*ctx
        };
        let mut run = self.check(&ctx);
        let severity = self.configured_severity(ctx.config);
        for finding in &mut run.violations {
            finding.severity = severity;
        }
        run
    }

    /// The unit [`Rule::check`] counts into [`RuleRun::subjects`].
    /// Static per rule — a rule iterates one kind of thing.
    fn subject_unit(&self) -> SubjectUnit;

    /// One-line human-readable description of what this rule enforces.
    /// Surfaced in `nodex export rules` so downstream consumers don't
    /// hardcode rule semantics. Static for built-ins; instances can
    /// override when the description varies per construction (none
    /// today).
    fn description(&self) -> &str;

    /// True when this rule's prerequisites are satisfied for the given
    /// context. Default: always applicable. Override for rules whose
    /// semantics requires a diff context, opt-in environment, etc.
    fn is_applicable(&self, _ctx: &RuleContext<'_>) -> bool {
        true
    }
    /// One-line reason returned when [`Rule::is_applicable`] returns
    /// false. Empty by default — required only for rules that override
    /// `is_applicable`.
    fn skip_reason(&self, _ctx: &RuleContext<'_>) -> String {
        String::new()
    }
    /// Whether this rule judges against a before-state, [`RuleContext::since`].
    ///
    /// It decides enforcement as well as the manifest entry:
    /// `mutate::BaselineProbe::refusals` asks only the rules that answer
    /// `true` here or to [`Self::judges_steps`]. A rule that needs the diff
    /// and keeps the default is skipped by a plain `check` and never asked by
    /// a write.
    fn diff_aware(&self) -> bool {
        false
    }
    /// Whether a configured baseline is worth resolving for this rule: one is
    /// resolved only where a registered rule answers `true`
    /// (`Config::reads_a_baseline`). A rule that reads a baseline where there
    /// is one and judges without it answers `true` here alone.
    fn reads_a_baseline(&self) -> bool {
        self.diff_aware()
    }
    /// Whether what this rule finds depends on [`Graph::citations`]. A gate
    /// reads them only for a rule that answers `true`.
    fn reads_citations(&self) -> bool {
        false
    }
    /// Whether this rule is a *lock*: it freezes a named part of a
    /// document against the baseline, so a record already drifted from
    /// that baseline is grounds to refuse any further write to it.
    ///
    /// A write seam reads this rather than [`Self::diff_aware`], because
    /// the two are not the same question and only one of them is the
    /// promise a seam makes. `mutate::BaselineProbe::refusals` asks an
    /// absolute question — does the baseline hold this record frozen in
    /// the state this write would leave it in — and its refusal tells the
    /// operator to revert the drift or supersede the record. That reading
    /// is right for a lock and wrong for every other diff-aware rule: a
    /// rule that judges a *change* rather than freezing a part is answered
    /// by `mutate::introduced`, which refuses exactly what the proposal
    /// introduces and names it.
    fn is_lock(&self) -> bool {
        false
    }
    /// Whether this rule judges [`RuleContext::steps`] — how records moved,
    /// one commit at a time, in addition to any endpoint diff. Its history is
    /// git's rather than `rules.immutable_baseline`'s: every step starts at a
    /// commit, and a baseline configured for the locks neither arms nor bounds
    /// it.
    ///
    /// A rule that is also [`Self::diff_aware`] needs an applicable baseline
    /// before any step is read for it. One that must judge steps in a project
    /// without a baseline leaves `diff_aware` at its default.
    fn judges_steps(&self, _config: &Config) -> bool {
        false
    }
    /// Whether one of this rule's own findings is one the diff answers
    /// for — what `check --since` keeps. Default: the finding's document
    /// is a record the diff touched, and a finding attributed to no
    /// document is kept, being about the project rather than any slice
    /// of it.
    ///
    /// A lock keeps every finding, because each is drift from the lock's
    /// baseline and the range that narrows the report is not that baseline.
    /// A rule judging steps keeps every finding too: each is about a step
    /// inside the range, a move the range went on to undo included, which
    /// leaves nothing at the endpoints for the diff to have touched.
    ///
    /// A rule whose findings are decided by *other* documents'
    /// records overrides this with the locus its findings actually
    /// have, reading the graph through `ctx` where the locus is not on
    /// the finding; the diff cannot know which frame a rule reads a
    /// document in, so the question is put to the rule.
    fn touched_by(&self, ctx: &RuleContext<'_>, since: &Touched, violation: &Violation) -> bool {
        self.is_lock()
            || self.judges_steps(ctx.config)
            || violation
                .node_id
                .as_deref()
                .is_none_or(|id| since.document(id))
    }
    /// Where the rule comes from — built-in code or per-config-block
    /// instance. Default [`RuleSource::Builtin`]; per-block rules
    /// (e.g. `ExternalRule`) override to [`RuleSource::Config`].
    fn source(&self) -> RuleSource {
        RuleSource::Builtin
    }
    /// Rule-specific parameters surfaced on the manifest entry — the
    /// configured values that distinguish this rule instance from
    /// another in the same family (regex pattern, kinds,
    /// mode, enums, thresholds, …). Default empty; rules whose
    /// behaviour depends on declarative config (e.g. `stale_review`'s
    /// `detection.stale_days`, taken at registration) override to surface
    /// the live values. The schema is per-rule (described in
    /// [`Self::description`]) — kept as a free-form object so adding
    /// a new built-in rule doesn't reshape the manifest.
    fn params(&self, _config: &Config) -> Map<String, Value> {
        Map::new()
    }
}

/// Build the registered rule set for the project. Single source of
/// truth for both [`check`] (runs them) and
/// `nodex_core::export::export_rules` (emits the manifest). A new rule
/// is pushed in `rules_with_classification`, which this delegates to.
///
/// Rules whose driving config block is absent are omitted from the
/// registry entirely — they are not "skipped" because there was
/// nothing to skip. The skipped-rule surface remains for rules whose
/// config IS present but whose runtime prerequisites aren't met
/// (e.g. `frontmatter_immutable` configured but `check` invoked
/// without `--since`).
///
/// A registry is valid for one `(graph, root)` evaluation: the per-row
/// `unresolved_reference` instances share a classification cell filled
/// once on first check, so a registry reused against a different graph
/// or root serves the first pass's classification. Build a fresh
/// registry per pass — as [`check`] does.
pub fn registered_rules(config: &Config) -> Vec<Box<dyn Rule>> {
    rules_with_classification(
        config,
        unresolved_reference::SharedClassification::default(),
    )
}

/// [`registered_rules`] with the unresolved-edge classification cell
/// supplied by the caller — the seam [`check_with_unresolved`] uses to
/// seed an already-computed classification into the per-row
/// `unresolved_reference` instances. The cell type stays private to the
/// rules layer; external callers hand over a plain `Vec`.
fn rules_with_classification(
    config: &Config,
    classification: unresolved_reference::SharedClassification,
) -> Vec<Box<dyn Rule>> {
    let mut rules: Vec<Box<dyn Rule>> = vec![
        Box::new(parse::ParseFailureRule),
        Box::new(parse::FieldParseRule),
        Box::new(schema::FieldEnumRule),
    ];
    let schema = &config.schema;
    if !schema.required.is_empty() || schema.overrides.iter().any(|ov| !ov.required.is_empty()) {
        rules.push(Box::new(schema::RequiredFieldRule));
    }
    if !schema.types.is_empty() || schema.overrides.iter().any(|ov| !ov.types.is_empty()) {
        rules.push(Box::new(schema::FieldTypeRule));
    }
    if !schema.cross_field.is_empty()
        || (schema.overrides.iter()).any(|ov| !ov.cross_field.is_empty())
    {
        rules.push(Box::new(schema::CrossFieldRule));
    }
    if matches!(schema.mode, crate::config::SchemaMode::Strict) {
        rules.push(Box::new(schema::UnknownFieldRule));
    }
    if !schema.require_explicit.is_empty() {
        rules.push(Box::new(schema::ExplicitFieldRule));
    }
    if schema.overrides.iter().any(|ov| !ov.forbidden.is_empty()) {
        rules.push(Box::new(schema::ForbiddenFieldRule));
    }
    if let Some(stale_days) = config.detection.stale_days {
        rules.push(Box::new(freshness::StaleReviewRule::new(stale_days)));
    }
    rules.push(Box::new(freshness::FutureDateRule));
    rules.push(Box::new(orphan::OrphanRule));
    rules.push(Box::new(superseded_reference::SupersededReferenceRule));
    if !config.statuses.terminal.is_empty() {
        rules.push(Box::new(
            unfinished_supersession::UnfinishedSupersessionRule,
        ));
    }
    if !config.citations.include.is_empty() {
        rules.push(Box::new(removed_citation::RemovedCitationRule));
    }
    // Both halves of the declared flow, or neither: a project that writes
    // no `statuses.flow` has no flow for a record to break.
    if !config.statuses.flow.is_empty() {
        rules.push(Box::new(status_flow::StatusTransitionRule));
        rules.push(Box::new(status_flow::StatusEntryRule));
    }
    if let Some(threshold) = config.detection.git_drift_threshold {
        rules.push(Box::new(git_drift::GitDriftRule::new(threshold)));
    }
    if !config.rules.naming.is_empty() {
        rules.push(Box::new(naming::FilenamePatternRule));
        if config.rules.naming.iter().any(|n| n.sequential) {
            rules.push(Box::new(naming::SequentialNumberingRule));
        }
        if config.rules.naming.iter().any(|n| n.unique) {
            rules.push(Box::new(naming::UniqueNumberingRule));
        }
    }
    for block in &config.rules.frontmatter_immutable {
        rules.push(Box::new(
            frontmatter_immutable::FrontmatterImmutableRule::new(block.clone()),
        ));
    }
    for block in &config.rules.body_immutable {
        rules.push(Box::new(body_immutable::BodyImmutableRule::new(
            block.clone(),
        )));
    }
    for block in &config.rules.external {
        rules.push(Box::new(external::ExternalRule::new(block.clone())));
    }
    // One rule per non-info `[[detection.unresolved_policy]]`
    // row. The instances share one classification cell, so the cause
    // probes (stat-only, in-root) run once per check pass however many
    // policy rows the project declares.
    for row in &config.detection.unresolved_policy {
        if row.severity != crate::config::UnresolvedSeverity::Info {
            rules.push(Box::new(
                unresolved_reference::UnresolvedReferenceRule::new(
                    row.clone(),
                    classification.clone(),
                ),
            ));
        }
    }
    rules.push(Box::new(
        unresolved_reference::UnresolvedReferenceRule::fallback(classification),
    ));
    // DAG cycle detection over the resolved edge graph. The relation
    // set is config-sourced (`rules.acyclic_relations`), validated
    // non-empty at load.
    rules.push(Box::new(graph_invariants::CycleDetectionRule::new(
        config.rules.acyclic_relations.clone(),
    )));
    rules
}

/// The reading a pass that reads no git runs against — every rule's unit
/// tests that measure neither drift nor recorded names.
#[cfg(test)]
pub(crate) static UNMEASURED: crate::history::ProjectHistory =
    crate::history::ProjectHistory::unread();

/// The answers of a pass that runs no external rule — every rule's unit
/// tests that construct a context by hand.
#[cfg(test)]
pub(crate) static UNASKED: external::ExternalAnswers = external::ExternalAnswers::none();

/// Test-only helper: build a [`RuleContext`] with a placeholder root.
/// Lives here so each rule's unit tests can construct a context
/// without redefining the same boilerplate.
#[cfg(test)]
pub(crate) fn test_ctx<'a>(graph: &'a Graph, config: &'a Config) -> RuleContext<'a> {
    RuleContext {
        graph,
        config,
        files: ProjectFiles::working_tree(Path::new(".")),
        history: &UNMEASURED,
        since: None,
        steps: None,
        today: jiff::ZonedDateTime::now().date(),
        external: &UNASKED,
        broken_citations: None,
    }
}

/// Result of [`check`] — the fires (`violations`), the declined fires
/// (`skipped_rules`), and the reach of the fires that happened
/// (`rule_coverage`).
///
/// `skipped_rules` and `rule_coverage` partition the registry: a rule
/// either declined to run or ran, never both and never neither. Together
/// they answer "was this gate complete?", which `violations` alone cannot
/// — an empty violation list is what a thorough pass and a vacuous one
/// both look like: a rule that passes over nothing is enforcement declared
/// and absent, wearing a green result.
#[derive(Debug, Clone, serde::Serialize, Default, JsonSchema)]
pub struct CheckReport {
    /// What the rules that judge a record against its past compared it with.
    pub baseline: Option<ComparedWith>,
    pub violations: Vec<Violation>,
    /// How many errors stand that [`Since::Narrowed`] left out.
    pub errors_outside: usize,
    pub skipped_rules: Vec<SkippedRule>,
    pub rule_coverage: Vec<RuleCoverage>,
}

/// One pass of every registered rule against the supplied context.
/// Rules that report themselves non-applicable (e.g. diff-aware rules
/// invoked without `--since`) are surfaced in [`CheckReport::skipped_rules`]
/// with their reason, never silently. Fails only where an external rule's
/// program could not answer ([`external`]).
pub fn check(
    graph: &Graph,
    config: &Config,
    files: ProjectFiles<'_>,
    history: &crate::history::ProjectHistory,
    since: Since<'_>,
    steps: Option<&[crate::ancestry::Step]>,
    today: Date,
) -> crate::error::Result<CheckReport> {
    run_rules(
        registered_rules(config),
        graph,
        config,
        files,
        history,
        since,
        steps,
        today,
    )
}

/// [`check`] with the unresolved-edge classification already computed.
/// `query issues` classifies unresolved edges for its own report; the
/// per-row `unresolved_reference` rules read the seeded cell instead of
/// re-running the same stat probes, so the probes run once per report
/// and the violations derive from exactly the edges the report lists.
/// The seeded vector must be the same-context classification
/// (`find_unresolved_edges(graph, config, files, history, diff, steps)`) the rules would
/// compute themselves.
#[expect(clippy::too_many_arguments)]
pub(crate) fn check_with_unresolved(
    graph: &Graph,
    config: &Config,
    files: ProjectFiles<'_>,
    history: &crate::history::ProjectHistory,
    since: Since<'_>,
    steps: Option<&[crate::ancestry::Step]>,
    unresolved: Vec<crate::query::issues::UnresolvedEdge>,
    today: Date,
) -> crate::error::Result<CheckReport> {
    let classification = unresolved_reference::SharedClassification::default();
    classification
        .set(unresolved)
        .expect("freshly constructed cell is empty");
    run_rules(
        rules_with_classification(config, classification),
        graph,
        config,
        files,
        history,
        since,
        steps,
        today,
    )
}

/// Every reference of `graph` that holds nothing, as the rules that judge one
/// report it: a document's, whichever policy row claims it, and with `changes`
/// each citation a file outside the graph is left with of a document they
/// removed or moved.
pub fn broken_references(
    graph: &Graph,
    config: &Config,
    files: ProjectFiles<'_>,
    history: &crate::history::ProjectHistory,
    changes: Option<&GraphDiff>,
    today: Date,
) -> crate::error::Result<Vec<Violation>> {
    let judges_references = |rule: &dyn Rule| {
        rule.id() == removed_citation::RemovedCitationRule::ID
            || rule.id().split('/').next()
                == Some(unresolved_reference::UnresolvedReferenceRule::FAMILY)
    };
    let rules = registered_rules(config)
        .into_iter()
        .filter(|rule| judges_references(rule.as_ref()))
        .collect();
    let since = changes.map_or(Since::None, |changes| Since::Introduced {
        baseline: None,
        changes,
    });
    run_rules(rules, graph, config, files, history, since, None, today)
        .map(|report| report.violations)
}

/// One pass over exactly `rules` — the shared body of [`check`] and
/// [`check_with_unresolved`], so the two can never diverge in applicability
/// handling or report ordering, and the seam for a caller that needs a subset
/// of the registry rather than the whole of it.
#[expect(clippy::too_many_arguments)]
pub(crate) fn run_rules(
    rules: Vec<Box<dyn Rule>>,
    graph: &Graph,
    config: &Config,
    files: ProjectFiles<'_>,
    history: &crate::history::ProjectHistory,
    since: Since<'_>,
    steps: Option<&[crate::ancestry::Step]>,
    today: Date,
) -> crate::error::Result<CheckReport> {
    let probe = crate::builder::file_probe::FileProbe::default();
    let files = files.with_probe(&probe);
    let prior = since.baseline().map(|baseline| &*baseline.documents);
    let external = external::ExternalAnswers::ask(&rules, graph, config, files, prior)?;
    let asks_citations = rules
        .iter()
        .any(|rule| rule.id() == removed_citation::RemovedCitationRule::ID);
    let broken_citations = since
        .changes()
        .filter(|_| asks_citations)
        .map(|changes| crate::citations::broken(graph, changes, files))
        .transpose()?;
    let ctx = RuleContext {
        graph,
        config,
        files,
        history,
        since: since.diff(),
        steps,
        today,
        external: &external,
        broken_citations: broken_citations.as_deref(),
    };
    let narrowing = match since {
        Since::Narrowed {
            changes,
            since,
            gone,
            ..
        } => Some(changes.touched(since, gone)),
        Since::None | Since::Baseline(_) | Since::Introduced { .. } => None,
    };

    let mut violations: Vec<Violation> = Vec::new();
    let mut errors_outside = 0;
    let mut skipped: Vec<SkippedRule> = Vec::new();
    let mut coverage: Vec<RuleCoverage> = Vec::new();
    for rule in &rules {
        if rule.is_applicable(&ctx) {
            debug_assert!(
                !rule.reads_citations()
                    || graph.citations().is_some()
                    || config.citations.include.is_empty(),
                "{} was handed a graph without the citations it reads",
                rule.id()
            );
            let run = rule.evaluate(&ctx);
            // A rule that found something looked at something. The reach and
            // the verdict are two readings of one pass, so a rule reporting
            // findings over an empty population has read the project in two
            // frames — the failure the census exists to expose, arriving in
            // the census itself. Cheap, and it holds for every rule: a
            // finding is always *about* a member of the population the scope
            // selected — one the rule judged, or one it reports it could not
            // — however many findings one member draws.
            debug_assert!(
                run.violations.is_empty() || run.subjects + run.unjudged > 0,
                "{} reported {} violation(s) over an empty population",
                rule.id(),
                run.violations.len()
            );
            coverage.push(RuleCoverage {
                rule_id: rule.id().to_string(),
                unit: rule.subject_unit(),
                subjects: run.subjects,
                unjudged: run.unjudged,
            });
            // Narrowed here, with the rule in hand, because which of its
            // findings a diff answers for is the rule's to say. The reach
            // above is already recorded whole.
            match &narrowing {
                Some(touched) => {
                    let (answered, outside): (Vec<_>, Vec<_>) = (run.violations.into_iter())
                        .partition(|v| rule.touched_by(&ctx, touched, v));
                    violations.extend(answered);
                    errors_outside += errors(&outside);
                }
                None => violations.extend(run.violations),
            }
        } else {
            skipped.push(SkippedRule {
                rule_id: rule.id().to_string(),
                reason: rule.skip_reason(&ctx),
            });
        }
    }
    coverage.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));

    violations.sort_by(|a, b| {
        a.rule_id
            .cmp(&b.rule_id)
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    skipped.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));

    Ok(CheckReport {
        baseline: since.baseline().and_then(Comparison::compared_with),
        violations,
        errors_outside,
        skipped_rules: skipped,
        rule_coverage: coverage,
    })
}

/// How many of `violations` are errors.
pub fn errors(violations: &[Violation]) -> usize {
    (violations.iter())
        .filter(|violation| violation.severity == Severity::Error)
        .count()
}

/// What makes two findings *the same finding* rather than the same text —
/// the identity [`introduced_violations`] pairs on.
///
/// A finding is about a document, a rule, and a cause. A document's
/// identity is its node id, which travels with it: `rename` anchors a
/// path-derived id precisely so a move produces the same document
/// somewhere else rather than a new one. Its path is a *location*, so a
/// mutation that only moves it has introduced nothing — `check` says the
/// same sentence before and after — and pairing on the path would make
/// every move of an already-flagged document look like a fresh offence.
///
/// The path is left out entirely, including for the findings no node owns.
/// A project-wide finding carries a path only to point somewhere — the
/// cycle rule names its smallest member — and that pointer moves with a
/// rename the cycle itself is indifferent to. What identifies such a
/// finding is in `details`: for a cycle, the document caught in it; for a
/// parse failure, the document and the bytes it failed in.
///
/// `message` is left out because it is a rendered projection of `details`
/// ([`Violation::new`] builds it from nothing else), so weighing it would
/// only count the same fact twice — and it renders the evidence, which is
/// the part that moves.
///
/// `details` is compared as it stands. Nothing normalises it first: a field
/// that locates a finding rather than identifying it is declared
/// [`ViolationDetails`]-side as [`crate::rules::detail::Evidence`], which
/// equals every other, so the derived comparison is already this question.
fn finding_identity(v: &Violation) -> FindingIdentity {
    FindingIdentity {
        rule_id: v.rule_id.clone(),
        severity: v.severity,
        node_id: v.node_id.clone(),
        details: v.details.clone(),
    }
}

/// What [`introduced_violations`] pairs on, owned so the pairing can index
/// by it. Hashing agrees with equality by construction: every field derives
/// both, and `Evidence` — the one payload equality ignores — hashes to the
/// same constant for the same reason.
#[derive(PartialEq, Eq, Hash)]
struct FindingIdentity {
    rule_id: String,
    severity: Severity,
    node_id: Option<String>,
    details: ViolationDetails,
}

/// The violations `after` introduces over `before` — a **count-aware
/// multiset difference** by `finding_identity` (below). Each `before`
/// occurrence cancels at most one matching `after` occurrence, so a
/// proposal that adds a second instance of a pre-existing violation still
/// answers for the instance it introduced; plain set membership would let
/// the pre-existing copy absorb both. `after`'s order is preserved. This
/// is the single attribution substrate of every proposal gate
/// (`check --content` and the write plane's `mutate::introduced`): a
/// violation present in the before report never refuses a proposal, one
/// the overlay introduces always does.
pub fn introduced_violations(after: Vec<Violation>, before: &[Violation]) -> Vec<Violation> {
    let mut unmatched: HashMap<FindingIdentity, usize> = HashMap::new();
    for violation in before {
        *unmatched.entry(finding_identity(violation)).or_default() += 1;
    }
    after
        .into_iter()
        .filter(
            |violation| match unmatched.get_mut(&finding_identity(violation)) {
                Some(remaining) if *remaining > 0 => {
                    *remaining -= 1;
                    false
                }
                _ => true,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `default_severity = "error"` reaches every warning rule nothing else
    /// places, the unmatched unresolved-reference rule included; a rule
    /// `severity` names, a policy row's declared severity and a structural
    /// rule keep theirs.
    #[test]
    fn default_severity_places_only_the_warning_rules_nothing_else_does() {
        let config: Config = toml::from_str(
            "[rules]\ndefault_severity = \"error\"\nseverity = { orphan = \"warning\" }\n\
             [[detection.unresolved_policy]]\nname = \"departed\"\ncause = \"missing\"\n\
             severity = \"warning\"\n",
        )
        .expect("a valid config");
        config.validate().expect("a config load accepts");
        let placed = |id: &str| {
            registered_rules(&config)
                .iter()
                .find(|rule| rule.id() == id)
                .unwrap_or_else(|| panic!("{id} is registered"))
                .configured_severity(&config)
        };
        assert_eq!(placed("superseded_reference"), Severity::Error);
        assert_eq!(placed("unresolved_reference"), Severity::Error);
        assert_eq!(placed("orphan"), Severity::Warning);
        assert_eq!(placed("unresolved_reference/departed"), Severity::Warning);
        assert_eq!(placed("field_enum"), Severity::Error);
    }

    #[test]
    fn direct_evaluation_shares_observations_and_the_next_evaluation_refreshes_them() {
        struct ObservingRule;
        impl Rule for ObservingRule {
            fn id(&self) -> &str {
                "observing"
            }
            fn severity(&self) -> Severity {
                Severity::Warning
            }
            fn description(&self) -> &str {
                "Observe project files"
            }
            fn subject_unit(&self) -> SubjectUnit {
                SubjectUnit::Files
            }
            fn check(&self, ctx: &RuleContext<'_>) -> RuleRun {
                assert!(ctx.files.holds(Path::new("present.md"), false));
                std::fs::write(ctx.files.root().join("added.md"), "content").unwrap();
                RuleRun::new(
                    usize::from(ctx.files.holds(Path::new("added.md"), false)),
                    vec![],
                )
            }
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("present.md"), "content").unwrap();
        let graph = Graph::new(
            indexmap::IndexMap::new(),
            vec![],
            vec![],
            crate::model::GraphMeta::default(),
        );
        let config = Config::default();
        let ctx = RuleContext {
            graph: &graph,
            config: &config,
            files: ProjectFiles::working_tree(root.path()),
            history: &UNMEASURED,
            since: None,
            steps: None,
            today: jiff::civil::date(2026, 1, 1),
            external: &crate::rules::UNASKED,
            broken_citations: None,
        };
        assert_eq!(ObservingRule.evaluate(&ctx).subjects, 0);
        assert_eq!(ObservingRule.evaluate(&ctx).subjects, 1);
    }

    /// Two identical reports cancel completely, at the size a real tangle
    /// reaches.
    ///
    /// The pairing scanned the unmatched list once per finding, so a write
    /// gate over a project whose cyclic region holds tens of thousands of
    /// documents paid O(before × after) per pass — a minute, twice, for a
    /// verdict of "nothing introduced". Indexing the identity makes it one
    /// pass over each side; if the scan ever comes back, this test takes
    /// that minute and says so.
    #[test]
    fn a_large_report_pairs_against_itself_in_one_pass() {
        let report = |n: usize| -> Vec<Violation> {
            (0..n)
                .map(|i| {
                    Violation::new(
                        "acyclic_relation",
                        Severity::Error,
                        None,
                        Some(format!("docs/n{i}.md")),
                        ViolationDetails::Cycle {
                            relation: "implements".into(),
                            member: format!("n{i}"),
                            region: detail::Evidence("n0".into()),
                            via: detail::Evidence(format!("n{}", i + 1)),
                        },
                    )
                })
                .collect()
        };
        let before = report(50_000);
        assert!(introduced_violations(report(50_000), &before).is_empty());
    }

    #[test]
    fn introduced_violations_is_a_count_aware_multiset_difference() {
        let v = Violation::new(
            "parse_failure",
            Severity::Error,
            None,
            Some("docs/a.md".to_string()),
            ViolationDetails::ParseFailure {
                path: "docs/a.md".to_string(),
                reason: Evidence("yaml".to_string()),
                content_digest: "abc123".to_string(),
            },
        );
        // One baseline occurrence cancels exactly one of two identical
        // after occurrences — the duplicate the overlay introduced
        // survives the difference.
        let delta = introduced_violations(vec![v.clone(), v.clone()], std::slice::from_ref(&v));
        assert_eq!(delta, vec![v.clone()]);

        // Identical sets cancel completely; an empty baseline cancels
        // nothing.
        assert!(introduced_violations(vec![v.clone()], std::slice::from_ref(&v)).is_empty());
        assert_eq!(introduced_violations(vec![v.clone()], &[]), vec![v]);
    }

    /// Every registered rule lands on exactly one of the two lists. A rule
    /// on neither is a rule that ran with nothing recorded about it, which
    /// is the state the census exists to make impossible.
    #[test]
    fn skips_and_coverage_partition_the_registry() {
        let config = Config::default();
        let graph = Graph::new(
            indexmap::IndexMap::new(),
            Vec::new(),
            Vec::new(),
            crate::model::GraphMeta::default(),
        );
        let registry: Vec<String> = registered_rules(&config)
            .iter()
            .map(|r| r.id().to_string())
            .collect();

        let report = check(
            &graph,
            &config,
            ProjectFiles::working_tree(Path::new(".")),
            &UNMEASURED,
            Since::None,
            None,
            jiff::civil::date(2026, 1, 1),
        )
        .unwrap();

        let mut accounted: Vec<String> = report
            .rule_coverage
            .iter()
            .map(|c| c.rule_id.clone())
            .chain(report.skipped_rules.iter().map(|s| s.rule_id.clone()))
            .collect();
        accounted.sort();
        let mut expected = registry;
        expected.sort();
        assert_eq!(accounted, expected);
    }

    /// The failure this exists for: a relation carrying no edges is a DAG
    /// vacuously, and the violation list of a run that examined nothing is
    /// the violation list of a run that examined everything. Only the reach
    /// tells them apart.
    #[test]
    fn a_rule_over_an_empty_subject_set_reports_zero_reach() {
        let config = Config::default();
        let graph = Graph::new(
            indexmap::IndexMap::new(),
            Vec::new(),
            Vec::new(),
            crate::model::GraphMeta::default(),
        );
        let report = check(
            &graph,
            &config,
            ProjectFiles::working_tree(Path::new(".")),
            &UNMEASURED,
            Since::None,
            None,
            jiff::civil::date(2026, 1, 1),
        )
        .unwrap();

        let cycle = report
            .rule_coverage
            .iter()
            .find(|c| c.rule_id == "acyclic_relation")
            .expect("acyclic_relation is always registered");
        assert_eq!(cycle.subjects, 0);
        assert_eq!(cycle.unit, SubjectUnit::Edges);
        assert!(
            report
                .violations
                .iter()
                .all(|v| v.rule_id != "acyclic_relation"),
            "the empty relation passes — which is exactly why the reach has to be readable"
        );
    }
}
