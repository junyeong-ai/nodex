use anyhow::Result;
use jiff::civil::Date;
use std::path::Path;

use nodex_core::builder::{self, BuildOutcome};

use nodex_core::query::{DetectionListing, Listing};

use crate::format::emit_read_with;

use super::reject_zero_usize;

pub(crate) fn run_orphans(
    root: &Path,
    limit: Option<usize>,
    pretty: bool,
    today: Date,
) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    if let Some(n) = limit {
        reject_zero_usize(n, "--limit")?;
    }
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read_with_citations(root, &config)?;
    let outcome = nodex_core::query::detect::find_orphans(&graph, &config, today);
    emit_read_with(
        DetectionListing {
            listing: Listing::capped(outcome.entries, limit),
            subjects: outcome.subjects,
            unjudged: outcome.unjudged,
        },
        warnings,
        &config,
        pretty,
    );
    Ok(())
}

pub(crate) fn run_stale(
    root: &Path,
    limit: Option<usize>,
    pretty: bool,
    today: Date,
) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    if let Some(n) = limit {
        reject_zero_usize(n, "--limit")?;
    }
    let BuildOutcome {
        graph,
        mut warnings,
        ..
    } = builder::read(root, &config)?;
    let outcome = match nodex_core::query::detect::find_stale(&graph, &config, today) {
        Some(outcome) => outcome,
        None => {
            warnings.push(nodex_core::Warning::new(
                nodex_core::WarningCode::ThresholdUndeclared,
                "`[detection].stale_days` is not set, so staleness is not tracked and no document \
                 was measured; set it to list the documents whose `reviewed` date is that many \
                 days old",
            ));
            nodex_core::query::DetectionOutcome::inert()
        }
    };
    emit_read_with(
        DetectionListing {
            listing: Listing::capped(outcome.entries, limit),
            subjects: outcome.subjects,
            unjudged: outcome.unjudged,
        },
        warnings,
        &config,
        pretty,
    );
    Ok(())
}

pub(crate) fn run_issues(
    root: &Path,
    info: bool,
    baseline: &crate::commands::baseline::BaselineArg,
    pretty: bool,
    today: Date,
) -> Result<()> {
    let mut config = nodex_core::load_project(root)?;
    baseline.apply_to(&mut config);
    let BuildOutcome {
        graph,
        mut warnings,
        ..
    } = builder::read_with_citations(root, &config)?.listing_parse_failures();

    // The same diff context a default `check` runs under — the
    // configured `rules.immutable_baseline`, resolved through the one
    // shared substrate — so "what's broken?" and `check` can never
    // disagree about the immutability violations, nor about the inert
    // advisory (baseline set, immutability rules declared, root not a
    // git work tree — one wording, constructed in the substrate). The
    // baseline build's own warnings (e.g. a document unparseable at
    // the baseline, which silently disables its diff-aware rules) ride
    // along to the envelope.
    use crate::commands::git_checkout::{BaselineResolution, Current, Prior};
    let Prior {
        baseline,
        steps,
        unread,
    } = crate::commands::git_checkout::baseline_diff(
        root,
        &config,
        Current {
            graph: &graph,
            files: root,
        },
        crate::commands::git_checkout::Steps::Uncommitted,
    )?;
    warnings.extend(unread);
    let comparison = match baseline {
        BaselineResolution::Resolved(baseline) => {
            warnings.extend(baseline.warnings);
            Some(baseline.comparison)
        }
        BaselineResolution::Inert { warning } => {
            warnings.push(warning);
            None
        }
        BaselineResolution::NotApplicable => None,
    };
    let mut report = nodex_core::query::issues::find_issues(
        &graph,
        &config,
        root,
        &nodex_core::ProjectHistory::of(&config, root)?,
        comparison.as_ref(),
        steps.as_deref(),
        today,
    )?;
    if !info {
        report
            .unresolved_edges
            .retain(|edge| edge.severity != nodex_core::config::UnresolvedSeverity::Info);
    }
    emit_read_with(report, warnings, &config, pretty);
    Ok(())
}
