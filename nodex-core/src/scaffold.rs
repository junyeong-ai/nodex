//! Scaffold new document nodes.
//!
//! Writes the frontmatter a new document has at birth — its identity, the
//! status its kind starts at, today's date where the project asks when it was
//! created or updated — and what the caller supplies
//! ([`ScaffoldSpec::fields`], [`ScaffoldSpec::body`]). A field the project
//! requires and nobody has answered yet is left out, so `check` goes on
//! saying it is missing: a value written in its place would answer for the
//! author.
//!
//! Creation paths come from `scaffold.paths` or an explicit path;
//! classification globs never choose where a document is created.
//!
//! Validation rides the same full-graph overlay substrate as
//! `check --content <path>=<source>`: the before-graph is built live from the
//! working tree (no `graph.json` snapshot, no prior `nodex build`),
//! the composed document is overlaid, and the proposal answers for
//! exactly the Error-severity violations it *introduces* — when the
//! caller supplied content or the write replaces a document. A new
//! document the caller supplied nothing for is written all the same: its own
//! findings are the list of what to fill in, and ride the envelope as
//! warnings.

use globset::Glob;
use jiff::civil::Date;
use regex::Regex;
use schemars::JsonSchema;
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::config::{Config, parse_when};
use crate::error::{Error, Result};
use crate::model::{Graph, Kind};
use crate::parser::identity::infer_id;
use crate::warning::Warning;

/// User-supplied scaffold parameters. All override fields are optional.
#[derive(Debug, Clone)]
pub struct ScaffoldSpec {
    pub kind: Kind,
    pub title: String,
    /// Overrides automatic id inference when `Some`.
    pub id: Option<String>,
    /// Overrides automatic path inference when `Some`. Relative to root.
    pub path: Option<PathBuf>,
    /// Caller-supplied markdown body. `None` renders the default `# title`
    /// skeleton.
    pub body: Option<String>,
    /// Caller-supplied frontmatter fields as `(key, YAML value)` pairs,
    /// rendered right after the four identity lines. A key whose value has a
    /// canonical source — a
    /// dedicated spec field, config derivation, or the structural
    /// filesystem path — is refused (`validate_field_keys` names the exact
    /// set), as are duplicate keys.
    pub fields: Vec<(String, String)>,
}

/// Outcome of a scaffold request. When `write = false` (dry-run),
/// `written` is `false` and the file is untouched.
///
/// Advisory notes the caller might want to surface live in the
/// separate `Vec<String>` returned alongside this struct, never on the
/// struct itself — the JSON envelope contract puts `warnings` at the
/// envelope level, not inside `data`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ScaffoldResult {
    pub id: String,
    #[serde(serialize_with = "crate::model::node::serialize_path_forward")]
    pub path: PathBuf,
    pub content: String,
    pub written: bool,
    /// Documents like the new one, to compare before keeping both.
    pub candidates: crate::Listing<crate::SimilarityEntry>,
}

/// `--field` keys with a canonical source that `fields` must not shadow.
/// `status` derives from `statuses.initial` and changes via the lifecycle
/// seam with its terminal/vocabulary/cross_field guards; `id` / `title` /
/// `kind` have dedicated spec fields — accepting any of them through
/// `fields` would create a second, weaker path to the same values. `path`
/// is refused too, but as a [`crate::config::is_reserved_structural_field`]
/// (the structural filesystem path, set via the path spec field, never
/// frontmatter), so `validate_field_keys` composes that check rather than
/// listing `path` here.
const RESERVED_FIELD_KEYS: &[&str] = &["id", "title", "kind", "status"];

/// Scaffold a new node.
///
/// When `write` is `true`, the file is written atomically (temp file +
/// rename) and `ScaffoldResult::written` is set. Existing files are
/// rejected unless `force` is set; a `--force` overwrite (or the
/// re-creation of a document deleted since `rules.immutable_baseline`)
/// additionally consults the immutability lock through `probe` and is
/// refused when the project's own `check` would flag the rewrite.
///
/// Returns `(result, warnings)` so the caller can surface warnings at
/// the JSON-envelope level (`{ ok, data, warnings }`) without fishing them
/// out of `data`.
pub fn scaffold(
    root: &Path,
    spec: ScaffoldSpec,
    config: &Config,
    probe: &crate::mutate::BaselineProbe,
    write: bool,
    force: bool,
    today: Date,
) -> Result<(ScaffoldResult, Vec<Warning>)> {
    // 1. Validate kind against config, and the supplied fields' keys.
    if !config
        .kinds
        .allowed
        .contains(&spec.kind.as_str().to_string())
    {
        return Err(Error::InvalidArgument(format!(
            "unknown kind {:?}; allowed: {:?}",
            spec.kind.as_str(),
            config.kinds.allowed
        )));
    }
    validate_field_keys(&spec.fields)?;
    if let Some(line) = (spec.body.as_deref())
        .map(crate::parser::frontmatter::canonicalize)
        .and_then(|body| crate::parser::frontmatter::authored_block(&body))
    {
        return Err(Error::InvalidArgument(format!(
            "the body opens a frontmatter block on line {line}, and scaffold writes the document's \
             own; pass the text below the block, and its fields with --field"
        )));
    }

    // 2. Build the before-graph live from the working tree (read-only,
    //    cache untouched) — the one graph that drives sequence
    //    numbering, collision detection, similarity, and the validation
    //    delta below. A project whose graph cannot build (e.g. a
    //    pre-existing duplicate id) blocks scaffold with the build's
    //    typed error: a new document cannot be validated against a
    //    graph that does not exist.
    let before = crate::builder::build_with_overlay(root, config, &[])?;

    // 3. Resolve the explicitly supplied or configured creation path.
    let rel_path = match spec.path.clone() {
        Some(p) => p,
        None => infer_path(&spec.kind, &spec.title, &before.graph, config)?,
    };

    // Scaffold targets must wear one of the project's document
    // extensions; otherwise nothing downstream (parser, link
    // extraction, scanner globs) would treat the file as in-graph.
    let target_ext = rel_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"));
    if !target_ext.as_deref().is_some_and(|ext| {
        config
            .parser
            .extensions
            .iter()
            .any(|allowed| allowed == ext)
    }) {
        return Err(Error::InvalidArgument(format!(
            "scaffold target must end with one of {:?}; got {}",
            config.parser.extensions,
            rel_path.display()
        )));
    }

    // The one canonical normalization every user-supplied document path
    // gets (symmetric with `check --content` and `rename`): fold `\` to
    // `/`, refuse traversal / absolute forms, collapse `.` segments —
    // so `./docs/a.md`, `docs\a.md`, and `docs/a.md` all name the same
    // document, id inference and the admission probe key on the
    // scanner's root-relative form, and the write lands exactly where
    // the envelope says it did.
    let rel_path = PathBuf::from(crate::path_guard::normalize_doc_path(
        root,
        &rel_path.to_string_lossy(),
    )?);

    let abs_path = root.join(&rel_path);

    // 4. Resolve id (explicit override or infer via existing identity
    //    rules). An explicit id must be reference-safe — inferred ids
    //    are slugs by construction and need no check.
    if let Some(explicit) = &spec.id {
        crate::model::validate_explicit_id(explicit)?;
    }
    let id = spec
        .id
        .clone()
        .or_else(|| {
            force
                .then(|| {
                    before
                        .graph
                        .node_by_path(&rel_path)
                        .map(|node| node.id.clone())
                })
                .flatten()
        })
        .unwrap_or_else(|| infer_id(&rel_path, &spec.kind, &config.identity));
    detect_id_collision(&id, &rel_path, &before.graph)?;

    // 5. Reject existing file unless --force. `symlink_metadata`, as in
    // `rename`'s destination probe: the question is whether the name is
    // taken, and `exists` answers whether it *resolves*. A link pointing at
    // nothing is an entry someone made, and asking the wrong question let it
    // reach the write, where the root guard refuses the link's target and
    // reports a path escaping the project — of a path plainly inside it.
    let replaces = std::fs::symlink_metadata(&abs_path).is_ok();
    if replaces && !force {
        return Err(Error::Exists(abs_path));
    }
    let revision = if write && !crate::path_guard::is_symlink(&abs_path) {
        match std::fs::read(&abs_path) {
            Ok(bytes) => {
                let revision = crate::hash::sha256_hex(&bytes);
                crate::mutate::ensure_source_revision(root, &before.graph, &rel_path, &revision)?;
                Some(revision)
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(Error::Io {
                    path: abs_path,
                    source,
                });
            }
        }
    } else {
        None
    };

    // 5.1 Build frontmatter YAML and body.
    let content = render_document(&id, &spec, &rel_path, config, today);

    // 5.5 Refuse a target the scan would never admit — outside
    // scope.include, or inside scope.exclude: the file would be written and then silently
    // ignored by every subsequent build, a document the graph can never
    // see. The probe overlays the exact bytes the write would produce
    // through the same scope authority the build uses, so the verdict
    // here and the post-write scan's cannot disagree.
    let scan = crate::builder::scanner::scan_scope_with_overlay(
        root,
        config,
        &[(
            rel_path.clone(),
            crate::builder::scanner::Proposed::Content(content.clone()),
        )],
    )?;
    if !scan.paths.contains(&rel_path) {
        let in_use = scan
            .aliases
            .iter()
            .find(|(unused, _)| *unused == rel_path)
            .map(|(_, named)| {
                format!(
                    "the same document is named {:?} there, and the graph carries one name per \
                     document; use that path",
                    crate::path_guard::forward_string(named)
                )
            });
        let undescended = in_use.or_else(|| {
            scan.unfollowed
                .iter()
                .find(|link| rel_path.starts_with(link))
                .map(|link| {
                    format!(
                        "it is below {:?}, a directory symlink the scan does not descend; set \
                     scope.follow_symlinks or write to the directory the link points at",
                        crate::path_guard::forward_string(link)
                    )
                })
        });
        let cause = undescended.as_deref().unwrap_or(
            "it is outside scope.include / inside scope.exclude; adjust the path or the scope \
             config in nodex.toml",
        );
        return Err(Error::InvalidArgument(format!(
            "scaffold target {:?} would never be graphed — {cause}",
            crate::path_guard::forward_string(&rel_path)
        )));
    }

    // 5.6 Refuse a filename the project's `rules.naming` reject. scaffold
    // derives the name from the title (a sequential rule auto-numbers it;
    // see `next_filename_stem`), but an arbitrary naming pattern the slug
    // can't satisfy would be written and then flagged by the project's
    // own `filename_pattern` check — the self-consistency invariant. The
    // same predicate the rule uses decides here, so they cannot disagree;
    // the caller supplies `--path` with a conforming name instead.
    if let Some(rule) = crate::rules::naming::first_filename_violation(config, &rel_path) {
        return Err(Error::InvalidArgument(format!(
            "scaffold target {:?} violates rules.naming pattern {:?} (glob {:?}); pass --path \
             with a conforming filename, or set sequential = true / adjust the naming rule",
            crate::path_guard::forward_string(&rel_path),
            rule.pattern,
            rule.glob,
        )));
    }

    // 5.6 The declared lifecycle, for a `--force` overwrite that keeps the
    // record's id. Rewriting a document from config defaults resets its
    // status, which for a governed kind is a move like any other — and one
    // no `--field` can satisfy, because the value comes from the config
    // rather than from the caller, so the placeholder path below would
    // demote it to an advisory and write it. Judged as the step the write
    // would commit, as at the `lifecycle` seam.
    if let Some(existing) = before
        .graph
        .nodes()
        .values()
        .find(|node| node.id == id && node.path == rel_path)
    {
        let entry = config.initial_status_for(spec.kind.as_str());
        if let Some(from) = probe.undeclared_move(
            config,
            &id,
            &rel_path,
            spec.kind.as_str(),
            existing.status.as_str(),
            entry,
        ) {
            return Err(Error::Transition {
                node_id: id.clone(),
                from,
                to: entry.to_string(),
                because: format!(
                    "[[statuses.flow]] of kind {:?} declares no such move",
                    spec.kind.as_str()
                ),
            });
        }
    }

    // 5.7 Immutability lock. A creation reaches the baseline two ways and
    // each is a different question, answered by whoever can answer it.
    //
    // The id it claims: whether writing this document leaves a record the
    // baseline froze in a state its own rules reject. That is what the rules
    // judge, so they are asked — over the composed document at the path it
    // will occupy.
    //
    // The path it lands on: whether a frozen record stands there at all. No
    // rule can answer it, because replacing a record with a *different* one is
    // a removal plus an addition to `check` and nothing consumes either. So
    // the baseline is asked directly. With nothing bound neither engages.
    let proposal = [(
        rel_path.clone(),
        crate::builder::scanner::Proposed::Content(content.clone()),
    )];
    // Asked by id, as `rename` asks it: a record travels under its id, so one
    // that merely moved has left its path free and refusing there would refuse
    // a creation `check` reads as nothing at all. The graph the baseline pairs
    // against is the *proposed* one — with the before-graph, a `--force`
    // overwrite that changes the document's id would find the record still
    // standing at the very path it is about to destroy.
    let proposed = crate::builder::build_documents_with_overlay(root, config, &proposal)?;
    let refusals = probe.refusals(root, config, &proposal, today)?;
    let target = crate::path_guard::forward_string(&rel_path);
    if let Some(refusal) = refusals.refusing(&rel_path) {
        return Err(refusal.error(format!("scaffold of {target:?}")));
    }
    if let Some(lock) = probe.frozen_record_lost(&rel_path, &proposed.graph, config) {
        return Err(crate::mutate::Refusal::replacing_frozen(
            format!("scaffold of {target:?}"),
            &lock,
        ));
    }

    // 6. Validate through the write plane's one proposal gate: the
    // composed document is overlaid onto the working tree and the
    // proposal answers for exactly the violations it introduces, so a
    // pre-existing project violation never blocks an unrelated scaffold.
    // Structural breakage (a duplicate id elsewhere on disk, a supersedes
    // cycle from a supplied relation) refuses here too: the overlay build
    // itself errors.
    let introduced = crate::mutate::introduced(
        root,
        config,
        &before.graph,
        &crate::mutate::Restated::default(),
        &[(
            rel_path.clone(),
            crate::builder::scanner::Proposed::Content(content.clone()),
        )],
        crate::mutate::ProposalDiff::OverWorkingTree,
        probe,
        today,
    )?;

    // Strategy 3 (the lifecycle write-seam precedent) when the caller
    // supplied real content or the write replaces a document: an introduced
    // Error-severity violation refuses the scaffold — every finding is
    // satisfiable via `--field` / a corrected body. Strategy 2 otherwise:
    // the same findings ride the envelope as the list of what to fill in.
    let replaces_document = before.graph.node_by_path(&rel_path).is_some();
    let refusal = if spec.body.is_some() || !spec.fields.is_empty() || replaces_document {
        introduced.refusal(format!("scaffold of {target:?}"))
    } else {
        // A new document's own findings are the list of fields to fill in.
        // Nothing else is: a
        // filename that duplicates somebody's number is a conflict *with*
        // them, not a to-do list, and no shape of input makes it one.
        introduced
            .owned_by_others(&id)
            .refusal(format!("scaffold of {target:?}"))
    };
    if let Some(refusal) = refusal {
        return Err(refusal);
    }

    // 6.1 Comparison candidates and findings that did not refuse.
    // The graph this decision was made against carries what the walk could
    // not read; a document written into a corpus that is missing part of
    // itself is a partial answer, and the caller has to be told. An empty
    // corpus is not evidence that this is a new project — it is equally a
    // corpus behind a boundary the walk did not cross, or one whose every
    // document failed to parse, and those are exactly the states the
    // advisories describe.
    let mut warnings = before.warnings.clone();
    if replaces {
        warnings.push(Warning::new(
            crate::warning::WarningCode::FileReplaced,
            format!(
                "{target} already exists, and --force replaces the whole file, body and \
                 frontmatter; to change part of it, edit the file"
            ),
        ));
    }
    let candidates = similar_candidates(&id, &proposed.graph, config)?;
    warnings.extend(introduced.advisories());
    warnings.extend(history_rebound(
        root,
        config,
        probe,
        &before.graph,
        &proposed.graph,
        &id,
    )?);

    // 7. Write atomically (or skip in dry-run).
    let written = if write {
        let staged = crate::path_guard::stage_in_root(root, &abs_path, &content)?;
        match revision {
            Some(revision) => staged.expect_revision(&revision)?,
            None => staged.expect_absent()?,
        }
        .commit()?;
        true
    } else {
        false
    };

    Ok((
        ScaffoldResult {
            id,
            path: rel_path,
            content,
            written,
            candidates,
        },
        warnings,
    ))
}

/// Refuse reserved and duplicate supplied-field keys before anything is
/// built or rendered. The reserved set is computed from code
/// ([`RESERVED_FIELD_KEYS`] ∪ the structural fields) so the error names
/// the exact enforced set — no doc has to restate (and risk drifting
/// from) the list.
fn validate_field_keys(fields: &[(String, String)]) -> Result<()> {
    let reserved: Vec<&str> = RESERVED_FIELD_KEYS
        .iter()
        .copied()
        .chain(crate::config::RESERVED_STRUCTURAL_FIELDS.iter().copied())
        .collect();
    let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for (key, _) in fields {
        if reserved.contains(&key.as_str()) {
            return Err(Error::InvalidArgument(format!(
                "field {key:?} is reserved (the reserved keys are {reserved:?}): each has a \
                 canonical source — a dedicated flag, config derivation (`status` via \
                 `statuses.initial`, change it through `lifecycle set`), or the structural \
                 filesystem path (`path`) — so it cannot be set via --field"
            )));
        }
        if !seen.insert(key.as_str()) {
            return Err(Error::InvalidArgument(format!(
                "field {key:?} is supplied more than once; frontmatter keys are unique"
            )));
        }
    }
    Ok(())
}

// ─── path inference ─────────────────────────────────────────────────

fn infer_path(kind: &Kind, title: &str, graph: &Graph, config: &Config) -> Result<PathBuf> {
    let template = config.scaffold.paths.get(kind.as_str()).ok_or_else(|| {
        Error::InvalidArgument(format!(
            "no scaffold.paths template for kind {:?}; supply --path or declare a creation path",
            kind.as_str()
        ))
    })?;
    let path = crate::path_guard::forward_str(template)
        .replace("{kind}", kind.as_str())
        .replace("{slug}", &crate::parser::identity::slugify(title));
    if !path.contains("{stem}") {
        return Ok(PathBuf::from(path));
    }
    let dir = Path::new(&path).parent().unwrap_or(Path::new(""));
    let extension = Path::new(&path)
        .extension()
        .and_then(|value| value.to_str())
        .ok_or_else(|| Error::Config("scaffold path must have a document extension".into()))?;
    let stem = next_filename_stem(dir, title, extension, graph, config)?;
    Ok(PathBuf::from(path.replace("{stem}", &stem)))
}

/// Build the filename stem. When a naming rule has `sequential = true`
/// and matches the generated document path,
/// use `NNNN-<slug>` with the next available number; otherwise plain
/// `<slug>`.
fn next_filename_stem(
    dir: &Path,
    title: &str,
    extension: &str,
    graph: &Graph,
    config: &Config,
) -> Result<String> {
    let slug = crate::parser::identity::slugify(title);

    for rule in &config.rules.naming {
        if !rule.sequential {
            continue;
        }
        let matcher = Glob::new(&rule.glob)
            .expect("validated by Config::load")
            .compile_matcher();

        let (maximum, width) = sequence_maximum(graph, &matcher, &rule.pattern);
        let next = maximum.checked_add(1);
        let number = match next {
            Some(number) => number,
            None => maximum,
        };
        let padded = format!("{:0>width$}", number, width = width);
        let stem = format!("{padded}-{slug}");
        if matcher.is_match(dir.join(format!("{stem}.{extension}"))) {
            if next.is_none() {
                return Err(Error::InvalidArgument(format!(
                    "sequence numbering is exhausted at {maximum}; supply --path or change the numbering rule"
                )));
            }
            return Ok(stem);
        }
    }

    Ok(slug)
}

/// Maximum declared sequence and digit width. At exhaustion, the caller uses
/// that terminal number only to test whether the rule selects the creation
/// path; an unrelated rule must not block creation, and no number is reused.
fn sequence_maximum(graph: &Graph, matcher: &globset::GlobMatcher, pattern: &str) -> (u64, usize) {
    let digits_re = crate::rules::naming::leading_digits_re();
    let pattern_re =
        Regex::new(pattern).expect("naming pattern is validated as a regex by Config::load");
    let mut max_seen: u64 = 0;
    let mut width: usize = 4; // sensible default for ADR-style numbering

    for (_, path) in graph.files() {
        let path_str = crate::path_guard::forward_string(path);
        if !matcher.is_match(&path_str) {
            continue;
        }
        // The numbering check rules read the sequence number through this
        // exact helper, so the number `scaffold` writes is the number `check`
        // validates — one definition of "what is the number".
        if let Some((n, w)) =
            crate::rules::naming::numbering_sequence(path, &pattern_re, &digits_re)
        {
            max_seen = max_seen.max(n);
            width = width.max(w);
        }
    }

    (max_seen, width)
}

// ─── frontmatter rendering ──────────────────────────────────────────

/// The frontmatter of a new document, without its fences: its identity, the
/// status its kind starts at, the supplied fields, and today's date as
/// `created` or `updated` where a schema rule asks the document for it.
fn render_frontmatter(id: &str, spec: &ScaffoldSpec, config: &Config, today: Date) -> String {
    let kind = spec.kind.as_str();
    let mut lines: Vec<String> = [
        ("id", id),
        ("title", &spec.title),
        ("kind", kind),
        ("status", config.initial_status_for(kind)),
    ]
    .into_iter()
    .map(|(field, value)| quoted(field, value))
    .chain(
        spec.fields
            .iter()
            .map(|(key, value)| format!("{key}: {value}")),
    )
    .collect();

    // Which conditional requirements apply is asked of the document those
    // lines make, as `check` will ask it. One that does not parse has no
    // answer, and the gate refuses it.
    let asked_for = |field: &str| {
        config
            .required_for(kind)
            .iter()
            .any(|required| required == field)
            || crate::parser::frontmatter::parse_frontmatter_with_relations(
                Path::new("scaffold"),
                &format!("---\n{}\n---\n", lines.join("\n")),
                &config.parser.frontmatter_relations,
            )
            .is_ok_and(|(node, _)| {
                config.cross_field_for(kind).iter().any(|rule| {
                    let when = parse_when(&rule.when).expect("validated by Config::load");
                    rule.require == field
                        && crate::rules::schema::predicate_matches_node(&when, &node)
                })
            })
    };
    let born: Vec<String> = ["created", "updated"]
        .into_iter()
        .filter(|field| !spec.fields.iter().any(|(key, _)| key == field) && asked_for(field))
        .map(|field| format!("{field}: {today}"))
        .collect();
    lines.extend(born);
    lines.join("\n")
}

/// The frontmatter of a document that has none, without its fences: what its
/// path and its text say. What only its author knows, its status and its dates
/// among them, is left out.
pub fn frontmatter_of_bare(path: &Path, body: &str, id: &str, config: &Config) -> String {
    let title = crate::parser::frontmatter::first_h1(body);
    let kind = crate::parser::identity::declared_kind(path, &config.identity);
    [
        Some(quoted("id", id)),
        title.map(|title| quoted("title", &title)),
        kind.map(|kind| quoted("kind", kind.as_str())),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n")
}

fn quoted(field: &str, value: &str) -> String {
    format!("{field}: {}", crate::yaml_text::quote(value))
}

fn render_document(
    id: &str,
    spec: &ScaffoldSpec,
    path: &Path,
    config: &Config,
    today: Date,
) -> String {
    let frontmatter = render_frontmatter(id, spec, config, today);

    if let Some(body) = &spec.body {
        // The supplied bytes ARE the body — composed verbatim after the
        // close fence, canonicalized (BOM strip, CRLF → LF) exactly as
        // every parser entry would, so the validated bytes and the
        // written bytes are identical.
        let composed = format!("---\n{frontmatter}\n---\n{body}");
        return crate::parser::frontmatter::canonicalize(&composed).into_owned();
    }

    let stem_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Document");
    // The body heading is plain markdown — control characters would
    // break the H1 line (a newline splits the heading into unrelated
    // prose). Collapse every control character to a space so the
    // visible title in the rendered markdown matches the frontmatter.
    let body_heading = if spec.title.is_empty() {
        stem_title.to_string()
    } else {
        spec.title
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
    };

    format!("---\n{frontmatter}\n---\n\n# {body_heading}\n")
}

// ─── collision detection ────────────────────────────────────────────

/// Reject the scaffold if `id` already belongs to another document in
/// the live before-graph. The graph is built from the working tree at
/// call time, so there is no stale-snapshot window; a collision the
/// graph cannot see (the other file fails to parse and has no node)
/// surfaces as `DUPLICATE_ID` on the build that follows fixing that
/// file.
fn detect_id_collision(id: &str, rel_path: &Path, graph: &Graph) -> Result<()> {
    if let Some(existing) = graph.nodes().get(id) {
        // If the graph already indexes this id at the scaffold target
        // itself, it is not a collision — the caller's `--force` flag
        // decides whether to overwrite. The later `abs_path.exists()`
        // check gates that.
        if existing.path != rel_path {
            return Err(Error::DuplicateId {
                id: id.to_string(),
                first: existing.path.clone(),
                second: rel_path.to_path_buf(),
            });
        }
    }
    Ok(())
}

// ─── advisories ─────────────────────────────────────────────────────

/// The references the new document `id` takes over from documents the
/// project removed: each unresolved before the write with `history:
/// recorded`, and resolved to `id` after it. The write leaves a valid graph
/// in which no rule has anything to say about them, so this is where the
/// rebinding is reported.
fn history_rebound(
    root: &Path,
    config: &Config,
    probe: &crate::mutate::BaselineProbe,
    before: &Graph,
    after: &Graph,
    id: &str,
) -> Result<Vec<Warning>> {
    let history = probe.history(root, config)?;
    if history.recorded().is_none() {
        return Ok(Vec::new());
    }
    let taken: std::collections::HashSet<&crate::model::edge::Reference> = after
        .incoming_edges(id)
        .into_iter()
        .flat_map(|edge| &edge.references)
        .collect();
    let unresolved = crate::query::issues::find_unresolved_edges(
        before,
        config,
        crate::builder::scanner::ProjectFiles::working_tree(root),
        history,
        None,
        None,
    );
    Ok(unresolved
        .iter()
        .filter_map(|edge| match &edge.history {
            Some(crate::model::TargetRecord::Recorded { id: recorded }) => edge
                .sources
                .iter()
                .any(|source| taken.contains(&source.reference))
                .then_some((edge, recorded)),
            _ => None,
        })
        .map(|(edge, recorded)| {
            Warning::new(
                crate::warning::WarningCode::HistoryRebound,
                format!(
                    "{} {}: reference \"{}\" named {recorded:?}, which history records and the \
                     project no longer holds, and now names the new document {id:?}; if they \
                     are different documents, give this one an id and a path history does not \
                     record",
                    edge.source_path, edge.location, edge.raw_target
                ),
            )
        })
        .collect())
}

fn similar_candidates(
    id: &str,
    graph: &Graph,
    config: &Config,
) -> Result<crate::Listing<crate::SimilarityEntry>> {
    let target = crate::SimilarityTarget::Node(id);
    let filter = crate::SimilarityFilter::default();
    let ranked = crate::compute_similarity(graph, config, &target, &filter)?;
    Ok(crate::Listing::capped(
        ranked.entries,
        Some(config.similarity.default_limit),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        IdRule, IdentityConfig, KindRule, KindsConfig, NamingRuleConfig, RulesConfig,
    };
    use crate::model::Kind;
    use crate::mutate::{BaselineBinding, BaselineProbe};

    fn adr_config() -> Config {
        Config {
            kinds: KindsConfig {
                allowed: vec!["adr".into(), "guide".into()],
            },
            scaffold: crate::config::ScaffoldConfig {
                paths: [("adr".into(), "docs/decisions/{stem}.md".into())].into(),
            },
            identity: IdentityConfig {
                kind_rules: vec![KindRule {
                    glob: "docs/decisions/**".into(),
                    kind: "adr".into(),
                    may_be_empty: false,
                }],
                id_rules: vec![IdRule {
                    kind: "adr".into(),
                    glob: None,
                    template: "adr-{stem}".into(),
                    may_be_empty: false,
                }],
            },
            rules: RulesConfig {
                naming: vec![NamingRuleConfig {
                    glob: "docs/decisions/**".into(),
                    may_be_empty: false,
                    pattern: r"^\d{4}-[a-z0-9-]+\.md$".into(),
                    sequential: true,
                    unique: true,
                }],
                ..Default::default()
            },
            ..Config::default()
        }
    }

    fn spec(kind: &str, title: &str, id: Option<&str>, path: Option<&str>) -> ScaffoldSpec {
        ScaffoldSpec {
            kind: Kind::new(kind),
            title: title.into(),
            id: id.map(String::from),
            path: path.map(PathBuf::from),
            body: None,
            fields: vec![],
        }
    }

    fn inert_probe(root: &Path, config: &Config) -> BaselineProbe {
        BaselineBinding::resolve(root, config)
            .expect("a readable baseline")
            .snapshot(
                |_, _| unreachable!("the fixture binds no baseline"),
                || Ok(None),
            )
            .expect("a binding with nothing bound needs no snapshot")
    }

    #[test]
    fn infers_sequential_filename_from_empty_project() {
        let scratch = tempfile::tempdir().expect("scratch root");
        let config = adr_config();
        let probe = inert_probe(scratch.path(), &config);
        let (result, _) = scaffold(
            scratch.path(),
            spec("adr", "Retry policy", None, None),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(
            crate::path_guard::forward_string(&result.path),
            "docs/decisions/0001-retry-policy.md"
        );
        assert_eq!(result.id, "adr-0001-retry-policy");
        assert!(!result.written);
    }

    #[test]
    fn creation_paths_are_independent_of_classification_globs() {
        let scratch = tempfile::tempdir().unwrap();
        let mut config = adr_config();
        config.identity.kind_rules[0].glob = "specs/*/spec.md".into();
        config.scaffold.paths.clear();
        let probe = inert_probe(scratch.path(), &config);
        assert!(
            scaffold(
                scratch.path(),
                spec("adr", "New record", None, None),
                &config,
                &probe,
                false,
                false,
                crate::test_today()
            )
            .is_err()
        );

        config
            .scaffold
            .paths
            .insert("adr".into(), "specs/{slug}/spec.md".into());
        let (record, _) = scaffold(
            scratch.path(),
            spec("adr", "New record", None, None),
            &config,
            &probe,
            true,
            false,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(record.path, Path::new("specs/new-record/spec.md"));
        let rebuilt = crate::builder::build_with_overlay(scratch.path(), &config, &[]).unwrap();
        assert_eq!(rebuilt.graph.node(&record.id).unwrap().path, record.path);
    }

    #[test]
    fn numbering_matches_the_created_path_across_directory_wildcards() {
        let scratch = tempfile::tempdir().unwrap();
        let mut config = adr_config();
        config
            .scaffold
            .paths
            .insert("adr".into(), "docs/payments/decisions/{stem}.md".into());
        config.rules.naming[0].glob = "docs/*/decisions/[0-9]*.md".into();
        let probe = inert_probe(scratch.path(), &config);
        let (record, _) = scaffold(
            scratch.path(),
            spec("adr", "New record", None, None),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(
            record.path,
            Path::new("docs/payments/decisions/0001-new-record.md")
        );
    }

    #[test]
    fn exhausted_numbering_blocks_only_a_path_the_rule_selects() {
        let scratch = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(scratch.path().join("docs/decisions")).unwrap();
        std::fs::write(
            scratch
                .path()
                .join(format!("docs/decisions/{}-old.md", u64::MAX)),
            "---\nid: old\nkind: adr\n---\n# Old\n",
        )
        .unwrap();
        let mut config = adr_config();
        config.rules.naming[0].pattern = r"^\d+-[a-z0-9-]+\.md$".into();
        let graph = crate::builder::build_with_overlay(scratch.path(), &config, &[])
            .unwrap()
            .graph;
        assert!(
            next_filename_stem(Path::new("docs/decisions"), "New", "md", &graph, &config).is_err()
        );
        assert_eq!(
            next_filename_stem(Path::new("docs/unrelated"), "New", "md", &graph, &config).unwrap(),
            "new"
        );
    }

    #[test]
    fn increments_sequence_from_existing_documents() {
        // The before-graph is built live from the working tree, so a
        // real on-disk ADR drives the next sequence number — no prior
        // `nodex build` involved.
        let scratch = tempfile::tempdir().expect("scratch root");
        let dir = scratch.path().join("docs/decisions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("0003-auth.md"),
            "---\nid: adr-0003-auth\ntitle: Auth\nkind: adr\nstatus: active\n---\n# Auth\n",
        )
        .unwrap();
        let config = adr_config();
        let probe = inert_probe(scratch.path(), &config);
        let (result, _) = scaffold(
            scratch.path(),
            spec("adr", "Cache eviction", None, None),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(
            crate::path_guard::forward_string(&result.path),
            "docs/decisions/0004-cache-eviction.md"
        );
    }

    #[test]
    fn rejects_unknown_kind() {
        let scratch = tempfile::tempdir().expect("scratch root");
        let config = adr_config();
        let probe = inert_probe(scratch.path(), &config);
        let err = scaffold(
            scratch.path(),
            spec("wat", "x", None, None),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)));
    }

    #[test]
    fn explicit_path_bypasses_kind_rule() {
        let config = Config {
            kinds: KindsConfig {
                allowed: vec!["note".into()],
            },
            ..Config::default()
        };
        let scratch = tempfile::tempdir().expect("scratch root");
        let probe = inert_probe(scratch.path(), &config);
        let (result, _) = scaffold(
            scratch.path(),
            spec("note", "Hello", Some("note-hello"), Some("misc/hello.md")),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(result.path.to_string_lossy(), "misc/hello.md");
        assert_eq!(result.id, "note-hello");
    }

    #[test]
    fn detects_id_collision_against_a_live_on_disk_document() {
        let scratch = tempfile::tempdir().expect("scratch root");
        std::fs::create_dir_all(scratch.path().join("docs")).unwrap();
        std::fs::write(
            scratch.path().join("docs/taken.md"),
            "---\nid: note-hello\ntitle: Taken\n---\n# Taken\n",
        )
        .unwrap();
        let config = Config {
            kinds: KindsConfig {
                allowed: vec!["note".into(), "generic".into()],
            },
            ..Config::default()
        };
        let probe = inert_probe(scratch.path(), &config);
        let err = scaffold(
            scratch.path(),
            spec("note", "Hello", Some("note-hello"), Some("misc/hello.md")),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap_err();
        assert!(matches!(err, Error::DuplicateId { .. }));
    }

    /// Where a `history` policy row reads history, the references a new
    /// document takes over from a removed one are reported, a path link by
    /// the path and a relation by the id; none are where the new document
    /// takes neither, or where no row reads history.
    #[test]
    fn reports_the_references_a_new_document_takes_from_a_removed_one() {
        use crate::git::fixture::{commit_on, history_repo};
        let repo = history_repo();
        let root = repo.path();
        let day = |n| jiff::civil::date(2026, 1, n);
        commit_on(
            root,
            day(1),
            9,
            &[
                ("docs/ship-it.md", "---\ntitle: Ship it\n---\n"),
                (
                    "docs/guide.md",
                    "---\ntitle: Guide\nrelated: [generic-docs-ship-it]\n---\n[plan](ship-it.md)\n",
                ),
            ],
        );
        std::fs::remove_file(root.join("docs/ship-it.md")).unwrap();
        commit_on(root, day(2), 9, &[]);

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];
        let unread = config.clone();
        config.detection.unresolved_policy = vec![crate::config::UnresolvedPolicyRuleConfig {
            name: "departed".into(),
            cause: crate::model::UnresolvedCause::Missing,
            relations: Vec::new(),
            glob: None,
            source_kinds: Vec::new(),
            source_statuses: Vec::new(),
            history: Some(crate::model::TargetHistory::Recorded),
            rename: Default::default(),
            severity: crate::config::UnresolvedSeverity::Info,
        }];
        let rebound = |config: &Config, id: Option<&str>, path: &str| {
            let (_, warnings) = scaffold(
                root,
                spec("generic", "Ship it", id, Some(path)),
                config,
                &inert_probe(root, config),
                false,
                false,
                crate::test_today(),
            )
            .expect("a scaffold the gate admits");
            warnings
                .iter()
                .filter(|warning| warning.code == crate::warning::WarningCode::HistoryRebound)
                .count()
        };

        assert_eq!(rebound(&config, None, "docs/ship-it.md"), 2);
        assert_eq!(
            rebound(&config, Some("generic-docs-new"), "docs/ship-it.md"),
            1
        );
        assert_eq!(
            rebound(&config, Some("generic-docs-ship-it"), "docs/new.md"),
            1
        );
        assert_eq!(rebound(&config, Some("generic-docs-new"), "docs/new.md"), 0);
        assert_eq!(rebound(&unread, None, "docs/ship-it.md"), 0);
    }

    #[test]
    fn reserved_and_duplicate_field_keys_refused() {
        let scratch = tempfile::tempdir().expect("scratch root");
        let config = Config {
            kinds: KindsConfig {
                allowed: vec!["note".into()],
            },
            ..Config::default()
        };
        let probe = inert_probe(scratch.path(), &config);
        for reserved in ["id", "title", "kind", "status", "path"] {
            let mut s = spec("note", "Hello", Some("note-hello"), Some("misc/hello.md"));
            s.fields = vec![(reserved.to_string(), "x".to_string())];
            let err = scaffold(
                scratch.path(),
                s,
                &config,
                &probe,
                false,
                false,
                crate::test_today(),
            )
            .unwrap_err();
            match err {
                Error::InvalidArgument(msg) => assert!(msg.contains("reserved"), "{msg}"),
                other => panic!("expected InvalidArgument error, got {other:?}"),
            }
        }
        let mut s = spec("note", "Hello", Some("note-hello"), Some("misc/hello.md"));
        s.fields = vec![
            ("owner".to_string(), "\"a\"".to_string()),
            ("owner".to_string(), "\"b\"".to_string()),
        ];
        let err = scaffold(
            scratch.path(),
            s,
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap_err();
        match err {
            Error::InvalidArgument(msg) => assert!(msg.contains("more than once"), "{msg}"),
            other => panic!("expected InvalidArgument error, got {other:?}"),
        }
    }

    #[test]
    fn supplied_field_preempts_its_required_default() {
        // A supplied `owner` enters `seen` before the defaults pass, so
        // the rendered frontmatter carries the caller's value exactly
        // once — never a second placeholder line.
        let scratch = tempfile::tempdir().expect("scratch root");
        let mut config = Config {
            kinds: KindsConfig {
                allowed: vec!["note".into()],
            },
            ..Config::default()
        };
        config.schema.required = vec!["owner".into()];
        let probe = inert_probe(scratch.path(), &config);
        let mut s = spec("note", "Hello", Some("note-hello"), Some("misc/hello.md"));
        s.fields = vec![("owner".to_string(), "\"platform\"".to_string())];
        let (result, _) = scaffold(
            scratch.path(),
            s,
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap();
        assert_eq!(
            result.content.matches("owner:").count(),
            1,
            "exactly one owner line:\n{}",
            result.content
        );
        assert!(result.content.contains("owner: \"platform\""));
    }

    #[test]
    fn scaffold_rejects_non_md_extension() {
        let config = Config {
            kinds: KindsConfig {
                allowed: vec!["note".into()],
            },
            ..Config::default()
        };
        let scratch = tempfile::tempdir().expect("scratch root");
        let probe = inert_probe(scratch.path(), &config);
        let err = scaffold(
            scratch.path(),
            spec("note", "x", Some("note-x"), Some("misc/hello.txt")),
            &config,
            &probe,
            false,
            false,
            crate::test_today(),
        )
        .unwrap_err();
        match err {
            Error::InvalidArgument(msg) => assert!(msg.contains(".md"), "{msg}"),
            other => panic!("expected InvalidArgument error, got {other:?}"),
        }
    }
}
