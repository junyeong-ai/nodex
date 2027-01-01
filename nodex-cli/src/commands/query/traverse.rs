use anyhow::Result;
use std::path::Path;

use nodex_core::builder::{self, BuildOutcome};

use nodex_core::Listing;

use crate::format::emit_read_with;

use super::{reject_zero_u32, reject_zero_usize, unmatched};

pub(crate) fn run_backlinks(
    root: &Path,
    node_id: &str,
    limit: Option<usize>,
    pretty: bool,
) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    if let Some(n) = limit {
        reject_zero_usize(n, "--limit")?;
    }
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read_with_citations(root, &config)?;
    graph.require_node(node_id)?;
    let listing = nodex_core::query::traverse::BacklinkListing {
        listing: Listing::capped(
            nodex_core::query::traverse::find_backlinks(&graph, node_id),
            limit,
        ),
        citations: (graph.citations_of(node_id))
            .map(|citations| citations.into_iter().cloned().collect()),
    };
    emit_read_with(listing, warnings, &config, pretty);
    Ok(())
}

pub(crate) fn run_chain(root: &Path, node_id: &str, pretty: bool) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read(root, &config)?;
    graph.require_node(node_id)?;
    let lineage = nodex_core::query::traverse::find_lineage(&graph, node_id);
    emit_read_with(lineage, warnings, &config, pretty);
    Ok(())
}

pub(crate) fn run_node(
    root: &Path,
    id: Option<&str>,
    path: Option<&str>,
    with_body: bool,
    body_lines: Option<&str>,
    pretty: bool,
) -> Result<()> {
    let range = body_lines
        .map(|range| {
            let parsed = range.split_once(':').and_then(|(start, end)| {
                Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()?))
            });
            match parsed {
                Some((start, end)) if start > 0 && end >= start => Ok((start, end)),
                _ => Err(nodex_core::Error::InvalidArgument(
                    "--body-lines must be START:END with 1 <= START <= END".into(),
                )),
            }
        })
        .transpose()?;
    let config = nodex_core::load_project(root)?;
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read_with_citations(root, &config)?;

    let node = match (id, path) {
        (Some(id), None) => graph.require_node(id)?,
        (None, Some(p)) => {
            let normalised = nodex_core::path_guard::normalize_for_lookup(p, root)?;
            graph.require_node_by_path(Path::new(&normalised))?
        }
        _ => unreachable!("clap ArgGroup enforces exactly one of <id> or --path"),
    };

    let mut detail = nodex_core::query::traverse::find_node_entry(&graph, &config, root, &node.id)
        .expect("the node is this graph's own");

    if with_body {
        let body = nodex_core::query::read_body(root, node)?;
        detail.body = Some(match range {
            None => body,
            Some((start, end)) => {
                let lines: Vec<&str> = body.split_inclusive('\n').collect();
                if lines.is_empty() {
                    return Err(nodex_core::Error::InvalidArgument(
                        "--body-lines selects body lines, but the document has none".into(),
                    )
                    .into());
                }
                let body_start = node.body_start_line;
                let body_end = body_start + lines.len() - 1;
                if start < body_start || end > body_end {
                    return Err(nodex_core::Error::InvalidArgument(format!(
                        "--body-lines {start}:{end} reaches outside the body, which spans \
                         lines {body_start}:{body_end}"
                    ))
                    .into());
                }
                detail.body_range = Some(nodex_core::query::traverse::BodyRange {
                    start,
                    end,
                    body_start,
                    body_end,
                });
                lines[start - body_start..=end - body_start].concat()
            }
        });
    }

    emit_read_with(detail, warnings, &config, pretty);
    Ok(())
}

pub(crate) fn run_covered_by(root: &Path, code_paths: &[String], pretty: bool) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    let normalised = code_paths
        .iter()
        .map(|path| nodex_core::path_guard::normalize_for_lookup(path, root))
        .collect::<nodex_core::Result<Vec<_>>>()?;
    let BuildOutcome {
        graph,
        mut warnings,
        ..
    } = builder::read(root, &config)?;
    let items = nodex_core::query::traverse::find_covered_by(
        &graph,
        &normalised.iter().map(String::as_str).collect::<Vec<_>>(),
        &config.parser.extensions,
    );
    let absent = (normalised.iter())
        .filter(|path| !items.iter().any(|item| item.paths.contains(path)))
        .filter(|path| std::fs::symlink_metadata(root.join(path)).is_err())
        .map(|path| format!("nothing stands at {path}"))
        .collect();
    warnings.extend(unmatched(absent));
    emit_read_with(Listing::new(items), warnings, &config, pretty);
    Ok(())
}

pub(crate) fn run_dependents(
    root: &Path,
    id: &str,
    depth: u32,
    relations: Vec<String>,
    pretty: bool,
) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    // Flags are judged before the graph is built, so a project the build
    // refuses cannot mask a flag bug. `--depth 0` is rejected for symmetry with every other zero-cap input — at depth 0 the
    // traversal would never expand past the seed and report zero
    // dependents regardless of the corpus, which the operator never
    // asked for.
    reject_zero_u32(depth, "--depth")?;
    if !relations.is_empty() {
        let known = config.authored_relations();
        let unknown: Vec<&str> = relations
            .iter()
            .filter(|r| !known.contains(r.as_str()))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            let known_sorted: Vec<&str> = known.iter().map(String::as_str).collect();
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "--relations contains unknown value(s) {unknown:?}; known: {known_sorted:?}"
            ))
            .into());
        }
    }
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read(root, &config)?;
    let report =
        nodex_core::query::dependents::find_dependents(&graph, id, Some(depth), &relations)?;
    emit_read_with(report, warnings, &config, pretty);
    Ok(())
}

pub(crate) fn run_neighborhood(root: &Path, id: &str, depth: u32, pretty: bool) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    // `--depth 0` would return the seed alone — `find_neighborhood`
    // supports that semantic at the library level (it's a legitimate
    // "no traversal" probe for composed callers), but at the CLI the
    // input is degenerate: the operator typed "give me a
    // neighbourhood" and asked for a corpus of one. Reject up-front,
    // symmetric with every other zero-cap input.
    reject_zero_u32(depth, "--depth")?;
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read(root, &config)?;
    let result = nodex_core::query::structure::find_neighborhood(&graph, id, depth)?;
    emit_read_with(result, warnings, &config, pretty);
    Ok(())
}

pub(crate) fn run_components(
    root: &Path,
    max_size: Option<usize>,
    limit: Option<usize>,
    pretty: bool,
) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    for (value, flag) in [(max_size, "--max-size"), (limit, "--limit")] {
        if let Some(n) = value {
            reject_zero_usize(n, flag)?;
        }
    }
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read(root, &config)?;
    let items = nodex_core::query::structure::find_components(&graph, max_size);
    emit_read_with(Listing::capped(items, limit), warnings, &config, pretty);
    Ok(())
}
