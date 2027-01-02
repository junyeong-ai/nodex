use anyhow::{Context, Result};
use clap::Args;
use jiff::civil::Date;
use nodex_core::builder::scanner::ProjectFiles;
use nodex_core::{ProjectHistory, Warning, WarningCode};
use std::path::Path;

use crate::format::{Envelope, print_json};

use super::git_checkout::{Checkout, ResolvedRef, Sides, ensure_repository};

/// Args for `nodex impact`.
#[derive(Args)]
pub struct ImpactArgs {
    /// The git ref the change is measured against: what AFTER holds since the
    /// two parted is judged, and what BEFORE gained since is not
    pub before: String,
    /// The git ref that made the change.
    pub after: String,
    /// Expand each changed document's dependents to N hops (default 1: the
    /// documents that reference it directly)
    #[arg(long, default_value_t = 1)]
    pub depth: u32,
    /// Follow only these relations to dependents (comma-separated; default:
    /// every relation). `broken` lists every broken reference regardless
    #[arg(long, value_delimiter = ',')]
    pub relations: Vec<String>,
}

pub fn run(root: &Path, args: ImpactArgs, pretty: bool, today: Date) -> Result<()> {
    let repository = ensure_repository(root, "nodex impact")?;

    if args.depth == 0 {
        return Err(nodex_core::error::Error::InvalidArgument(
            "--depth 0 expands nothing; pass a value >= 1".into(),
        )
        .into());
    }

    let after = ResolvedRef::resolve(&repository, &args.after)?;
    let named = ResolvedRef::resolve(&repository, &args.before)?;
    let tip = named.object().to_string();
    let (before, started) = named.start_of_change(&repository, &[after.object().to_string()])?;
    let checkout = Checkout::acquire(&repository)?;
    let sides = Sides::read(root, &repository, &checkout, &before, &after)?;
    let config = &sides.config;
    // Both graphs carry the lens's relations and no others, so the lens is
    // the vocabulary `--relations` names: a relation it does not declare
    // matches no edge on either side.
    let known = config.authored_relations();
    let unknown: Vec<&str> = args
        .relations
        .iter()
        .filter(|r| !known.contains(r.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        let known_sorted: Vec<&str> = known.iter().map(String::as_str).collect();
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "--relations contains unknown value(s) {unknown:?}; known to {}'s config: {known_sorted:?}",
            args.after
        ))
        .into());
    }

    let diff = nodex_core::diff::compute_diff(&sides.before.graph, &sides.after.graph);
    // Whether a file stands at a path is asked of each ref's own tree, held
    // while its references are judged.
    let files = repository.locate(checkout.dir());
    let broken_at = |graph: &nodex_core::Graph, at: &ResolvedRef, changes| {
        nodex_core::rules::broken_references(
            graph,
            config,
            ProjectFiles::working_tree(&files).checked_out_from(root),
            &ProjectHistory::at(config, root, at.object())?,
            changes,
            today,
        )
    };
    checkout.hold(&after.required_tree(&repository)?)?;
    let graph = sides
        .after
        .with_citations(&files, checkout.dir(), config)
        .with_context(|| {
            format!(
                "what cites the documents of {} could not be read",
                args.after
            )
        })?
        .graph;
    let mut broken = broken_at(&graph, &after, Some(&diff))?;
    // What `before` had broken already only ever takes away from that.
    if !broken.is_empty() {
        checkout.hold(&before.required_tree(&repository)?)?;
        let carried = broken_at(&sides.before.graph, &before, None)?;
        broken = nodex_core::rules::introduced_violations(broken, &carried);
    }

    let mut warnings = sides.warnings;
    warnings.extend(started);
    if before.object() == after.object() {
        let as_they_stand = match tip == after.object() {
            true => String::new(),
            false => format!(
                "; `nodex diff {} {}` compares the two as they stand",
                args.before, args.after
            ),
        };
        warnings.push(Warning::new(
            WarningCode::ChangeStart,
            format!(
                "{} holds nothing {} does not, so there is no change to judge. What is not \
                 committed is in neither: `nodex check` judges it{as_they_stand}",
                args.after, args.before
            ),
        ));
    }
    let report = nodex_core::ImpactReport {
        before: before.object().to_string(),
        after: after.object().to_string(),
        impacted: nodex_core::find_impacted(
            &sides.before.graph,
            &graph,
            &diff,
            &args.relations,
            args.depth,
        ),
        broken,
        diff,
    };
    print_json(&Envelope::with_warnings(report, warnings), pretty);

    Ok(())
}
