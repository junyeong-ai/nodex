use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use jiff::civil::Date;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nodex_core::ProjectHistory;
use nodex_core::builder::scanner::ProjectFiles;
use nodex_core::check;
use nodex_core::rules::external::PriorDocuments;
use nodex_core::rules::{Severity, Since};

use crate::format::emit_read_with;

use super::content_source::read_content_source;
use super::git_checkout::{
    BaselineDiff, BaselineResolution, Checkout, Current, Prior, ResolvedRef, ensure_repository,
    staged_tree,
};

/// Severity filter accepted by `nodex check --severity`.
#[derive(Clone, Copy, ValueEnum)]
pub enum CheckSeverity {
    Error,
    Warning,
}

impl From<CheckSeverity> for Severity {
    fn from(s: CheckSeverity) -> Self {
        match s {
            CheckSeverity::Error => Self::Error,
            CheckSeverity::Warning => Self::Warning,
        }
    }
}

/// Args for `nodex check`.
#[derive(Args)]
pub struct CheckArgs {
    /// Validate proposed content before it is written. `PATH` is the file it
    /// would become, from the project root; `SOURCE` is a file read from the
    /// invoking directory (not `-C DIR`), or `-` for stdin, which one pair may
    /// take. Repeatable: every pair is judged as one change
    #[arg(long, value_name = "PATH=SOURCE", conflicts_with = "since")]
    pub content: Vec<String>,
    /// Validate removing the file at `PATH` before it is removed, as one change
    /// with every `--content` pair. Repeatable
    #[arg(long, value_name = "PATH", conflicts_with = "since")]
    pub remove: Vec<String>,
    /// List only violations of one severity. `has_errors`, the per-proposal
    /// verdicts and the exit code still answer for every one
    #[arg(long, value_enum)]
    pub severity: Option<CheckSeverity>,
    /// Narrow the report to the violations the change since the project left
    /// the given git ref answers for, as each rule decides, and activate the
    /// diff-aware rules. A lock still compares with the baseline where one is
    /// set
    #[arg(long, value_name = "REF")]
    pub since: Option<String>,
    /// Report only what the project did not carry at the `--since` ref, judged
    /// under today's config, so a stricter rule holds a change to what it adds.
    /// Lock and step findings are always reported
    #[arg(long, requires = "since")]
    pub introduced: bool,
    /// Judge the project as the next commit records it, the index and its
    /// `nodex.toml`, instead of the working tree
    #[arg(long, conflicts_with_all = ["content", "remove"])]
    pub staged: bool,
    #[command(flatten)]
    pub baseline: super::baseline::BaselineArg,
}

pub fn run(root: &Path, args: CheckArgs, pretty: bool, today: Date) -> Result<()> {
    let severity_filter = args.severity.map(Severity::from);
    let (config, target) = resolve_target(root, &args, today)?;

    // The graph under evaluation may be an overlay build's (`--content`) or
    // the index's (`--staged`), and a rule that stat-probes the project has
    // to measure the project that graph describes rather than the tree on
    // disk. Any other target carries an empty overlay over the working tree,
    // so one construction serves all three. What the project runs, an
    // external rule's program, runs in the working tree whichever bytes are
    // judged: the index's checkout holds no tool the operator installed.
    let mut check_report = check(
        &target.graph,
        &config,
        nodex_core::builder::scanner::ProjectFiles::proposed(&target.files, &target.overlay)
            .checked_out_from(root),
        &target.history,
        target.since(),
        target.steps.as_deref(),
        today,
    )?;
    if let Some(proposals) = &target.proposals {
        let locks: BTreeSet<_> = nodex_core::rules::registered_rules(&config)
            .into_iter()
            .filter(|rule| rule.is_lock())
            .map(|rule| rule.id().to_string())
            .collect();
        // A document that is a link changes with the file it leads to.
        let proposed = |path: &String| {
            let file = nodex_core::builder::scanner::file_of_link(&target.files, Path::new(path));
            let file = file.map(|file| nodex_core::path_guard::forward_string(&file));
            (proposals.iter())
                .any(|(proposed, ..)| proposed == path || Some(proposed) == file.as_ref())
        };
        check_report.violations.retain(|violation| {
            !locks.contains(&violation.rule_id) || violation.path.as_ref().is_some_and(proposed)
        });
    }
    // Released before a verdict can end the process, which runs no destructor.
    drop(target.staged);

    // The proposed nodes' absolute view, captured from the overlay
    // report before the introduced-delta filter consumes it.
    // Absolute means superset: a finding the proposal itself introduces
    // appears here AND in `violations` — `standing` answers "what does
    // this doc carry in the proposed state", the delta answers "what
    // did this write add", and the two questions overlap by design.
    let standing = target.proposals.as_ref().map(|proposals| {
        check_report
            .violations
            .iter()
            .filter(|v| {
                v.path.as_deref().is_some_and(|p| {
                    (proposals.iter()).any(|(path, in_scope, _)| *in_scope && p == path)
                })
            })
            .cloned()
            .collect::<Vec<_>>()
    });

    // Scoping is per-mode. `--content` and `--introduced` use the
    // before/after delta (`rules::introduced_violations` — the count-aware
    // multiset difference shared with scaffold's gate): a violation also
    // present before is pre-existing and never fails the change; one the
    // change introduces — whatever node it lands on, including a node-less
    // parse_failure for a proposal that destroys its own node — does. A bare
    // `--since` was narrowed inside the pass (`Since::Narrowed`), rule by
    // rule, because which of its findings a diff answers for is each rule's
    // to say.
    let judged = nodex_core::rules::errors(&check_report.violations);
    let violations_filtered: Vec<_> = if let Some(before) = &target.baseline_violations {
        nodex_core::rules::introduced_violations(check_report.violations, before)
    } else {
        check_report.violations
    };
    let errors_outside =
        check_report.errors_outside + judged - nodex_core::rules::errors(&violations_filtered);

    // Every verdict this command publishes is drawn from the set the rules
    // judged, before `--severity` narrows what is displayed. A filter is
    // presentation, and presentation that moves a verdict is a gate that
    // answers for something other than what it checked: `--severity warning`
    // would otherwise report a project with eight errors as green.
    let has_errors = violations_filtered
        .iter()
        .any(|v| v.severity == Severity::Error);

    // Per-proposal verdicts (`--content` only). The introduced violations
    // live once in `violations`, each carrying its `path`; here we only
    // enumerate the proposals and whether each introduced an error, so a
    // clean or out-of-scope proposal is still reported as checked. Node-less
    // and cross-file findings stay in the flat list — a per-proposal reader
    // never silently loses them.
    let proposals = target.proposals.as_ref().map(|proposals| {
        proposals
            .iter()
            .map(|(path, in_scope, change)| nodex_core::ProposalEntry {
                path: path.clone(),
                change: *change,
                in_scope: *in_scope,
                has_path_errors: violations_filtered.iter().any(|v| {
                    v.severity == Severity::Error && v.path.as_deref() == Some(path.as_str())
                }),
            })
            .collect()
    });

    let violations_final: Vec<_> = match severity_filter {
        Some(target) => violations_filtered
            .iter()
            .filter(|v| v.severity == target)
            .cloned()
            .collect(),
        None => violations_filtered.clone(),
    };

    let result = nodex_core::CheckResult {
        baseline: check_report.baseline,
        since: match target.change {
            Some(Change::Range { start, .. }) => start,
            _ => None,
        },
        total: violations_final.len(),
        violations: violations_final,
        skipped_rules: check_report.skipped_rules,
        rule_coverage: check_report.rule_coverage,
        has_errors,
        proposals,
        standing,
    };

    // The ones the filter took out of the list, less any the response reports
    // elsewhere: a finding `standing` still carries was never hidden, and
    // announcing it would spend the one code meaning "there is a finding you
    // cannot see" on a finding in the same envelope.
    let hidden_by_filter = match severity_filter {
        None => 0,
        Some(target) => violations_filtered
            .iter()
            .filter(|v| v.severity != target)
            .filter(|v| !result.reported_beside_the_list(v))
            .count(),
    };

    let mut warnings = target.warnings;
    warnings.extend(target.history.warnings());
    if let (Some(since), true) = (&args.since, errors_outside > 0) {
        warnings.push(nodex_core::Warning::new(
            nodex_core::WarningCode::OutsideRange,
            format!(
                "{errors_outside} error(s) stand that the change since {since} did not bring, and \
                 `has_errors` leaves them out; `nodex check` lists them"
            ),
        ));
    }
    if hidden_by_filter > 0 {
        // The spelling clap parsed the flag with, so the advisory quotes the
        // operator's own word rather than a second rendering of the vocabulary.
        let shown = args
            .severity
            .and_then(|s| s.to_possible_value())
            .expect("a filter is what hid them");
        warnings.push(nodex_core::Warning::new(
            nodex_core::WarningCode::GateSuppression,
            format!(
                "--severity {} hid {hidden_by_filter} violation(s) from the list; \
                 `has_errors` and the exit code answer for every violation checked, not for the \
                 shown set — drop --severity to see them all",
                shown.get_name()
            ),
        ));
    }

    emit_read_with(result, warnings, &config, pretty);

    if has_errors {
        std::process::exit(1);
    }

    Ok(())
}

/// The graph a check run evaluates, plus how its violations are scoped.
struct CheckTarget {
    /// Graph the rules run against — the working tree, the working tree
    /// with a proposed-content overlay (`--content`), or the index
    /// (`--staged`).
    graph: nodex_core::Graph,
    /// Violations the report is the delta from: the working tree before the
    /// overlay (`--content`), or the project at the `--since` ref
    /// (`--introduced`). The reported set is the count-aware multiset
    /// difference (`rules::introduced_violations`): each occurrence here
    /// cancels at most one identical occurrence in the judged report, so
    /// every violation the change introduces gates it — including a
    /// duplicate of a pre-existing one.
    baseline_violations: Option<Vec<nodex_core::Violation>>,
    /// What the prior-state rules compare with, when there is one.
    baseline: Option<nodex_core::Comparison>,
    /// History a step at a time for the rules that judge steps: the
    /// uncommitted change (under `--staged`, the staged one) against the
    /// heads, preceded by every commit an explicit `--since` adds. `None`
    /// outside a git work tree.
    steps: Option<Vec<nodex_core::Step>>,
    /// The change the report answers for, independent of the lock
    /// comparison: a `--since` range, or a proposal. Absent where the whole
    /// project is reported — a `--since` ref that does not carry the project
    /// widens back to that and says so; one git cannot resolve is refused
    /// before this is built.
    change: Option<Change>,
    /// One `(normalized forward-slash path, in_scope, change)` per
    /// proposal: the `--content` pairs, then the `--remove` paths, each in
    /// invocation order. `Some` only in proposal mode — drives the
    /// per-proposal verdicts so a clean or out-of-scope proposal is reported
    /// as checked, never a silent green.
    proposals: Option<Vec<(String, bool, nodex_core::ProposalChange)>>,
    /// What git says about the project, read once for however many
    /// passes this target takes: a `--content` target judges the working
    /// tree and the proposal it would become, and no unwritten byte is a
    /// commit.
    history: ProjectHistory,
    /// Non-fatal advisories to surface on the envelope.
    warnings: Vec<nodex_core::Warning>,
    /// The proposal the target graph was built with, empty for a
    /// working-tree target. The rule pass probes the filesystem through it,
    /// so a `--content` verdict measures the project the proposal produces.
    overlay: Vec<(PathBuf, nodex_core::builder::scanner::Proposed)>,
    /// Where the project the graph describes is on disk: the working tree,
    /// or the checkout of the index.
    files: PathBuf,
    /// The checkout a `--staged` target's files are in, held until the rule
    /// pass has probed them.
    staged: Option<Checkout>,
}

/// A change a report answers for.
enum Change {
    /// What the project gained since the commit `since` names, and the files
    /// it lost.
    Range {
        changes: nodex_core::diff::GraphDiff,
        /// The commit `changes` is taken from, as the answer reports it.
        start: Option<nodex_core::rules::ComparedWith>,
        since: String,
        gone: BTreeSet<String>,
    },
    Proposal(nodex_core::diff::GraphDiff),
}

impl CheckTarget {
    fn since(&self) -> Since<'_> {
        let baseline = self.baseline.as_ref();
        match &self.change {
            Some(Change::Range {
                changes,
                since,
                gone,
                ..
            }) if self.baseline_violations.is_none() => Since::Narrowed {
                baseline,
                changes,
                since,
                gone,
            },
            Some(Change::Range { changes, .. } | Change::Proposal(changes)) => {
                Since::Introduced { baseline, changes }
            }
            None => baseline.map_or(Since::None, Since::Baseline),
        }
    }
}

/// Resolve what to check and how to scope it.
///
/// Proposals overlay the working tree; staged checks read the index. Locks
/// compare the selected baseline, or the working tree when none is configured.
/// Proposal builds are read-only. Ordinary working-tree and staged checks
/// refresh the parse cache and drift reading.
fn resolve_target(
    root: &Path,
    args: &CheckArgs,
    today: Date,
) -> Result<(nodex_core::Config, CheckTarget)> {
    if args.staged {
        return resolve_staged_target(root, args, today);
    }
    let mut config = nodex_core::load_project(root)?;
    args.baseline.apply_to(&mut config);
    if !args.content.is_empty() || !args.remove.is_empty() {
        let target = resolve_content_target(root, &args.content, &args.remove, &config, today)?;
        return Ok((config, target));
    }

    let outcome = nodex_core::builder::build(root, &config, false)
        .context("graph build failed")?
        .listing_parse_failures();
    let current = outcome.graph;
    let (baseline, steps, change, carried, baseline_warnings) = resolve_diff(
        root,
        args,
        &config,
        Current {
            graph: &current,
            files: root,
        },
        today,
    )?;
    // Surface the build's non-fatal advisories (scope coverage gaps,
    // cache problems); the diff-baseline advisory follows. Dropped
    // documents — unreadable, non-UTF-8, or unparseable — are not
    // advisories: they are `parse_failure` violations the rule pass
    // reports from the graph itself.
    let mut warnings = outcome.warnings;
    warnings.extend(baseline_warnings);
    let history = ProjectHistory::refreshing(&config, root)?;
    Ok((
        config,
        CheckTarget {
            graph: current,
            baseline_violations: carried,
            baseline,
            steps,
            change,
            proposals: None,
            history,
            warnings,
            overlay: Vec::new(),
            files: root.to_path_buf(),
            staged: None,
        },
    ))
}

/// Resolve `--staged`: the project as the next commit records it. The index
/// is written as a tree and checked out, and its own `nodex.toml` is the
/// lens, because the commit carries that config and whatever judges the
/// commit later reads it. The rest is the working-tree path over that
/// checkout — the same baseline and the same history, the step the commit
/// makes judged from the heads to the index — with the history git keeps
/// read from the repository the working tree binds.
///
/// The index is graphed as a ref is: a path it records that resolves
/// outside the repository is not read, and says so, where the working tree
/// would follow it.
fn resolve_staged_target(
    root: &Path,
    args: &CheckArgs,
    today: Date,
) -> Result<(nodex_core::Config, CheckTarget)> {
    let repository = ensure_repository(root, "nodex check --staged")?;
    let checkout = Checkout::acquire(&repository)?;
    let tree = staged_tree(&repository, &checkout)?;
    let files = checkout.hold(&tree)?;
    let mut config = nodex_core::Config::load_recorded(&files, "the index")?;
    args.baseline.apply_to(&mut config);
    // Asked of the operator's tree, which is why this is not `load_project`:
    // the checkout under `.git` is no work tree for a rule that needs one.
    nodex_core::preflight(&config, root)?;
    let outcome = nodex_core::builder::build_of_ref(
        &files,
        checkout.dir(),
        &config,
        nodex_core::builder::RefRead::Project,
    )
    .and_then(|outcome| outcome.with_citations(&files, checkout.dir(), &config))
    .context("graph build failed")?;
    let current = outcome.graph;
    let (baseline, steps, change, carried, baseline_warnings) = resolve_diff(
        root,
        args,
        &config,
        Current {
            graph: &current,
            files: &files,
        },
        today,
    )?;
    let mut warnings = outcome.warnings;
    warnings.extend(outcome.escaping_paths.iter().map(|path| {
        nodex_core::Warning::new(
            nodex_core::WarningCode::ScopeCoverage,
            format!(
                "{path} is staged as a link resolving outside the repository, so no document \
                 was read there"
            ),
        )
    }));
    warnings.extend(baseline_warnings);
    let history = ProjectHistory::refreshing(&config, root)?;
    Ok((
        config,
        CheckTarget {
            graph: current,
            baseline_violations: carried,
            baseline,
            steps,
            change,
            proposals: None,
            history,
            warnings,
            overlay: Vec::new(),
            files,
            staged: Some(checkout),
        },
    ))
}

/// Resolve a `--content` batch into a check target. Every proposal is
/// overlaid into ONE graph build, so a reference one proposal authors
/// resolves against another proposal in the same batch — the cross-file
/// case a one-at-a-time gate gets wrong (it would report a still-dangling
/// reference). The before/after delta then refuses exactly the violations
/// the whole batch introduces (`rules::introduced_violations`), and both
/// graphs are built read-only so the output directory is never touched.
fn resolve_content_target(
    root: &Path,
    pairs: &[String],
    removals: &[String],
    config: &nodex_core::Config,
    today: Date,
) -> Result<CheckTarget> {
    let probe = super::git_checkout::write_baseline(root, config)?;

    let overlay = parse_proposals(root, pairs, removals)?;

    // The gate applies to exactly the bytes the scan would admit: an
    // out-of-scope path is vacuously clean whatever it contains (nodex
    // governs no node there). An unparseable admitted proposal needs no
    // special case — it drops from the overlay graph as a typed
    // `Graph::parse_failures` record, and the delta refuses on the new
    // `parse_failure` violation.
    let scan = nodex_core::builder::scanner::scan_scope_with_overlay(root, config, &overlay)
        .context("scope scan failed")?;
    let standing =
        nodex_core::builder::scanner::scan_scope(root, config).context("scope scan failed")?;

    let mut proposals = Vec::with_capacity(overlay.len());
    let mut out_of_scope = Vec::new();
    for (path, proposed) in &overlay {
        let fwd = nodex_core::path_guard::forward_string(path);
        // A removal is judged for what cited the file, a document or not,
        // so its scope is the working tree's and silences nothing.
        if matches!(proposed, nodex_core::builder::scanner::Proposed::Absent) {
            proposals.push((
                fwd,
                standing.takes(root, path)?,
                nodex_core::ProposalChange::Removal,
            ));
            continue;
        }
        // A draft for a link to a document is that document's.
        standing.admits(path)?;
        let admitted = scan.admits(path)?;
        if !admitted {
            out_of_scope.push(path);
        }
        proposals.push((fwd, admitted, nodex_core::ProposalChange::Content));
    }

    let (before, after) = {
        let mut session = nodex_core::builder::BuildSession::default();
        let before = session
            .build_with_overlay(root, config, &[])
            .context("graph build failed")?;
        let after = session
            .build_with_overlay(root, config, &overlay)
            .context("proposed-content graph build failed")?;
        (before, after)
    };
    // The overlay build's advisories are the ones that ride this gate: its
    // verdict is about the project the proposal produces. One thing that build
    // cannot say is what the proposal was measured *against* — a proposal is
    // itself a scanned file, so the overlay scan is never empty and a clean
    // verdict over a corpus of nothing reads exactly like a clean verdict over
    // a whole project.
    //
    // Asked of the standing scan as its own question rather than by carrying
    // that build's advisories across. The rest of what it says is about a
    // project this proposal changes — a `scope.include` pattern that matched
    // no files there may be the very pattern the proposal's path matches — and
    // an envelope calling one proposal in scope while calling its pattern dead
    // contradicts itself.
    let mut warnings = after.warnings;
    warnings.extend(nodex_core::builder::scanner::coverage_warning(
        &standing,
        "gate this proposal against",
    ));
    // A path the scan does not admit is vacuously clean whatever it contains —
    // a write gate would pass on a misaimed path having validated nothing. Said
    // out loud, so the green is never silent; the per-proposal `in_scope` flag
    // carries the same fact.
    let judged = match config.citations.include.is_empty() {
        true => "no rule judged the proposed content",
        false => "no rule judged the proposed content but for what [citations] finds in it",
    };
    // A document in scope can be a link to it, which is judged as proposed.
    out_of_scope.retain(|path| {
        let leads = |link: &PathBuf| {
            nodex_core::builder::scanner::file_of_link(root, link).as_ref() == Some(*path)
        };
        !scan.paths.iter().any(leads)
    });
    warnings.extend(out_of_scope.into_iter().map(|path| {
        nodex_core::Warning::new(
            nodex_core::WarningCode::ScopeCoverage,
            format!(
                "path {:?} is out of scope — nodex governs no document there, so {judged}; \
                 verify the path or scope.include",
                nodex_core::path_guard::forward_string(path)
            ),
        )
    }));
    warnings.extend(probe.advisories().iter().cloned());
    let before = before.graph;
    let after = after.graph;
    let (compared, before_compared) = if config.rules.immutable_baseline.is_some() {
        (probe.compare(&after), probe.compare(&before))
    } else {
        let documents = Arc::new(PriorDocuments::read(
            config,
            &before,
            ProjectFiles::working_tree(root),
        )?);
        let with = |graph| nodex_core::Comparison::new(&before, graph, Arc::clone(&documents));
        (Some(with(&after)), Some(with(&before)))
    };
    let changes = nodex_core::diff::compute_diff(&before, &after);
    let steps = probe.steps(&after);
    let history = ProjectHistory::of(config, root)?;
    let before_steps = probe.steps(&before);
    let lock_ids: BTreeSet<_> = nodex_core::rules::registered_rules(config)
        .into_iter()
        .filter(|rule| rule.is_lock())
        .map(|rule| rule.id().to_string())
        .collect();
    let carried = check(
        &before,
        config,
        ProjectFiles::working_tree(root),
        &history,
        Since::Introduced {
            baseline: before_compared.as_ref(),
            changes: &nodex_core::diff::compute_diff(&before, &before),
        },
        before_steps.as_deref(),
        today,
    )?
    .violations
    .into_iter()
    .filter(|violation| !lock_ids.contains(&violation.rule_id))
    .collect();
    Ok(CheckTarget {
        graph: after,
        baseline_violations: Some(carried),
        baseline: compared,
        steps,
        change: Some(Change::Proposal(changes)),
        proposals: Some(proposals),
        history,
        warnings,
        overlay,
        files: root.to_path_buf(),
        staged: None,
    })
}

/// Refuse a `PATH` more of which stands from the invoking directory, inside the
/// project, than from the project root: its file, or the directory a draft not
/// written yet goes in. Under `-C DIR` the two readings differ, and judged
/// where no document stands it would pass whatever holds the one it means.
fn refuse_a_path_from_elsewhere(root: &Path, written: &str, path: &str) -> Result<()> {
    // The part of `path` that stands from `base`, and how much is missing.
    let standing = |base: &Path, path: &Path| {
        (path.ancestors().enumerate())
            .map(|(missing, part)| (missing, base.join(part)))
            .find(|(_, part)| part.exists())
    };
    let written_path = Path::new(written);
    let (Some((from_root, _)), Some((from_here, part)), Ok(root)) = (
        standing(root, Path::new(path)),
        standing(Path::new("."), written_path),
        root.canonicalize(),
    ) else {
        return Ok(());
    };
    let (Ok(part), true) = (part.canonicalize(), from_here < from_root) else {
        return Ok(());
    };
    let names: Vec<_> = written_path.components().collect();
    let rest = names[names.len() - from_here.min(names.len())..].iter();
    let meant = rest.fold(part, |meant, name| meant.join(name));
    match meant.strip_prefix(&root) {
        Ok(inside) if !meant.is_dir() => Err(nodex_core::error::Error::InvalidArgument(format!(
            "--content reads PATH from the project root, which holds no {path:?}; from the \
             invoking directory {written:?} is the project's {:?}, so pass that",
            nodex_core::path_guard::forward_string(inside)
        ))
        .into()),
        _ => Ok(()),
    }
}

/// Parse `--content PATH=SOURCE` pairs and `--remove PATH` paths into a
/// normalized overlay. Splits each pair on the first `=`; normalizes each
/// PATH through the one canonical document-path normalization (symmetric
/// with scaffold / rename — fold `\` to `/`, refuse traversal / absolute
/// forms, collapse `.`); reads each SOURCE (`-` = stdin, else a file).
/// Invocation-level guards live here at the write seam, where validity
/// depends on the invocation not the project config: a path may appear
/// once (ambiguous otherwise), at most one SOURCE may be stdin (one
/// stream), and a removal names a file the working tree holds.
fn parse_proposals(
    root: &Path,
    pairs: &[String],
    removals: &[String],
) -> Result<Vec<(PathBuf, nodex_core::builder::scanner::Proposed)>> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stdin_used = false;
    let mut overlay = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let Some((raw_path, source)) = pair.split_once('=') else {
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "--content expects PATH=SOURCE, got {pair:?} (no '='); e.g. \
                 --content docs/a.md=- or --content docs/a.md=draft.md"
            ))
            .into());
        };
        if raw_path.is_empty() {
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "--content {pair:?} has an empty PATH"
            ))
            .into());
        }
        let path = nodex_core::path_guard::normalize_doc_path(root, raw_path)?;
        refuse_a_path_from_elsewhere(root, raw_path, &path)?;
        if !seen.insert(path.clone()) {
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "{path:?} is proposed more than once; a path may appear once across --content \
                 and --remove"
            ))
            .into());
        }
        if source == "-" {
            if stdin_used {
                return Err(nodex_core::error::Error::InvalidArgument(
                    "--content reads stdin (`-`) for at most one proposal; stdin is a single \
                     stream — write the other proposals to files"
                        .to_string(),
                )
                .into());
            }
            stdin_used = true;
        }
        let bytes = read_content_source(source)?;
        overlay.push((
            PathBuf::from(path),
            nodex_core::builder::scanner::Proposed::Content(bytes),
        ));
    }
    for raw_path in removals {
        let path = nodex_core::path_guard::normalize_doc_path(root, raw_path)?;
        if !seen.insert(path.clone()) {
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "{path:?} is proposed more than once; a path may appear once across --content \
                 and --remove"
            ))
            .into());
        }
        match std::fs::symlink_metadata(root.join(&path)) {
            Ok(entry) if !entry.is_dir() => {}
            Ok(_) => {
                return Err(nodex_core::error::Error::InvalidArgument(format!(
                    "--remove names {path:?}, a directory; name each file it holds"
                ))
                .into());
            }
            Err(_) => {
                return Err(nodex_core::error::Error::InvalidArgument(format!(
                    "--remove names {path:?}, which holds no file"
                ))
                .into());
            }
        }
        overlay.push((
            PathBuf::from(path),
            nodex_core::builder::scanner::Proposed::Absent,
        ));
    }
    Ok(overlay)
}

type DiffResolution = (
    Option<nodex_core::Comparison>,
    Option<Vec<nodex_core::Step>>,
    Option<Change>,
    Option<Vec<nodex_core::Violation>>,
    Vec<nodex_core::Warning>,
);

fn resolve_diff(
    root: &Path,
    args: &CheckArgs,
    config: &nodex_core::Config,
    current: Current<'_>,
    today: Date,
) -> Result<DiffResolution> {
    let named = match args.since.as_deref() {
        Some(git_ref) => {
            let repository = ensure_repository(root, "nodex check --since")?;
            let since = ResolvedRef::resolve(&repository, git_ref)?;
            // What the steps and git's own counts read is every commit the
            // ref does not reach, which its own commit names.
            let source = since.object().to_string();
            let heads = repository
                .heads()
                .context("the commits the project is at could not be read")?;
            let (start, warning) = since.start_of_change(&repository, &heads)?;
            Some((repository, git_ref, start, source, warning))
        }
        None => None,
    };
    let (mut prior, changes, since) = match &named {
        Some((repository, git_ref, start, source, _)) => {
            let report_steps = if config.rules.immutable_baseline.is_some() {
                super::git_checkout::Steps::None
            } else {
                super::git_checkout::Steps::Range(source)
            };
            let mut prior = super::git_checkout::diff_against_ref(
                repository,
                git_ref,
                start,
                config,
                current,
                report_steps,
            )?;
            let changes = if config.rules.immutable_baseline.is_some() {
                let configured = super::git_checkout::baseline_diff(
                    root,
                    config,
                    current,
                    super::git_checkout::Steps::Range(source),
                )?;
                prior.steps = configured.steps;
                let changes = std::mem::replace(&mut prior.baseline, configured.baseline);
                prior.unread.extend(configured.unread);
                Some((changes, source.clone()))
            } else {
                None
            };
            (prior, changes, Some(source.clone()))
        }
        None => (
            super::git_checkout::baseline_diff(
                root,
                config,
                current,
                super::git_checkout::Steps::Uncommitted,
            )?,
            None,
            None,
        ),
    };
    let change = match changes {
        Some((BaselineResolution::Resolved(baseline), source)) => {
            prior.unread.extend(baseline.warnings);
            Some((
                baseline.comparison.compared_with(),
                baseline.comparison.diff().clone(),
                source,
            ))
        }
        Some((BaselineResolution::Inert { warning }, _)) => {
            prior.unread.push(warning);
            prior.unread.push(nodex_core::Warning::new(nodex_core::WarningCode::GateSuppression,
                "--since could not be resolved into a set of changed nodes, so the report covers every node rather than the scope requested"));
            None
        }
        Some((BaselineResolution::NotApplicable, _)) => None,
        None => match (&prior.baseline, since) {
            (BaselineResolution::Resolved(baseline), Some(source)) => Some((
                baseline.comparison.compared_with(),
                baseline.comparison.diff().clone(),
                source,
            )),
            (BaselineResolution::Inert { .. }, Some(_)) => {
                prior.unread.push(nodex_core::Warning::new(nodex_core::WarningCode::GateSuppression,
                    "--since could not be resolved into a set of changed nodes, so the report covers every node rather than the scope requested"));
                None
            }
            _ => None,
        },
    };
    let change = match (change, &named) {
        (Some((compared, changes, since)), Some((repository, _, start, ..))) => {
            Some(Change::Range {
                start: compared,
                changes,
                since,
                gone: repository
                    .removed_since(start.object(), &[])
                    .context("the files the change removed could not be listed")?
                    .iter()
                    .map(|path| nodex_core::path_guard::forward_string(path))
                    .collect(),
            })
        }
        _ => None,
    };
    let Prior {
        baseline,
        steps,
        mut unread,
    } = prior;
    let baseline = match baseline {
        BaselineResolution::Resolved(baseline) => {
            let BaselineDiff {
                comparison,
                warnings,
            } = *baseline;
            unread.extend(warnings);
            Some(comparison)
        }
        BaselineResolution::Inert { warning } => {
            unread.push(warning);
            None
        }
        BaselineResolution::NotApplicable => None,
    };
    let carried = match &named {
        Some((repository, _, start, ..)) if args.introduced => {
            Some(super::git_checkout::violations_at(
                repository,
                start,
                config,
                baseline.is_some(),
                root,
                current.graph,
                today,
            )?)
        }
        _ => None,
    };
    unread.extend(named.and_then(|(.., warning)| warning));
    Ok((baseline, steps, change, carried, unread))
}
