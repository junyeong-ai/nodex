use anyhow::Result;
use nodex_core::warning::{RankingExclusion, WarningDetails};
use std::path::Path;

use nodex_core::query::similar::{SimilarityFilter, SimilarityTarget};

use nodex_core::builder::{self, BuildOutcome};

use nodex_core::Listing;

use crate::format::emit_read_with;

use super::{
    SimilarityArgs, reject_non_finite_or_out_of_unit_range, reject_unknown_vocabulary,
    reject_zero_usize, unmatched,
};

pub(crate) fn run_similar(root: &Path, args: SimilarityArgs, pretty: bool) -> Result<()> {
    let config = nodex_core::load_project(root)?;

    if let Some(status) = args.status.as_deref() {
        reject_unknown_vocabulary("--status", &[status.to_string()], &config.statuses.allowed)?;
    }
    if let Some(kind) = args.kind.as_deref()
        && !config.kinds.allowed.iter().any(|k| k == kind)
    {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "--kind {kind:?} is not in kinds.allowed ({:?}); pick a known kind or omit the flag",
            config.kinds.allowed
        ))
        .into());
    }
    if let Some(limit) = args.limit {
        reject_zero_usize(limit, "--limit")?;
    }
    if let Some(cutoff) = args.min_score {
        reject_non_finite_or_out_of_unit_range(cutoff, "--min-score")?;
    }

    let filter = SimilarityFilter {
        kind: args.kind,
        status: args.status,
        parent_dir: args
            .parent_dir
            .as_deref()
            .map(|path| {
                nodex_core::path_guard::normalize_for_lookup(&path.to_string_lossy(), root)
                    .map(Into::into)
            })
            .transpose()?,
    };

    let BuildOutcome {
        graph,
        mut warnings,
        ..
    } = builder::read(root, &config)?;

    let empty = (filter.parent_dir.iter())
        .filter(|dir| {
            !(graph.nodes().values()).any(|node| node.path.parent() == Some(dir.as_path()))
        })
        .map(|dir| {
            format!(
                "no document stands directly in {:?}",
                nodex_core::path_guard::forward_string(dir)
            )
        })
        .collect();
    warnings.extend(unmatched(empty));

    // clap's `ArgGroup(required=true)` on `similar_target` guarantees
    // exactly one of `--id` / `--title` was supplied; the third arm
    // is unreachable.
    let outcome = match (args.id.as_deref(), args.title.as_deref()) {
        (Some(id), _) => nodex_core::query::similar::compute_similarity(
            &graph,
            &config,
            &SimilarityTarget::Node(id),
            &filter,
        )?,
        (None, Some(title)) => {
            let target = SimilarityTarget::Spec {
                title,
                tags: &args.tags,
            };
            nodex_core::query::similar::compute_similarity(&graph, &config, &target, &filter)?
        }
        (None, None) => {
            unreachable!("clap group enforces exactly one of --id / --title")
        }
    };
    let mut items = outcome.entries;

    if let Some(min_score) = args.min_score {
        items.retain(|e| e.score >= min_score);
    }

    // Presence is the target's, so a query carrying no positively-
    // weighted signal gives no candidate a composite — every one is
    // outside the ranking's domain (so `--min-score` can never be
    // satisfied by a fabricated 0.0) and the count is announced, never
    // silent.
    if outcome.unscored > 0 {
        warnings.push(
            nodex_core::Warning::new(
                nodex_core::WarningCode::RankingUnscored,
                format!(
                    "{} candidate(s) excluded from the ranking: the target carries no \
                 positively-weighted signal to rank by",
                    outcome.unscored
                ),
            )
            .with_details(WarningDetails::RankingUnscored {
                count: outcome.unscored,
                reason: RankingExclusion::TargetWithoutSignals,
            }),
        );
    }
    let limit = args.limit.unwrap_or(config.similarity.default_limit);
    emit_read_with(
        Listing::capped(items, Some(limit)),
        warnings,
        &config,
        pretty,
    );
    Ok(())
}
