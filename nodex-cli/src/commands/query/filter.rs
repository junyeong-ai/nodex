use anyhow::Result;
use jiff::civil::Date;
use std::path::Path;

use nodex_core::query::recent::{RecentFilter, RecentSince};

use nodex_core::builder::{self, BuildOutcome};

use nodex_core::query::{DetectionListing, Listing};

use crate::format::emit_read_with;

use super::{
    NodesArgs, RecentArgs, SearchArgs, reject_empty_csv_entries, reject_unknown_vocabulary,
    reject_zero_u32, reject_zero_usize, unmatched,
};

/// True when `field` is one of the five `NodeRef` identity spine
/// fields (projected in place), as opposed to an enrichment field that
/// lands under `attrs`.
fn is_spine_field(field: &str) -> bool {
    nodex_core::query::NODE_REF_FIELDS.contains(&field)
}

pub(crate) fn run_nodes(root: &Path, args: NodesArgs, pretty: bool) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    reject_empty_csv_entries("--kind", &args.kind)?;
    reject_empty_csv_entries("--status", &args.status)?;
    reject_empty_csv_entries("--tag", &args.tag)?;
    reject_empty_csv_entries("--fields", &args.fields)?;
    reject_empty_csv_entries("--missing", &args.missing)?;
    reject_unknown_vocabulary("--kind", &args.kind, &config.kinds.allowed)?;
    reject_unknown_vocabulary("--status", &args.status, &config.statuses.allowed)?;
    // `--fields` accepts the NodeRef identity spine PLUS any field the
    // project declares (other built-ins like `owner` / `created` / `tags`,
    // and `attrs` keys) — so an agent pulls a document's own frontmatter
    // in one listing instead of reparsing files. The vocabulary is the
    // spine ∪ `Config::declared_fields_universe()`; anything else is a
    // INVALID_ARGUMENT, never a silently dropped field.
    let mut field_vocab = config.declared_fields_universe();
    field_vocab.extend(
        nodex_core::query::NODE_REF_FIELDS
            .iter()
            .map(|s| (*s).to_string()),
    );
    let field_vocab: Vec<String> = field_vocab.into_iter().collect();
    reject_unknown_vocabulary("--fields", &args.fields, &field_vocab)?;
    reject_unknown_vocabulary("--missing", &args.missing, &field_vocab)?;
    // `--where field=value`: exact equality over the same scalar
    // vocabulary as `--fields`, read with the same logic as a
    // `cross_field` when predicate. Parse FIELD=VALUE (first `=` splits),
    // reject a missing separator / empty field, and reject an unknown
    // field — an undeclared field would silently match nothing (the
    // silent-skip failure mode the other vocabulary flags already refuse).
    // A collection-valued built-in is refused for the same reason
    // `cross_field` refuses equals/in on one at load: equality compares
    // against a comma-joined string and silently misses multi-value
    // documents. The value is otherwise unconstrained: a free-form attr
    // legitimately holds any sentinel.
    let mut field_equals: Vec<(String, String)> = Vec::new();
    for clause in &args.where_ {
        let (key, value) = clause.split_once('=').ok_or_else(|| {
            nodex_core::error::Error::InvalidArgument(format!(
                "--where {clause:?} is not FIELD=VALUE — exact equality only \
                 (e.g. --where owner=alice)"
            ))
        })?;
        if key.is_empty() {
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "--where {clause:?} has an empty field name"
            ))
            .into());
        }
        if config.parser.is_collection_field(key) {
            return Err(nodex_core::error::Error::InvalidArgument(format!(
                "--where {clause:?}: {key:?} is a collection-valued field; equality would \
                 compare against a comma-joined string and silently miss multi-value \
                 documents. Use --tag for tag membership"
            ))
            .into());
        }
        field_equals.push((key.to_string(), value.to_string()));
    }
    let where_keys: Vec<String> = field_equals.iter().map(|(k, _)| k.clone()).collect();
    reject_unknown_vocabulary("--where field", &where_keys, &field_vocab)?;
    if let Some(n) = args.limit {
        reject_zero_usize(n, "--limit")?;
    }
    // An empty TEXT is contained in every body, so it would narrow nothing
    // while reading as a search that matched the whole corpus.
    if args.body_contains.as_deref() == Some("") {
        return Err(nodex_core::error::Error::InvalidArgument(
            "--body-contains needs non-empty text; omit it to list without reading bodies".into(),
        )
        .into());
    }

    let BuildOutcome {
        graph,
        mut warnings,
        ..
    } = builder::read(root, &config)?;
    let filter = nodex_core::NodeFilter {
        kinds: args.kind,
        statuses: args.status,
        tags: args.tag,
        require_all_tags: args.all_tags,
        field_equals,
        missing_fields: args.missing,
    };
    warnings.extend(unmatched(filter.unheld(&graph)));
    // Route each requested field: identity spine projects in place,
    // everything else enriches `attrs`. With no `--fields`, project the
    // full spine explicitly so the default listing always carries the
    // five-field identity (never a bare object).
    let (spine_fields, extra_fields): (Vec<String>, Vec<String>) = if args.fields.is_empty() {
        (
            nodex_core::query::NODE_REF_FIELDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            Vec::new(),
        )
    } else {
        args.fields.iter().cloned().partition(|f| is_spine_field(f))
    };
    let items = match args.body_contains.as_deref() {
        Some(text) => nodex_core::find_nodes_containing(
            &graph,
            root,
            &filter,
            text,
            &spine_fields,
            &extra_fields,
        )?,
        None => nodex_core::find_nodes_projected(&graph, &filter, &spine_fields, &extra_fields),
    };
    emit_read_with(
        Listing::capped(items, args.limit),
        warnings,
        &config,
        pretty,
    );
    Ok(())
}

pub(crate) fn run_search(root: &Path, args: SearchArgs, pretty: bool) -> Result<()> {
    let keyword = &args.keyword;
    let statuses: Option<Vec<String>> = args.status.map(|value| {
        value
            .split(',')
            .map(|status| status.trim().to_string())
            .collect()
    });
    // An empty keyword is a substring of every document, so it would
    // "match" the whole corpus at partial weight — the opposite of a
    // keyword search and a silent surprise, not an error the operator
    // intended. Refuse it up front (no config needed), symmetric with the
    // other degenerate-input guards (`--status`, `--limit`).
    if keyword.is_empty() {
        return Err(nodex_core::error::Error::InvalidArgument(
            "search keyword must not be empty — an empty keyword matches every document, \
             which is never a meaningful search"
                .into(),
        )
        .into());
    }
    let config = nodex_core::load_project(root)?;
    // An unknown status would silently match zero nodes and return a
    // successful empty result — the silent-skip failure mode every
    // other vocabulary-taking flag (`query nodes --status`, `--kind`)
    // already refuses. Omit `--status` entirely to search every status.
    if let Some(statuses) = &statuses {
        reject_empty_csv_entries("--status", statuses)?;
        reject_unknown_vocabulary("--status", statuses, &config.statuses.allowed)?;
    }
    if let Some(n) = args.limit {
        reject_zero_usize(n, "--limit")?;
    }
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read(root, &config)?;
    let items = nodex_core::search(&graph, &config.search.weights, keyword, statuses.as_deref());
    emit_read_with(
        Listing::capped(items, args.limit),
        warnings,
        &config,
        pretty,
    );
    Ok(())
}

pub(crate) fn run_recent(root: &Path, args: RecentArgs, pretty: bool, today: Date) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    // A zero-day window is degenerate; a zero limit silently empties the
    // listing.
    if args.since.is_none() {
        reject_zero_u32(args.days, "--days")?;
    }
    reject_zero_usize(args.limit, "--limit")?;
    if let Some(k) = &args.kind {
        reject_unknown_vocabulary("--kind", std::slice::from_ref(k), &config.kinds.allowed)?;
    }
    let BuildOutcome {
        graph, warnings, ..
    } = builder::read(root, &config)?;

    let since = match args.since {
        Some(d) => RecentSince::Date(d),
        None => RecentSince::Days(args.days),
    };
    let filter = RecentFilter {
        since,
        kind: args.kind,
        field: args.field.into(),
    };
    let outcome = nodex_core::query::recent::find_recent(&graph, &filter, today);
    emit_read_with(
        DetectionListing {
            listing: Listing::capped(outcome.entries, Some(args.limit)),
            subjects: outcome.subjects,
            unjudged: outcome.unjudged,
        },
        warnings,
        &config,
        pretty,
    );
    Ok(())
}
