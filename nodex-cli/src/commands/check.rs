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
    BaselineDiff, BaselineResolution, Checkout, Current, Prior, ensure_repository, staged_tree,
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
    /// Validate proposed content before it is written, as `PATH=SOURCE`
    /// pairs. Repeatable: every pair is overlaid into ONE graph build so
    /// cross-proposal references resolve (a `supersede` that rewrites N
    /// referrers gates as one atomic edit). `PATH` is the in-project
    /// document the bytes would become; `SOURCE` is `-` for stdin or a
    /// file path resolved against the invoking directory (not `-C DIR`;
    /// the proposed bytes may legitimately live outside the project). The
    /// same immutability / schema / cross-field rules gate the edit at
    /// its source instead of every agent reimplementing them. At most one
    /// `SOURCE` may be `-` (stdin is one stream); a target path may appear
    /// once. Mutually exclusive with `--since`.
    #[arg(long, value_name = "PATH=SOURCE", conflicts_with = "since")]
    pub content: Vec<String>,
    /// Validate removing the file at `PATH` before it is removed, judged
    /// with every `--content` pair as one change, so a removal and the edits
    /// that repoint what cites it gate together. Repeatable; a path may
    /// appear once across `--content` and `--remove`. Mutually exclusive
    /// with `--since`.
    #[arg(long, value_name = "PATH", conflicts_with = "since")]
    pub remove: Vec<String>,
    /// Narrow the `violations` list to one severity. Presentation only:
    /// `has_errors`, the per-proposal verdicts and the exit code answer for
    /// every violation checked, and anything the envelope stops carrying
    /// rides a `gate_suppression` warning.
    #[arg(long, value_enum)]
    pub severity: Option<CheckSeverity>,
    /// Narrow the report to the violations the change since the given
    /// git ref answers for, as each rule decides. Activates diff-aware
    /// rules (e.g. `frontmatter_immutable`).
    #[arg(long, value_name = "REF")]
    pub since: Option<String>,
    /// Report only what the project did not carry at the `--since` ref,
    /// judged under this project's config with the history that commit had,
    /// so a stricter rule holds a change to what it adds without failing it
    /// on what came before. Lock and step findings are always reported.
    #[arg(long, requires = "since")]
    pub introduced: bool,
    /// Judge the project as the next commit records it — the index git is
    /// committing — instead of the working tree, so an unstaged edit or a
    /// file never added is not judged, as it is not committed. Under the hook
    /// of a `git commit -a` or `git commit <path>` that index is the one git
    /// names in `GIT_INDEX_FILE`. The index's own `nodex.toml` is the config.
    /// Mutually exclusive with `--content` and `--remove`.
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
        check_report.violations.retain(|violation| {
            !locks.contains(&violation.rule_id)
                || violation
                    .path
                    .as_ref()
                    .is_some_and(|path| proposals.iter().any(|(proposed, ..)| proposed == path))
        });
    }
    // Released before a verdict can end the process, which runs no destructor.
    drop(target.staged);

    // The proposed nodes' absolute warning view, captured from the
    // overlay report before the introduced-delta filter consumes it.
    // Absolute means superset: a warning the proposal itself introduces
    // appears here AND in `violations` — `standing` answers "what does
    // this doc carry in the proposed state", the delta answers "what
    // did this write add", and the two questions overlap by design.
    let standing = target.proposals.as_ref().map(|proposals| {
        check_report
            .violations
            .iter()
            .filter(|v| {
                v.severity == Severity::Warning
                    && v.path.as_deref().is_some_and(|p| {
                        proposals
                            .iter()
                            .any(|(path, in_scope, _)| *in_scope && p == path)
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
    let violations_filtered: Vec<_> = if let Some(before) = &target.baseline_violations {
        nodex_core::rules::introduced_violations(check_report.violations, before)
    } else {
        check_report.violations
    };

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
        total: violations_final.len(),
        violations: violations_final,
        skipped_rules: check_report.skipped_rules,
        rule_coverage: check_report.rule_coverage,
        has_errors,
        proposals,
        standing,
    };

    // The ones the filter took out of the list, less any the response reports
    // elsewhere: a warning `standing` still carries was never hidden, and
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
    /// What the project gained since the commit named.
    Range(nodex_core::diff::GraphDiff, String),
    Proposal(nodex_core::diff::GraphDiff),
}

impl CheckTarget {
    fn since(&self) -> Since<'_> {
        let baseline = self.baseline.as_ref();
        match &self.change {
            Some(Change::Range(changes, since)) if self.baseline_violations.is_none() => {
                Since::Narrowed {
                    baseline,
                    changes,
                    since,
                }
            }
            Some(Change::Range(changes, _) | Change::Proposal(changes)) => {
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

    let outcome = nodex_core::builder::build(root, &config, false).context("graph build failed")?;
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
    let mut config = nodex_core::Config::load(&files)?;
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
                standing.admits(path)?,
                nodex_core::ProposalChange::Removal,
            ));
            continue;
        }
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
    // A path neither scan admits is vacuously clean whatever it contains — a
    // write gate would pass on a misaimed path having validated nothing. Said
    // out loud, so the green is never silent; the per-proposal `in_scope` flag
    // carries the same fact.
    warnings.extend(
        out_of_scope
            .into_iter()
            .filter(|path| !after.graph.citations().files.contains(path))
            .map(|path| {
                nodex_core::Warning::new(
                    nodex_core::WarningCode::ScopeCoverage,
                    format!(
                        "path {:?} is out of scope — the proposed content was validated against \
                         no rule (nodex governs no document there); verify the path or \
                         scope.include",
                        nodex_core::path_guard::forward_string(path)
                    ),
                )
            }),
    );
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
            let since = super::git_checkout::ResolvedRef::resolve(&repository, git_ref)?;
            Some((repository, since))
        }
        None => None,
    };
    let (mut prior, changes, since) = match &named {
        Some((repository, since)) => {
            let report_steps = if config.rules.immutable_baseline.is_some() {
                super::git_checkout::Steps::None
            } else {
                super::git_checkout::Steps::Range(since.object())
            };
            let mut prior = super::git_checkout::diff_against_ref(
                repository,
                since,
                config,
                current,
                report_steps,
            )?;
            let changes = if config.rules.immutable_baseline.is_some() {
                let configured = super::git_checkout::baseline_diff(
                    root,
                    config,
                    current,
                    super::git_checkout::Steps::Range(since.object()),
                )?;
                prior.steps = configured.steps;
                let changes = std::mem::replace(&mut prior.baseline, configured.baseline);
                prior.unread.extend(configured.unread);
                Some((changes, since.object().to_string()))
            } else {
                None
            };
            (prior, changes, Some(since.object().to_string()))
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
            Some(Change::Range(baseline.comparison.diff().clone(), source))
        }
        Some((BaselineResolution::Inert { warning }, _)) => {
            prior.unread.push(warning);
            prior.unread.push(nodex_core::Warning::new(nodex_core::WarningCode::GateSuppression,
                "--since could not be resolved into a set of changed nodes, so the report covers every node rather than the scope requested"));
            None
        }
        Some((BaselineResolution::NotApplicable, _)) => None,
        None => match (&prior.baseline, since) {
            (BaselineResolution::Resolved(baseline), Some(source)) => {
                Some(Change::Range(baseline.comparison.diff().clone(), source))
            }
            (BaselineResolution::Inert { .. }, Some(_)) => {
                prior.unread.push(nodex_core::Warning::new(nodex_core::WarningCode::GateSuppression,
                    "--since could not be resolved into a set of changed nodes, so the report covers every node rather than the scope requested"));
                None
            }
            _ => None,
        },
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
        Some((repository, since)) if args.introduced => Some(super::git_checkout::violations_at(
            repository,
            since,
            config,
            baseline.is_some(),
            root,
            current.graph,
            today,
        )?),
        _ => None,
    };
    Ok((baseline, steps, change, carried, unread))
}
