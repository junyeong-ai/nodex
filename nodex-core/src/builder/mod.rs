use schemars::JsonSchema;

pub mod cache;
pub(crate) mod file_probe;
pub mod resolver;
pub mod scanner;
pub mod validator;

use globset::Glob;
use indexmap::IndexMap;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::model::{
    Annotation, BodyLineMatch, Graph, GraphMeta, Node, ParseFailure, RawAnnotation,
    RawBodyLineMatch, RawEdge,
};
use crate::parser::{self, ParsedDocument};
use crate::warning::{Warning, WarningCode};
use scanner::Proposed;

use cache::BuildCache;
use resolver::{Bindings, resolve_edges};
use validator::validate_supersedes_dag;

/// Build result.
///
/// Intermediate aggregate the builder hands back to in-process
/// callers (the CLI, tests). Holds the built `Graph`, the
/// counter snapshot, and any non-fatal advisories (scope coverage
/// gaps, cache load/save problems). A document the build saw but could
/// not turn into a node — unreadable, non-UTF-8, or unparseable — is
/// typed graph data (`Graph::parse_failures`), never a warning string.
/// Not a CLI envelope — the CLI layer projects the counters + timing
/// into [`crate::command_result::BuildResult`] before serialising.
///
/// `warnings` lives on the outcome, not on `stats` — the JSON envelope
/// contract puts warnings at the envelope level, never inside the data
/// payload, and the same separation here keeps any future serializer
/// of `BuildStats` from accidentally re-nesting them (the trap that
/// `ScaffoldResult` had to be split out of).
#[derive(Clone)]
pub struct BuildOutcome {
    pub graph: Graph,
    pub stats: BuildStats,
    pub warnings: Vec<Warning>,
    /// Project-root-relative paths a `conditional_exclude` rule dropped
    /// from scope, so the exclusion is reported rather than silent.
    pub conditionally_excluded: Vec<String>,
    /// Project-root-relative paths a `conditional_exclude` rule spared because
    /// the same rule read them as one of its terminal parents. The half
    /// `conditionally_excluded` cannot carry: a directory where one record's
    /// sub-artifact stays while its live neighbours' leave is the shape a
    /// `parent_glob` reaching the derivatives produces, and what stayed is the
    /// surprising half. Reported for the same reason the drops are.
    pub conditionally_kept: Vec<String>,
    /// Project-root-relative paths the walk reached and could not read as a
    /// file or descend as a directory — a symlink with no target, or a socket
    /// / FIFO / device node. Whether such an entry would have been a document
    /// is unknowable, so this is every one the walk did not keep away from
    /// rather than only those matching the document globs: the build yielded
    /// nothing there, so no rule judged anything, and a consumer comparing
    /// this build against another must be able to see it.
    pub dangling_paths: Vec<String>,
    /// Project-root-relative paths a confined (ref) scan dropped because they
    /// resolve outside the checkout. Always empty for a working-tree build,
    /// which follows a symlink wherever it leads by design.
    pub escaping_paths: Vec<String>,
    /// Project-root-relative directory symlinks the walk did not descend,
    /// because `scope.follow_symlinks` is off. Nothing below them is graphed,
    /// so the boundary is stated rather than left to be discovered.
    pub unfollowed_paths: Vec<String>,
    /// Names the scan holds a document under but does not use, each paired
    /// with the one it does. Only `scope.follow_symlinks` produces these, and
    /// nothing is lost — the document is graphed under the name in use — but a
    /// path the operator can read that the graph does not carry needs an
    /// explanation.
    pub aliased_paths: Vec<AliasedPath>,
    /// Each id more than one document claims, in a [`RefRead::PriorOf`]
    /// build, and which of them the graph holds as that id's record. Always
    /// empty for every other build, which refuses such an id instead.
    pub duplicate_ids: Vec<DuplicateId>,
}

/// An id several documents of one tree claim: the documents claiming it, in
/// path order, and the one graphed as its record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateId {
    pub id: String,
    pub paths: Vec<String>,
    /// The claimant graphed under the id: the one at the path where the judged
    /// project holds the id, else the one whose bytes it holds there (a move
    /// that changed nothing else, the path-lesser where several match), or
    /// the path-lesser one where it holds the id nowhere. `None` where it
    /// holds the id elsewhere with other bytes, because then no claimant is
    /// known to be the record it continues. Every other claimant has no node,
    /// and its path binds to the id, so a reference to it reads as reaching
    /// the record, as it did in the tree.
    pub graphed: Option<String>,
}

impl std::fmt::Display for DuplicateId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (last, rest) = self
            .paths
            .split_last()
            .expect("a duplicate id is claimed by more than one path");
        write!(
            f,
            "duplicate node id {:?} at {} and {last}",
            self.id,
            rest.join(", ")
        )
    }
}

/// What a ref build reads its tree as, which decides what becomes of an id
/// more than one of the tree's documents claims, and whether the build judges
/// the config against the tree.
///
/// A prior read states its reach — a scan that read nothing, a link it did not
/// descend — and nothing more. Whether a declaration selects anything and
/// whether a document is classified (`scope_coverage`) judge the config
/// against the project it governs, which is the judged one: asked of a prior,
/// the answer repeats the judged build's where the trees agree, names a
/// document the project no longer holds where they do not, and tells the
/// operator to remove a declaration the judged project still uses.
#[derive(Clone, Copy)]
pub enum RefRead<'a> {
    /// A project in its own right, read as a working-tree build reads one:
    /// the staged index, the `diff` / `impact` after side whose config is the
    /// lens, each commit history steps through. A duplicate id refuses the
    /// build (`DUPLICATE_ID`): a step reads every record where its commit
    /// held it, and the other two are what the operator is to correct.
    Project,
    /// The prior state of a judged project not yet built — a write seam's
    /// baseline, which builds the working tree only when it must. A duplicate
    /// id refuses the build as under [`RefRead::Project`], since there is no
    /// record of the judged project's to pair a claimant with; the caller that
    /// meets one builds the judged project and reads again with
    /// [`RefRead::PriorOf`].
    Prior,
    /// The prior state of the judged project, read under its config rather
    /// than the tree's own: a baseline, the ref `--introduced` subtracts, the
    /// `diff` / `impact` before side. A duplicate id there is a fact about a
    /// commit no present change can correct, so it is read against the
    /// judged project instead of refused: [`DuplicateId::graphed`] names the
    /// claimant graphed as its record.
    PriorOf(&'a Graph),
}

/// One name the scan holds a document under but does not use, and the one it
/// uses instead.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct AliasedPath {
    /// The name the graph does not carry.
    pub path: String,
    /// The name it carries the same document under.
    pub named: String,
}

/// One cache hit, materialised into the per-doc tuple the build loop
/// passes around. Named so the type appears in error messages and
/// keeps clippy happy without a leading positional `Vec<(...)>` blob.
type CachedEntry = (
    Node,
    Vec<RawEdge>,
    Vec<RawAnnotation>,
    Vec<RawBodyLineMatch>,
);

#[derive(Debug, Clone, serde::Serialize, JsonSchema)]
pub struct BuildStats {
    pub nodes: usize,
    pub edges: usize,
    pub annotations: usize,
    pub body_line_matches: usize,
    pub cached: usize,
    pub parsed: usize,
}

/// How a build run interacts with the cache and the on-disk content.
/// The mode couples the two decisions that must never drift apart: only
/// a working-tree build may persist the refreshed cache, and only a
/// read-only build may substitute proposed bytes — so "proposed bytes
/// leak into `cache.json`" is unrepresentable rather than merely
/// avoided by caller discipline.
enum BuildMode<'a> {
    /// Graph the working tree as-is and persist the refreshed cache.
    WorkingTree { full_rebuild: bool },
    /// Read-only: graph the working tree with each `(rel_path, content)`
    /// substituted for that file's bytes (or injected, for an in-scope
    /// path not yet on disk). Never persists the cache. An empty overlay
    /// is the read-only working-tree build.
    Overlay(&'a [(PathBuf, Proposed)]),
    /// Read-only: graph a materialised git ref, whose checkout root bounds
    /// what the ref recorded. The cache stays invocation-local and the scan
    /// keeps to the checkout, because a path
    /// resolving outside it is not something the ref recorded. The checkout is
    /// the boundary rather than the project root: a project inside a larger
    /// repository may link to a tracked sibling outside itself, and the ref
    /// records that sibling.
    Ref {
        checkout: &'a Path,
        read: RefRead<'a>,
    },
}

/// Invocation-local reuse keyed by actual file bytes, paths, configuration
/// and scan disclosures. Read-only builds never persist their cache.
#[derive(Default)]
pub struct BuildSession {
    cache: BuildCache,
    prepared: Arc<OnceLock<parser::PreparedPatterns>>,
    previous: Option<(String, BuildOutcome)>,
    cache_warning: Option<String>,
    overlay_root: Option<PathBuf>,
}

impl BuildSession {
    pub fn build_with_overlay(
        &mut self,
        root: &Path,
        config: &Config,
        overlay: &[(PathBuf, Proposed)],
    ) -> Result<BuildOutcome> {
        build_inner(root, config, BuildMode::Overlay(overlay), Some(self))
    }

    pub fn build_of_ref(
        &mut self,
        root: &Path,
        checkout: &Path,
        config: &Config,
        read: RefRead<'_>,
    ) -> Result<BuildOutcome> {
        build_inner(root, config, BuildMode::Ref { checkout, read }, Some(self))
    }
}

/// Build the full document graph from the working tree.
pub fn build(root: &Path, config: &Config, full_rebuild: bool) -> Result<BuildOutcome> {
    build_inner(root, config, BuildMode::WorkingTree { full_rebuild }, None)
}

/// Graph what a materialised git ref recorded under `root` — and nothing
/// else. Used wherever a ref is checked out and read (a baseline, both sides
/// of `diff` and `impact`, each commit the step rules judge), so those reads
/// cannot silently include content the ref does not carry. See [`scanner::scan_ref`] for what confinement buys.
///
/// `read` says whether the tree is the project judged or a prior state of it,
/// which decides what a duplicate id does: [`RefRead`].
pub fn build_of_ref(
    root: &Path,
    checkout: &Path,
    config: &Config,
    read: RefRead<'_>,
) -> Result<BuildOutcome> {
    BuildSession::default().build_of_ref(root, checkout, config, read)
}

/// Hash of the graph-shaping config surface, recorded as
/// [`GraphMeta::config_hash`] on every built snapshot: SHA-256 over the
/// binary version, the two compiler-enforced projections that determine
/// graph content — [`parser::ParseConfig`] (parse surface) and
/// [`scanner::ScanConfig`] (membership surface) — and the `kinds` filters
/// applied where annotations and body-line matches are materialised. A filter
/// applied there is added here by hand: left out, a snapshot built under the
/// old one reads as current. Config that only
/// steers validation or query ranking never perturbs it, so retuning
/// `similarity` / `detection` / `schema` can never flag a
/// snapshot stale. The version salt mirrors the cache policy: a binary
/// upgrade marks existing snapshots for one rebuild.
pub fn graph_config_hash(config: &Config) -> String {
    #[derive(serde::Serialize)]
    struct Keyed<'a> {
        nodex: &'static str,
        parse: parser::ParseConfig<'a>,
        scan: scanner::ScanConfig<'a>,
        annotation_kinds: Vec<(&'a str, &'a [String])>,
        body_line_kinds: Vec<(&'a str, &'a [String])>,
    }
    let canonical = serde_json::to_string(&Keyed {
        nodex: env!("CARGO_PKG_VERSION"),
        parse: parser::ParseConfig::new(config),
        scan: scanner::ScanConfig::new(config),
        annotation_kinds: config
            .annotations
            .iter()
            .map(|a| (a.name.as_str(), a.kinds.as_slice()))
            .collect(),
        body_line_kinds: config
            .rules
            .body_line
            .iter()
            .map(|b| (b.name.as_str(), b.kinds.as_slice()))
            .collect(),
    })
    .expect("config projections are serialisable");
    crate::hash::sha256_hex(&canonical)
}

/// Build the graph as if `overlay` were the on-disk content: each
/// `(rel_path, content)` replaces that file's bytes, or injects an
/// in-scope path not yet on disk. Out-of-scope overlay paths are
/// ignored — a path the project never graphs has no identity to check.
///
/// The build is read-only: it never persists the cache, so validating
/// an unwritten proposal cannot mutate `cache.json` or leak the proposed
/// bytes into a later build. An empty overlay yields the working-tree
/// graph, read-only. This is the substrate behind
/// `check --content <path>=-`: an agent's edit (or a batch of them) is graphed and validated
/// through the one build / resolve / rule pipeline *before* it reaches
/// disk, so no consumer has to reimplement nodex's parser to gate a
/// write.
pub fn build_with_overlay(
    root: &Path,
    config: &Config,
    overlay: &[(PathBuf, Proposed)],
) -> Result<BuildOutcome> {
    build_inner(root, config, BuildMode::Overlay(overlay), None)
}

fn build_inner(
    root: &Path,
    config: &Config,
    mode: BuildMode<'_>,
    session: Option<&mut BuildSession>,
) -> Result<BuildOutcome> {
    let full_rebuild = matches!(mode, BuildMode::WorkingTree { full_rebuild: true });
    let overlay: &[(PathBuf, Proposed)] = match mode {
        BuildMode::Overlay(overlay) => overlay,
        BuildMode::WorkingTree { .. } | BuildMode::Ref { .. } => &[],
    };
    let persist_cache = matches!(mode, BuildMode::WorkingTree { .. });
    let prior_of = match mode {
        BuildMode::Ref {
            read: RefRead::PriorOf(judged),
            ..
        } => Some(judged),
        _ => None,
    };
    let prior = matches!(
        mode,
        BuildMode::Ref {
            read: RefRead::Prior | RefRead::PriorOf(_),
            ..
        }
    );

    // 1. Scan scope. The scan is the single scope authority: overlay
    // paths participate exactly as if their proposed bytes were on
    // disk (membership, conditional excludes), so an overlay graph and
    // the real post-write build can never disagree about scope.
    let scan = match mode {
        BuildMode::Ref { checkout, .. } => scanner::scan_ref(root, checkout, config)?,
        _ => scanner::scan_scope_with_overlay(root, config, overlay)?,
    };
    let empty_scan = scanner::coverage_warning(&scan, "graph");
    let selected: Vec<PathBuf> = scan.selected().map(Path::to_path_buf).collect();
    let scanner::ScopeScan {
        paths,
        conditionally_excluded,
        conditionally_kept,
        dangling,
        unfollowed,
        unfollowed_in_scope,
        escaping,
        aliases,
        excludes_applied,
    } = scan;

    // 2. Load cache (unless full rebuild). Invalidates if config
    // changed OR if the nodex binary itself was upgraded — the cache
    // holds serialised `Node` / `RawEdge` values, so a struct-shape
    // change in a new version would otherwise let an old cache silently
    // produce stale nodes on the next build. Mixing
    // `CARGO_PKG_VERSION` into the hashed input makes every upgrade a
    // one-time full rebuild, which is cheap and correct.
    //
    // The cache key is derived from the parse-affecting config surface
    // (`ParseConfig`) plus the binary version — see `ParseConfig::cache_key`.
    // Whitespace/comment edits never perturb it; semantic changes
    // (id_rules reordering, a new annotation pattern) always do.
    let cache_path = root.join(&config.output.dir).join("cache.json");
    let mut parse_config = parser::ParseConfig::new(config);
    let config_hash = parse_config.cache_key();
    let mut local_cache;
    let (cache, cache_warning, previous) = if let Some(session) = session {
        let overlay_root = matches!(mode, BuildMode::Overlay(_)).then(|| root.to_path_buf());
        if session.cache.config_hash != config_hash || session.overlay_root != overlay_root {
            *session = BuildSession::default();
            session.overlay_root = overlay_root;
            if matches!(mode, BuildMode::Overlay(_)) {
                (session.cache, session.cache_warning) =
                    BuildCache::load(&cache_path, &config_hash);
            }
        }
        let previous = if matches!(mode, BuildMode::Ref { .. }) {
            session.cache.remember_revisions();
            Some(&mut session.previous)
        } else {
            None
        };
        parse_config.prepared = Arc::clone(&session.prepared);
        (&mut session.cache, session.cache_warning.clone(), previous)
    } else {
        let (loaded, warning) = if full_rebuild {
            (BuildCache::default(), None)
        } else {
            BuildCache::load(&cache_path, &config_hash)
        };
        local_cache = loaded;
        (&mut local_cache, warning, None)
    };
    cache.config_hash = config_hash;

    // 3. Read file contents (parallel). Proposed bytes substitute the
    // disk read for overlaid paths — the scan already admitted them, so
    // this is the single seam where bytes enter the pipeline. A file
    // the seam cannot deliver as text — unreadable, or not valid UTF-8
    // — is exactly as unbuildable as one whose YAML fails: it becomes a
    // typed [`ParseFailure`] (an Error-severity `parse_failure`
    // violation, a `target_unparsed` resolution cause, and a
    // covered-but-unbuildable path for `status`), never a warning a
    // gate ignores. Raw bytes are read first so the failure record can
    // carry the real content digest; a hard I/O failure (no bytes to
    // hash) records the empty string as its sentinel — no sha256
    // renders empty, so the status content probe can never confirm
    // `current` for a file the build could not read (in particular, a
    // later readable-and-empty file does not collide with it).
    //
    // Resolved by document, so the bytes this pass reads for a path are the
    // bytes the scope pass judged it by, including when the proposal names
    // an entry through a spelling whose subtree the walk excluded.
    let overlay_by_entry = scanner::overlay_by_entry(root, overlay, config.scope.follow_symlinks);
    let read_results: Vec<(
        std::path::PathBuf,
        std::result::Result<String, ParseFailure>,
    )> = paths
        .par_iter()
        .map(|rel_path| {
            if let Some(proposed) = scanner::proposed_document_content(
                root,
                overlay,
                overlay_by_entry.as_ref(),
                rel_path,
            ) {
                return (rel_path.clone(), Ok(proposed.to_string()));
            }
            let abs_path = root.join(rel_path);
            // ParseFailure is a serialized graph record: its message
            // names the document by its graph identity (forward-slash,
            // like the `path` field and `Node.path`'s serialized form),
            // never by the platform-native spelling.
            let graph_path = crate::path_guard::forward_string(rel_path);
            let record_path = std::path::PathBuf::from(&graph_path);
            let result = match std::fs::read(&abs_path) {
                Ok(bytes) => String::from_utf8(bytes).map_err(|e| {
                    let message = crate::error::chain(&Error::Io {
                        path: record_path.clone(),
                        source: std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            e.utf8_error(),
                        ),
                    });
                    ParseFailure {
                        path: graph_path.clone(),
                        message,
                        content_hash: crate::hash::sha256_hex(e.as_bytes()),
                    }
                }),
                Err(source) => Err(ParseFailure {
                    path: graph_path.clone(),
                    message: crate::error::chain(&Error::Io {
                        path: record_path.clone(),
                        source,
                    }),
                    content_hash: String::new(),
                }),
            };
            (rel_path.clone(), result)
        })
        .collect();

    let mut parse_failures: Vec<ParseFailure> = Vec::new();
    let mut file_contents: Vec<(std::path::PathBuf, String)> = Vec::new();
    for (rel_path, result) in read_results {
        match result {
            Ok(content) => file_contents.push((rel_path, content)),
            Err(failure) => parse_failures.push(failure),
        }
    }
    let file_contents: Vec<_> = file_contents
        .into_par_iter()
        .map(|(path, content)| {
            let digest = crate::hash::sha256_hex(&content);
            (path, content, digest)
        })
        .collect();

    let snapshot_key = previous.as_ref().map(|_| {
        let contents: Vec<_> = file_contents
            .iter()
            .map(|(path, _, digest)| (path, digest))
            .collect();
        // What a duplicate id does and whether the config is judged are part
        // of the outcome, so the read is part of the key: an outcome read
        // against a judged project never answers a read that must refuse
        // duplicates, or one against another project, and a prior's never
        // answers the project's own.
        let judged: Option<Vec<(&str, &Path, &str)>> = prior_of.map(|judged| {
            judged
                .nodes()
                .iter()
                .map(|(id, node)| (id.as_str(), node.path.as_path(), node.content_hash.as_str()))
                .collect()
        });
        let inputs = serde_json::to_vec(&(
            env!("CARGO_PKG_VERSION"),
            prior,
            judged,
            config,
            &contents,
            &parse_failures,
            &selected,
            &conditionally_excluded,
            &conditionally_kept,
            &dangling,
            &escaping,
            &unfollowed,
            &unfollowed_in_scope,
            &aliases,
            &excludes_applied,
        ))
        .expect("snapshot inputs are serialisable");
        crate::hash::sha256_hex(&inputs)
    });
    if let (Some(previous), Some(key)) = (previous.as_ref(), snapshot_key.as_ref())
        && let Some((held_key, held)) = previous.as_ref()
        && held_key == key
    {
        let mut outcome = held.clone();
        outcome.stats.cached = outcome.stats.nodes;
        outcome.stats.parsed = 0;
        return Ok(outcome);
    }

    // 4. Parse documents (parallel, with caching)
    let mut cached_count = 0usize;
    let mut parsed_count = 0usize;

    // Separate into cached hits and cache misses
    let mut cached_results: Vec<CachedEntry> = Vec::new();
    let mut to_parse: Vec<(std::path::PathBuf, String)> = Vec::new();

    for (rel_path, content, digest) in &file_contents {
        if let Some(entry) = cache.get_by_hash(rel_path, digest) {
            cached_results.push((
                entry.node.clone(),
                entry.raw_edges.clone(),
                entry.raw_annotations.clone(),
                entry.raw_body_line_matches.clone(),
            ));
            cached_count += 1;
        } else {
            to_parse.push((rel_path.clone(), content.clone()));
        }
    }

    // Parse cache misses in parallel. Each result keeps its path and
    // content so a failure stays attributable — the Err arm below
    // becomes a typed ParseFailure record, never an anonymous drop.
    let fresh_results: Vec<(std::path::PathBuf, String, Result<ParsedDocument>)> = to_parse
        .par_iter()
        .map_init(
            || parse_config.patterns().clone(),
            |patterns, (rel_path, content)| {
                let doc = parser::parse_with_patterns(rel_path, content, &parse_config, patterns);
                (rel_path.clone(), content.clone(), doc)
            },
        )
        .collect();

    let mut all_nodes: Vec<(String, Node)> = Vec::new();
    let mut all_raw_edges: Vec<(String, std::path::PathBuf, Vec<RawEdge>)> = Vec::new();
    let mut all_raw_annotations: Vec<(String, PathBuf, Vec<RawAnnotation>)> = Vec::new();
    let mut all_raw_body_line_matches: Vec<(String, PathBuf, Vec<RawBodyLineMatch>)> = Vec::new();

    // Collect cached results
    for (node, raw_edges, raw_annotations, raw_body_line_matches) in cached_results {
        let id = node.id.clone();
        let path = node.path.clone();
        all_raw_annotations.push((id.clone(), path.clone(), raw_annotations));
        all_raw_body_line_matches.push((id.clone(), path.clone(), raw_body_line_matches));
        all_raw_edges.push((id.clone(), path, raw_edges));
        all_nodes.push((id, node));
    }

    // Collect fresh results and update cache. A parse failure on a
    // single document never halts the build — its node simply never
    // enters the graph, mirroring the read-phase failures above — but
    // the drop is first-class graph data: a typed [`ParseFailure`]
    // serialized into the snapshot, surfaced structurally on the build
    // result, and turned into an Error-severity `parse_failure`
    // violation by `check`. The message carries the full error chain
    // (parse layer + wrapped yaml/json cause — each `Display` names
    // only its own layer); the content hash is the same digest the
    // cache keys on, so a snapshot consumer can tell "same broken
    // bytes" from "changed since build".
    for (rel_path, content, result) in fresh_results {
        match result {
            Ok(doc) => {
                parsed_count += 1;
                cache.insert(
                    rel_path,
                    &content,
                    doc.node.clone(),
                    &doc.raw_edges,
                    &doc.raw_annotations,
                    &doc.raw_body_line_matches,
                );
                let id = doc.node.id.clone();
                let path = doc.node.path.clone();
                all_raw_annotations.push((id.clone(), path.clone(), doc.raw_annotations));
                all_raw_body_line_matches.push((
                    id.clone(),
                    path.clone(),
                    doc.raw_body_line_matches,
                ));
                all_raw_edges.push((id.clone(), path, doc.raw_edges));
                all_nodes.push((id, doc.node));
            }
            Err(err) => {
                // Re-attribute the parser's error to the document's
                // graph identity before rendering: the message is part
                // of a serialized record and names paths forward-slash,
                // like the `path` field beside it.
                let graph_path = crate::path_guard::forward_string(&rel_path);
                let err = match err {
                    Error::Parse { source, .. } => Error::Parse {
                        path: std::path::PathBuf::from(&graph_path),
                        source,
                    },
                    Error::Io { source, .. } => Error::Io {
                        path: std::path::PathBuf::from(&graph_path),
                        source,
                    },
                    // Every path-embedding variant the parser can
                    // return is re-attributed above; the remaining
                    // variants carry no path and render as-is.
                    other => other,
                };
                parse_failures.push(ParseFailure {
                    path: graph_path,
                    message: crate::error::chain(&err),
                    content_hash: crate::hash::sha256_hex(&content),
                });
            }
        }
    }
    parse_failures.sort_by(|a, b| a.path.cmp(&b.path));

    // Canonicalise node order up front (by id, then path) so every
    // downstream consumer is cache-state independent. `all_nodes` is
    // assembled as `[cached…] ++ [fresh…]`, an order that shifts as the
    // cache warms — without this sort the duplicate-id report below would
    // name the two colliding files (`first` / `second`) in an order that
    // flips between a warm build and a `--full` rebuild. Path is the
    // tie-break so two nodes sharing an id still order deterministically.
    all_nodes.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));

    // 5. Duplicate ids. `all_nodes` is sorted, so the documents claiming one
    // id are adjacent and in path order — the refusal names the path-lesser
    // two, deterministic regardless of which file the cache served.
    let mut duplicate_ids = Vec::new();
    for claim in all_nodes.chunk_by(|a, b| a.0 == b.0) {
        let [(id, first), (_, second), ..] = claim else {
            continue;
        };
        let Some(judged) = prior_of else {
            return Err(Error::DuplicateId {
                id: id.clone(),
                first: first.path.clone(),
                second: second.path.clone(),
            });
        };
        let graphed = match judged.node(id) {
            Some(held) => claim
                .iter()
                .find(|(_, node)| node.path == held.path)
                .or_else(|| {
                    claim.iter().find(|(_, node)| {
                        !held.content_hash.is_empty() && node.content_hash == held.content_hash
                    })
                }),
            None => claim.first(),
        };
        duplicate_ids.push(DuplicateId {
            id: id.clone(),
            paths: claim
                .iter()
                .map(|(_, node)| crate::path_guard::forward_string(&node.path))
                .collect(),
            graphed: graphed.map(|(_, node)| crate::path_guard::forward_string(&node.path)),
        });
    }
    // Every claimant but the graphed one leaves, with everything it authored.
    // Its path binds to the id where a claimant is graphed under it, so a
    // reference that reached it reads as reaching the record there, and one
    // that no longer does reads as the change it is.
    let mut claimed_paths = Vec::new();
    if !duplicate_ids.is_empty() {
        let graphed: BTreeMap<&str, Option<&str>> = duplicate_ids
            .iter()
            .map(|duplicate| (duplicate.id.as_str(), duplicate.graphed.as_deref()))
            .collect();
        let leaves = |id: &str, path: &Path| {
            graphed.get(id).is_some_and(|graphed| {
                *graphed != Some(crate::path_guard::forward_string(path).as_str())
            })
        };
        let (ungraphed, kept): (Vec<_>, Vec<_>) = all_nodes
            .into_iter()
            .partition(|(id, node)| leaves(id, &node.path));
        all_nodes = kept;
        all_raw_edges.retain(|(id, path, _)| !leaves(id, path));
        all_raw_annotations.retain(|(id, path, _)| !leaves(id, path));
        all_raw_body_line_matches.retain(|(id, path, _)| !leaves(id, path));
        claimed_paths = ungraphed
            .iter()
            .filter(|(id, _)| graphed.get(id.as_str()).is_some_and(Option::is_some))
            .map(|(id, node)| (node.path.clone(), id.clone()))
            .collect();
    }

    // 6. Build resolution indices
    let bindings = Bindings::of(
        all_nodes
            .iter()
            .map(|(id, node)| (node.path.as_path(), id.as_str()))
            .chain(
                claimed_paths
                    .iter()
                    .map(|(path, id)| (path.as_path(), id.as_str())),
            ),
    )
    .with_unparsed(parse_failures.iter().map(|f| f.path.as_str()));

    // 7. Resolve edges
    let mut edges = Vec::new();
    for (source, source_path, raw_edges) in all_raw_edges {
        let resolved = resolve_edges(
            &source,
            raw_edges,
            &source_path,
            &bindings,
            &config.parser.extensions,
        );
        edges.extend(resolved);
    }

    // 7b. Translate each `superseded_by` scalar into its canonical
    //     `supersedes` edge. frontmatter `supersedes: [X]` on node N
    //     yields edge N → X; frontmatter `superseded_by: Y` on node M
    //     yields edge Y → M (same direction, different authoring style).
    //     Without this step, documents that author only the
    //     `superseded_by` field never show up in `backlinks` / `node`
    //     incoming, and `chain` had to traverse a scalar pointer that
    //     lived outside the edge graph — two representations of the
    //     same relation. Materialising both into edges unifies the
    //     graph so every query uses the same traversal.
    edges.extend(derive_superseded_by_edges(&all_nodes));

    // Logical relations retain every authored source.
    dedupe_edges(&mut edges);

    // 8. Validate supersedes DAG
    validate_supersedes_dag(&edges)?;

    // 9. Sort edges for deterministic output
    edges.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.relation.cmp(&b.relation))
            .then_with(|| a.location.cmp(&b.location))
    });

    // 10. Build the node map. `all_nodes` was already canonically sorted
    // (by id, then path) before the duplicate-id check, so insertion
    // order here is deterministic without a second sort.
    let mut node_map = IndexMap::new();
    for (id, node) in all_nodes {
        node_map.insert(id, node);
    }

    // 10a. Materialise annotations: drop raw matches whose source kind
    // is not in the pattern's `kinds` filter, then sort by
    // (name, key, source, line) for deterministic output.
    // The kind filter is applied here, after the node map settles,
    // because `kinds` is a view filter, not a parse input: it is
    // deliberately absent from `ParseConfig`, keeping the parser a pure
    // function of (body, pattern list) and matching the body_immutable /
    // frontmatter_immutable rules that also delegate to
    // `Node::matches_kinds`. (Any kind change busts the cache — per-entry
    // `content_hash` or wholesale `config_hash` — so there is no
    // stale-kind-from-cache case to defend.)
    // The path each raw match came from has done its work: step 5 kept only
    // the graphed claimant's, so the source id now names one document.
    fn by_source<T>(raw: Vec<(String, PathBuf, Vec<T>)>) -> Vec<(String, Vec<T>)> {
        raw.into_iter().map(|(id, _, raws)| (id, raws)).collect()
    }
    let annotations = materialise_annotations(&node_map, &by_source(all_raw_annotations), config);

    // 10b. Materialise body-line matches: same shape as annotations.
    // Per-block `kinds` is honoured here; enum validation is
    // a check-time concern owned by `BodyLineRule`.
    let body_line_matches =
        materialise_body_line_matches(&node_map, &by_source(all_raw_body_line_matches), config);

    // 11. Clean cache and save. `retain_paths` keeps only this pass's
    // successfully parsed files; a failed doc's entry is dropped and
    // the doc fully re-parses once fixed — the cache never vouches for
    // a path the current graph does not contain.
    let valid_paths: Vec<_> = node_map.values().map(|n| n.path.clone()).collect();
    cache.retain_paths(&valid_paths);
    // One verb for both of the scan's disclosures, because one run emits both
    // and a build is what every command routed through here does first —
    // `check`, `report`, `scaffold`, `diff` and `impact` each graph the corpus
    // before they do their own work, so naming any one of their jobs would be
    // a foreign verb in the other four.
    //
    // A prior read states its reach and does not judge the config against
    // the tree ([`RefRead`]).
    let config_fit = if prior {
        Vec::new()
    } else {
        scope_coverage_warnings(config, &selected, &excludes_applied, &node_map)
    };
    let mut warnings: Vec<Warning> = empty_scan
        .into_iter()
        .chain(
            config_fit
                .into_iter()
                .map(|m| Warning::new(WarningCode::ScopeCoverage, m)),
        )
        .collect();
    // A link the walk declined to descend is a boundary of what was read,
    // and every command built from this graph has to state it — not only the
    // one that reports the walk's accounting. A project whose documents live
    // behind such a link otherwise validates green against a corpus that no
    // longer holds them, with nothing on the validation surface to say so.
    warnings.extend(scanner::boundary_warning(&unfollowed_in_scope, "graph"));
    if let Some(msg) = cache_warning {
        warnings.push(Warning::new(WarningCode::Cache, msg));
    }
    // A read-only build (`build_with_overlay`, behind `check --content`)
    // never persists the cache: the proposed bytes must not become a
    // (path, hash) entry a later real build would serve, and the on-disk
    // files' entries stay untouched.
    if persist_cache && let Err(e) = cache.save(root, &cache_path) {
        warnings.push(Warning::new(
            WarningCode::Cache,
            format!("cache save failed: {e}"),
        ));
    }

    let stats = BuildStats {
        nodes: node_map.len(),
        edges: edges.len(),
        annotations: annotations.len(),
        body_line_matches: body_line_matches.len(),
        cached: cached_count,
        parsed: parsed_count,
    };

    let outcome = BuildOutcome {
        graph: Graph::new(
            node_map,
            edges,
            annotations,
            body_line_matches,
            parse_failures,
            GraphMeta {
                nodex_version: env!("CARGO_PKG_VERSION").to_string(),
                config_hash: graph_config_hash(config),
            },
        ),
        stats,
        warnings,
        conditionally_excluded: conditionally_excluded
            .iter()
            .map(|p| crate::path_guard::forward_string(p))
            .collect(),
        conditionally_kept: conditionally_kept
            .iter()
            .map(|p| crate::path_guard::forward_string(p))
            .collect(),
        dangling_paths: dangling
            .iter()
            .map(|p| crate::path_guard::forward_string(p))
            .collect(),
        escaping_paths: escaping
            .iter()
            .map(|p| crate::path_guard::forward_string(p))
            .collect(),
        unfollowed_paths: unfollowed
            .iter()
            .map(|p| crate::path_guard::forward_string(p))
            .collect(),
        aliased_paths: aliases
            .iter()
            .map(|(path, named)| AliasedPath {
                path: crate::path_guard::forward_string(path),
                named: crate::path_guard::forward_string(named),
            })
            .collect(),
        duplicate_ids,
    };
    if let (Some(previous), Some(key)) = (previous, snapshot_key) {
        *previous = Some((key, outcome.clone()));
    }
    Ok(outcome)
}

/// Diagnose config declarations that matched nothing this build —
/// the silent-config-drift class the project's "no silent runtime
/// skips" doctrine forbids. A zero-match `scope.include` glob, a
/// `kind_rules`/`id_rules` entry that applies to no file, are almost
/// always typos or stale config (e.g. an include that points at a
/// renamed directory, leaving a whole kind silently absent). Emitted as
/// non-fatal warnings so the operator sees the dead declaration without
/// the build failing. `scope.include`, `kind_rules` and `conditional_exclude`
/// globs are asked of every file the scope `selected`
/// ([`scanner::ScopeScan::selected`]): one whose files a `conditional_exclude`
/// dropped selected them, and their parent's status, not the declaration, is
/// what keeps them out of the graph. `id_rules` are asked of the graph's nodes
/// instead: an id rule is keyed on a kind, and a dropped file has no kind until
/// it is read, so an id rule whose every document a terminal parent dropped is
/// reported as applying to no node.
fn scope_coverage_warnings(
    config: &Config,
    selected: &[PathBuf],
    excludes_applied: &std::collections::BTreeSet<usize>,
    nodes: &IndexMap<String, Node>,
) -> Vec<String> {
    // With nothing scanned every declaration trivially matches nothing, so
    // listing each would be pure noise over the one fact that explains them
    // all — which `scanner::coverage_warning` states, from the scan where it
    // is established rather than from the build that happens to read it.
    if selected.is_empty() {
        return Vec::new();
    }

    let rels: Vec<String> = selected
        .iter()
        .map(|p| crate::path_guard::forward_string(p))
        .collect();
    let matcher = |glob: &str| {
        Glob::new(glob)
            .expect("identity/scope globs are validated by Config::load")
            .compile_matcher()
    };

    let mut out = Vec::new();

    // A leading literal segment of `pattern` that `scope.prune_dirs`
    // prunes — so the walk never descended into it and the include can
    // never match, no matter what is on disk. Turns a misleading generic
    // "matched no files" into a precise, actionable cause.
    // The same leading run the scan bounds reachability with, so the hint
    // and the walk cannot disagree about what a pattern spells. A
    // `prune_dirs` entry carries no glob metacharacter (validated at load),
    // so a literal component equal to one can only be that directory: every
    // path this pattern matches passes through it, which is what makes the
    // hint a cause rather than a guess.
    let leads = scanner::include_leads(&config.scope.include_globs());
    let pruned_segment = |index: usize| -> Option<String> {
        leads[index]
            .literal_segments()
            .iter()
            .find(|seg| config.scope.prune_dirs.iter().any(|d| d == *seg))
            .cloned()
    };

    // A declaration that selected nothing is reported unless the project said
    // emptiness is a state it expects. The claim is about the declaration, not
    // about why it came up empty: the walk can miss a pattern in more ways
    // than it can name a cause for — pruned out of reach, shadowed by
    // `scope.exclude`, or a corpus that simply has none yet — and honouring
    // the distinction would report the one cause there is a detector for and
    // stay silent on the ones there are not. The hint still rides the message
    // wherever there is one to give.
    for (index, pattern) in config.scope.include.iter().enumerate() {
        let m = matcher(&pattern.glob);
        if pattern.may_be_empty || rels.iter().any(|r| m.is_match(r)) {
            continue;
        }
        let hint = match pruned_segment(index) {
            Some(seg) => format!(
                " — its path lies under {seg:?}, which scope.prune_dirs prunes from the walk; \
                 remove {seg:?} from scope.prune_dirs to scan it"
            ),
            None => String::new(),
        };
        out.push(format!(
            "scope.include pattern {:?} matched no files{hint}",
            pattern.glob
        ));
    }

    // An exclude keeps documents out, so one that kept out nothing reads the
    // same as one doing its job over a corpus with nothing to exclude — and
    // the same as a gitignore spelling (`docs/drafts`, `!docs/keep.md`) that
    // compiles, matches no document path and keeps the drafts in. What it
    // kept out is the scan's to say: the walk records each pattern that
    // declined an entry the rest of the scope would have taken, a directory
    // it never had to descend included.
    for (index, pattern) in config.scope.exclude.iter().enumerate() {
        if !pattern.may_be_empty && !excludes_applied.contains(&index) {
            out.push(format!(
                "scope.exclude pattern {:?} excluded nothing the include patterns select; remove \
                 it, or mark it `may_be_empty = true` if what it guards is not always there \
                 (generated, git-ignored or still to come)",
                pattern.glob
            ));
        }
    }

    for rule in &config.identity.kind_rules {
        let m = matcher(&rule.glob);
        if !rule.may_be_empty && !rels.iter().any(|r| m.is_match(r)) {
            out.push(format!(
                "identity.kind_rules glob {:?} (kind {:?}) matched no files",
                rule.glob, rule.kind
            ));
        }
    }

    // A rule whose globs select nothing drops nothing, and a project cannot
    // tell that from a rule that is working: what a `conditional_exclude`
    // does is remove documents, so doing nothing looks exactly like a project
    // whose parents are all live. Both globs are reported, because either one
    // empty makes the rule inert — a `parent_glob` naming no record has no
    // status to read, and a `child_glob` naming no path has nothing to drop.
    // This is where a gitignore-shaped `!docs/**/*.notes.md` lands: globset
    // reads the `!` as a literal, so it compiles, selects nothing, and would
    // otherwise sit in the config looking like a rule.
    for rule in &config.scope.conditional_exclude {
        if rule.may_be_empty {
            continue;
        }
        for (field, glob) in [
            ("parent_glob", &rule.parent_glob),
            ("child_glob", &rule.child_glob),
        ] {
            let m = matcher(glob);
            if !rels.iter().any(|r| m.is_match(r)) {
                out.push(format!(
                    "scope.conditional_exclude {field} {glob:?} matched no files, so the rule \
                     drops nothing"
                ));
            }
        }
    }

    // An absent glob is the rule saying "any path of this kind", which is what
    // a reader needs; `{:?}` on the `Option` would hand them this crate's own
    // `Some(..)` instead.
    let id_rules = &config.identity.id_rules;
    let describe = |index: usize| {
        let rule = &id_rules[index];
        let scope = match &rule.glob {
            Some(glob) => format!("glob {glob:?}"),
            None => "any path".to_string(),
        };
        format!("identity.id_rules[{index}] (kind {:?}, {scope})", rule.kind)
    };
    for (index, rule) in id_rules.iter().enumerate() {
        if nodes.is_empty() || rule.may_be_empty {
            continue;
        }
        let glob = rule.glob.as_deref().map(matcher);
        let applies = nodes.values().any(|n| {
            (rule.kind == "*" || rule.kind == n.kind.as_str())
                && glob
                    .as_ref()
                    .is_none_or(|m| m.is_match(crate::path_guard::forward_string(&n.path)))
        });
        if !applies {
            out.push(format!("{} applied to no node", describe(index)));
        }
    }

    // Documents that ended up as the fallback kind even though the
    // project declares kind_rules: a classification scheme exists, but
    // these paths slipped through it. A project with *no* kind_rules has
    // opted out of classification (generic-everywhere is intentional), so
    // there is no gap to report. Surfacing the slip-through makes the
    // fallback observable instead of silently absorbing an unclassified
    // file as `generic`.
    if !config.identity.kind_rules.is_empty() {
        let kind_matchers: Vec<_> = config
            .identity
            .kind_rules
            .iter()
            .map(|rule| matcher(&rule.glob))
            .collect();
        let mut unclassified: Vec<String> = nodes
            .values()
            .filter(|n| n.kind.as_str() == crate::parser::identity::FALLBACK_KIND)
            .map(|n| crate::path_guard::forward_string(&n.path))
            .filter(|path| !kind_matchers.iter().any(|m| m.is_match(path)))
            .collect();
        unclassified.sort();
        for path in unclassified {
            out.push(format!(
                "{path:?} has kind {fallback:?} but no identity.kind_rules glob matches it; \
                 add a rule covering this path (map it to {fallback:?} explicitly if intended)",
                fallback = crate::parser::identity::FALLBACK_KIND
            ));
        }
    }

    out
}

/// Apply per-pattern scope (kind / status / tag) filtering and
/// produce the canonical sorted [`Annotation`] list that lands in
/// the graph.
fn materialise_annotations(
    node_map: &IndexMap<String, Node>,
    raw_by_source: &[(String, Vec<RawAnnotation>)],
    config: &Config,
) -> Vec<Annotation> {
    if raw_by_source.iter().all(|(_, v)| v.is_empty()) {
        return Vec::new();
    }
    // Pattern → kinds filter, built once so the per-marker check
    // is a hash lookup instead of a re-scan of `config.annotations`.
    let kinds_by_name: BTreeMap<&str, &[String]> = config
        .annotations
        .iter()
        .map(|p| (p.name.as_str(), p.kinds.as_slice()))
        .collect();

    let mut out: Vec<Annotation> = Vec::new();
    for (source, raws) in raw_by_source {
        let Some(node) = node_map.get(source) else {
            continue;
        };
        for raw in raws {
            // A raw match whose pattern name is no longer in config
            // (operator removed the block but cache still has the
            // entries) is dropped — the canonical answer comes from
            // config + current bodies.
            let Some(kinds) = kinds_by_name.get(raw.name.as_str()) else {
                continue;
            };
            if !node.matches_kinds(kinds) {
                continue;
            }
            out.push(Annotation {
                source: source.clone(),
                name: raw.name.clone(),
                key: raw.key.clone(),
                line: raw.line,
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.line.cmp(&b.line))
    });
    out
}

/// Apply per-block `kinds` filtering and produce the canonical sorted
/// [`BodyLineMatch`] list that lands in the graph. Symmetric with
/// [`materialise_annotations`]: the per-block `kinds` filter is a view
/// applied here, not a parse input (the parser stays a pure function of
/// body + pattern list); a stale block name from a removed
/// `[[rules.body_line]]` block is dropped here.
fn materialise_body_line_matches(
    node_map: &IndexMap<String, Node>,
    raw_by_source: &[(String, Vec<RawBodyLineMatch>)],
    config: &Config,
) -> Vec<BodyLineMatch> {
    if raw_by_source.iter().all(|(_, v)| v.is_empty()) {
        return Vec::new();
    }
    let kinds_by_name: BTreeMap<&str, &[String]> = config
        .rules
        .body_line
        .iter()
        .map(|b| (b.name.as_str(), b.kinds.as_slice()))
        .collect();

    let mut out: Vec<BodyLineMatch> = Vec::new();
    for (source, raws) in raw_by_source {
        let Some(node) = node_map.get(source) else {
            continue;
        };
        for raw in raws {
            let Some(kinds) = kinds_by_name.get(raw.name.as_str()) else {
                // The `[[rules.body_line]]` block whose pattern produced
                // this match no longer exists in config — drop. Same
                // failure mode `materialise_annotations` defends against.
                continue;
            };
            if !node.matches_kinds(kinds) {
                continue;
            }
            out.push(BodyLineMatch {
                source: source.clone(),
                name: raw.name.clone(),
                line: raw.line,
                captures: raw.captures.clone(),
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.line.cmp(&b.line))
    });
    out
}

/// Build the edges implied by `superseded_by` scalars. Each `M.superseded_by = Y`
/// where `Y` is a known node becomes an edge `Y → M` with relation
/// `"supersedes"`, matching the canonical direction produced by
/// `supersedes: [...]` vectors. When `Y` is *not* a known node id, the
/// document's dangling declaration is surfaced as an unresolved
/// `superseded_by` edge from `M` — so `query issues` reports it exactly
/// like a bad `supersedes` / `implements` / `related` id, never silently
/// dropping it (`superseded_by` is a frontmatter scalar, so it would never
/// reappear through the body-link pipeline).
fn derive_superseded_by_edges(
    all_nodes: &[(String, crate::model::Node)],
) -> Vec<crate::model::Edge> {
    use crate::model::{Edge, ResolvedTarget};
    let known_ids: std::collections::BTreeSet<&str> =
        all_nodes.iter().map(|(id, _)| id.as_str()).collect();
    let mut out = Vec::new();
    for (id, node) in all_nodes {
        let Some(ref successor) = node.superseded_by else {
            continue;
        };
        if known_ids.contains(successor.as_str()) {
            out.push(Edge {
                references: vec![crate::model::edge::Reference {
                    source: id.clone(),
                    syntax: crate::model::edge::ReferenceSyntax::Frontmatter,
                    target: successor.clone(),
                    location: crate::model::ReferenceLocation::Frontmatter {
                        field: "superseded_by".into(),
                    },
                }],
                source: successor.clone(),
                target: ResolvedTarget::resolved(id.as_str()),
                relation: "supersedes".to_string(),
                location: format!("frontmatter:superseded_by@{id}"),
            });
        } else {
            out.push(Edge {
                references: vec![crate::model::edge::Reference {
                    source: id.clone(),
                    syntax: crate::model::edge::ReferenceSyntax::Frontmatter,
                    target: successor.clone(),
                    location: crate::model::ReferenceLocation::Frontmatter {
                        field: "superseded_by".into(),
                    },
                }],
                source: id.clone(),
                target: ResolvedTarget::unresolved(
                    successor,
                    crate::model::UnresolvedCause::IdNotFound,
                ),
                relation: crate::model::edge::SUPERSEDED_BY_RELATION.to_string(),
                location: format!("frontmatter:superseded_by@{id}"),
            });
        }
    }
    out
}

/// Merge authored sources without changing the logical relation count.
fn dedupe_edges(edges: &mut Vec<crate::model::Edge>) {
    let mut positions: std::collections::HashMap<_, usize> =
        std::collections::HashMap::with_capacity(edges.len());
    let mut unique: Vec<crate::model::Edge> = Vec::with_capacity(edges.len());
    let mut sources: Vec<std::collections::HashSet<crate::model::Reference>> = Vec::new();
    for edge in edges.drain(..) {
        if let Some(&index) = positions.get(&edge.identity()) {
            let existing: &mut crate::model::Edge = &mut unique[index];
            for reference in edge.references {
                if sources[index].insert(reference.clone()) {
                    existing.references.push(reference);
                }
            }
        } else {
            positions.insert(edge.identity(), unique.len());
            sources.push(edge.references.iter().cloned().collect());
            unique.push(edge);
        }
    }
    *edges = unique;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        AnnotationConfig, BodyLineRuleConfig, IdRule, KindRule, KindsConfig, ScopePattern,
    };
    use crate::model::{Kind, Node, Status};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    #[cfg(unix)]
    fn proposals_through_pruned_names_match_the_written_project() {
        for exclude_real in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            std::fs::create_dir(root.join("real")).unwrap();
            std::os::unix::fs::symlink("real", root.join("docs")).unwrap();
            std::fs::write(root.join("real/a.md"), "---\nid: a\nstatus: active\n---\n").unwrap();
            std::fs::write(root.join("real/plan.md"), "---\nid: plan\n---\n").unwrap();
            let mut config = Config::default();
            config.scope.follow_symlinks = true;
            if exclude_real {
                config.scope.exclude = vec!["real/**".into()];
            } else {
                config.scope.include = vec!["docs/**/*.md".into()];
            }
            config.scope.conditional_exclude = vec![crate::config::ConditionalExclude {
                parent_glob: "docs/a.md".into(),
                child_glob: "docs/plan.md".into(),
                condition: "status_terminal".into(),
                may_be_empty: false,
            }];
            let content = "---\nid: a\nstatus: archived\n---\n";
            let overlay = vec![(
                PathBuf::from("real/a.md"),
                Proposed::Content(content.into()),
            )];
            let proposed = build_with_overlay(root, &config, &overlay).unwrap();
            std::fs::write(root.join("real/a.md"), content).unwrap();
            let written = build(root, &config, true).unwrap();
            assert_eq!(
                proposed.graph.node("a").unwrap().status.as_str(),
                "archived"
            );
            assert!(proposed.graph.node("plan").is_none());
            assert_eq!(
                proposed.conditionally_excluded,
                written.conditionally_excluded
            );
            assert_eq!(
                serde_json::to_value(proposed.graph.nodes()).unwrap(),
                serde_json::to_value(written.graph.nodes()).unwrap()
            );

            let removed = build_with_overlay(
                root,
                &config,
                &[(PathBuf::from("real/a.md"), Proposed::Absent)],
            )
            .unwrap();
            std::fs::remove_file(root.join("real/a.md")).unwrap();
            let written = build(root, &config, true).unwrap();
            assert!(removed.graph.node("a").is_none());
            assert!(removed.graph.node("plan").is_some());
            assert_eq!(
                serde_json::to_value(removed.graph.nodes()).unwrap(),
                serde_json::to_value(written.graph.nodes()).unwrap()
            );
        }
    }

    #[test]
    fn overlay_session_reuses_parsing_without_persisting_proposals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let config = Config::default();
        std::fs::write(root.join("docs/a.md"), "---\nid: a\n---\n[A](b.md)\n").unwrap();
        std::fs::write(root.join("docs/b.md"), "---\nid: b\n---\nBody\n").unwrap();
        build(root, &config, false).unwrap();
        let cache_path = root.join(&config.output.dir).join("cache.json");
        let original_cache = std::fs::read(&cache_path).unwrap();
        let mut session = BuildSession::default();
        let before = session.build_with_overlay(root, &config, &[]).unwrap();
        assert_eq!(before.stats.parsed, 0);
        let overlay = vec![(
            PathBuf::from("docs/b.md"),
            Proposed::Content("---\nid: replacement\n---\nProposed\n".into()),
        )];
        let after = session.build_with_overlay(root, &config, &overlay).unwrap();
        assert_eq!(after.stats.parsed, 1);
        let fresh = build_with_overlay(root, &config, &overlay).unwrap();
        assert_eq!(
            serde_json::to_value(&after.graph).unwrap(),
            serde_json::to_value(&fresh.graph).unwrap()
        );
        assert_eq!(std::fs::read(&cache_path).unwrap(), original_cache);
        assert!(
            build(root, &config, false)
                .unwrap()
                .graph
                .node("b")
                .is_some()
        );
        std::fs::write(root.join("docs/a.md"), "---\nid: changed\n---\nChanged\n").unwrap();
        let changed = session.build_with_overlay(root, &config, &[]).unwrap();
        assert!(changed.graph.node("changed").is_some());
        std::fs::remove_file(&cache_path).unwrap();
        let mut cold = BuildSession::default();
        assert_eq!(
            cold.build_with_overlay(root, &config, &[])
                .unwrap()
                .stats
                .parsed,
            2
        );
        assert_eq!(
            cold.build_with_overlay(root, &config, &overlay)
                .unwrap()
                .stats
                .parsed,
            1
        );
        assert!(!cache_path.exists());
    }

    #[test]
    fn a_ref_session_reuses_revisions_and_resolves_each_document_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut config = Config::default();
        config.scope.include = vec![ScopePattern {
            glob: "docs/**/*.md".into(),
            may_be_empty: false,
        }];
        let a = "---\nid: a\ntitle: A\nkind: generic\nstatus: active\n---\n[B](b.md)\n";
        let b = "---\nid: b\ntitle: B\nkind: generic\nstatus: active\n---\nBody\n";
        std::fs::write(root.join("docs/a.md"), a).unwrap();
        std::fs::write(root.join("docs/b.md"), b).unwrap();
        let mut session = BuildSession::default();
        let initial = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        assert_eq!(initial.stats.parsed, 2);
        let replay = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        assert_eq!((replay.stats.cached, replay.stats.parsed), (2, 0));
        assert_eq!(
            serde_json::to_value(&initial.graph).unwrap(),
            serde_json::to_value(&replay.graph).unwrap()
        );
        for changed in [
            Some(b.replace("id: b", "id: renamed")),
            None,
            Some(b.to_string()),
        ] {
            match changed {
                Some(content) => std::fs::write(root.join("docs/b.md"), content).unwrap(),
                None => std::fs::remove_file(root.join("docs/b.md")).unwrap(),
            }
            let reused = session
                .build_of_ref(root, root, &config, RefRead::Project)
                .unwrap();
            let fresh = build_of_ref(root, root, &config, RefRead::Project).unwrap();
            assert_eq!(
                serde_json::to_value(&reused.graph).unwrap(),
                serde_json::to_value(&fresh.graph).unwrap()
            );
            if reused.graph.node("b").is_some() {
                assert_eq!(
                    reused.stats.parsed, 0,
                    "a restored revision is already parsed"
                );
            }
        }
        assert!(!root.join(&config.output.dir).exists());
    }

    #[test]
    fn a_prior_read_graphs_the_claimant_the_judged_project_continues() {
        let mut config = Config::default();
        config.scope.include = vec![ScopePattern {
            glob: "docs/**/*.md".into(),
            may_be_empty: false,
        }];
        config.parser.wikilink_enabled = true;
        let doc = |id: &str, body: &str| {
            format!("---\nid: {id}\ntitle: T\nkind: generic\nstatus: active\n---\n{body}\n")
        };
        let project = |files: &[(&str, String)]| {
            let tmp = tempfile::tempdir().unwrap();
            for (path, content) in files {
                let path = tmp.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content).unwrap();
            }
            tmp
        };
        let tree = project(&[
            ("docs/shared.md", doc("shared", "[k](keep.md)")),
            ("docs/b/shared.md", doc("shared", "[k](../keep.md)")),
            (
                "docs/keep.md",
                doc("keep", "[[shared]] [a](shared.md) [b](b/shared.md)"),
            ),
        ]);
        let root = tree.path();
        let judged = |files: &[(&str, String)]| {
            let tmp = project(files);
            build(tmp.path(), &config, true).unwrap().graph
        };
        let keep = ("docs/keep.md", doc("keep", ""));
        let mut session = BuildSession::default();
        let mut read = |judged: &Graph| {
            session
                .build_of_ref(root, root, &config, RefRead::PriorOf(judged))
                .unwrap()
        };
        let reached = |outcome: &BuildOutcome| -> Vec<(String, Option<String>)> {
            outcome
                .graph
                .edges()
                .iter()
                .map(|edge| (edge.source.clone(), edge.target.id().map(str::to_string)))
                .collect()
        };

        // The judged project holds the id at one claimant's path: that claimant
        // is the record, and a reference to either path reaches it.
        let continued = read(&judged(&[
            ("docs/shared.md", doc("shared", "")),
            ("docs/b/shared.md", doc("renumbered", "")),
            keep.clone(),
        ]));
        assert_eq!(
            continued.duplicate_ids,
            vec![DuplicateId {
                id: "shared".into(),
                paths: vec!["docs/b/shared.md".into(), "docs/shared.md".into()],
                graphed: Some("docs/shared.md".into()),
            }]
        );
        assert_eq!(
            continued.graph.node("shared").unwrap().path,
            Path::new("docs/shared.md")
        );
        assert_eq!(
            reached(&continued),
            [("keep", "shared"), ("shared", "keep")]
                .map(|(source, target)| (source.to_string(), Some(target.to_string())))
                .to_vec(),
            "only the graphed claimant's own references remain, and every \
             reference to a claimant reaches the record"
        );

        // It holds the id nowhere: the record left, and the path-lesser
        // claimant stands for it, so what reached it reads as reaching it.
        let left = read(&judged(std::slice::from_ref(&keep)));
        assert_eq!(
            left.duplicate_ids[0].graphed.as_deref(),
            Some("docs/b/shared.md")
        );
        assert!(reached(&left).contains(&("keep".into(), Some("shared".into()))));

        // It moved the record and changed nothing else: the claimant whose
        // bytes it carries is the record.
        let moved = read(&judged(&[
            ("docs/moved.md", doc("shared", "[k](keep.md)")),
            keep.clone(),
        ]));
        assert_eq!(
            moved.duplicate_ids[0].graphed.as_deref(),
            Some("docs/shared.md")
        );

        // It holds the id at another path with other bytes: no claimant is
        // known to be the record it continues, so none is graphed and nothing
        // binds to it.
        let rewritten = read(&judged(&[
            ("docs/moved.md", doc("shared", "rewritten")),
            keep.clone(),
        ]));
        assert_eq!(rewritten.duplicate_ids[0].graphed, None);
        assert!(rewritten.graph.node("shared").is_none());
        assert!(
            reached(&rewritten)
                .iter()
                .all(|(_, target)| target.is_none())
        );

        // The same session, the same bytes: a read that must refuse is not
        // answered by an outcome read against a judged project.
        for project in [
            session.build_of_ref(root, root, &config, RefRead::Project),
            build(root, &config, true),
        ] {
            assert!(matches!(
                project,
                Err(Error::DuplicateId { ref id, ref first, ref second })
                    if id == "shared"
                        && first == Path::new("docs/b/shared.md")
                        && second == Path::new("docs/shared.md")
            ));
        }
    }

    #[test]
    fn a_prior_read_states_its_reach_and_leaves_the_configs_fit_to_the_judged_build() {
        let mut config = config_with(vec![], vec!["generic", "spec"]);
        config.scope.include = vec![ScopePattern {
            glob: "docs/**/*.md".into(),
            may_be_empty: false,
        }];
        config.identity.kind_rules = vec![kind_rule("docs/specs/**", "spec")];
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/loose.md"), "---\ntitle: L\n---\n").unwrap();
        let fit = |outcome: &BuildOutcome| -> Vec<String> {
            outcome
                .warnings
                .iter()
                .map(|w| w.message.clone())
                .filter(|m| {
                    m.contains("docs/loose.md") || m.contains("\"docs/specs/**\" (kind \"spec\")")
                })
                .collect()
        };
        let judged = build_with_overlay(root, &config, &[]).unwrap();
        assert_eq!(fit(&judged).len(), 2, "{:?}", judged.warnings);

        // One session, the same bytes, each read in turn: an outcome that judged
        // the config never answers a prior read, nor the other way round.
        let mut session = BuildSession::default();
        for (read, judges) in [
            (RefRead::Project, true),
            (RefRead::Prior, false),
            (RefRead::PriorOf(&judged.graph), false),
            (RefRead::Project, true),
        ] {
            let outcome = session.build_of_ref(root, root, &config, read).unwrap();
            assert_eq!(
                fit(&outcome),
                if judges { fit(&judged) } else { Vec::new() },
                "{:?}",
                outcome.warnings
            );
        }

        // What a prior read could not read is still its to state.
        let empty = tempfile::tempdir().unwrap();
        std::fs::create_dir(empty.path().join("notes")).unwrap();
        std::fs::write(empty.path().join("notes/a.md"), "# A\n").unwrap();
        for read in [RefRead::Prior, RefRead::PriorOf(&judged.graph)] {
            let outcome = build_of_ref(empty.path(), empty.path(), &config, read).unwrap();
            assert!(
                outcome
                    .warnings
                    .iter()
                    .any(|w| w.message.contains("scope matched no files")),
                "{:?}",
                outcome.warnings
            );
        }
    }

    #[test]
    fn a_ref_session_refreshes_disclosures_without_reparsing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        std::fs::write(
            root.join("docs/a.md"),
            "---\nid: a\nkind: generic\n---\nBody\n",
        )
        .unwrap();
        let mut config = Config::default();
        config.scope.include = vec![
            ScopePattern {
                glob: "docs/**/*.md".into(),
                may_be_empty: false,
            },
            ScopePattern {
                glob: "missing/**/*.md".into(),
                may_be_empty: false,
            },
        ];
        let mut session = BuildSession::default();
        let initial = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        let initial_graph_hash = graph_config_hash(&config);
        assert!(
            initial
                .warnings
                .iter()
                .any(|warning| warning.message.contains("missing/**/*.md"))
        );
        config.scope.include[1].may_be_empty = true;
        assert_eq!(graph_config_hash(&config), initial_graph_hash);
        let refreshed = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        let fresh = build_of_ref(root, root, &config, RefRead::Project).unwrap();
        assert_eq!((refreshed.stats.cached, refreshed.stats.parsed), (1, 0));
        assert_eq!(
            serde_json::to_value(&refreshed.warnings).unwrap(),
            serde_json::to_value(&fresh.warnings).unwrap()
        );
        assert!(
            !refreshed
                .warnings
                .iter()
                .any(|warning| warning.message.contains("missing/**/*.md"))
        );

        // What an exclude kept out is a disclosure too: the same documents,
        // with the directory it excluded gone, report it as idle.
        config.scope.exclude = vec!["docs/drafts/**".into()];
        std::fs::create_dir(root.join("docs/drafts")).unwrap();
        std::fs::write(root.join("docs/drafts/d.md"), "# D\n").unwrap();
        let excluding = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        std::fs::remove_dir_all(root.join("docs/drafts")).unwrap();
        let idle = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        let fresh = build_of_ref(root, root, &config, RefRead::Project).unwrap();
        let messages = |warnings: &[Warning]| serde_json::to_value(warnings).unwrap();
        assert_eq!(messages(&idle.warnings), messages(&fresh.warnings));
        assert_ne!(messages(&excluding.warnings), messages(&idle.warnings));
    }

    #[test]
    fn parse_reuse_separates_patterns_materialisation_and_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        std::fs::write(
            root.join("docs/a.md"),
            "---\nid: a\nkind: generic\n---\nDecision: approved\n",
        )
        .unwrap();
        let mut config = Config::default();
        config.scope.include = vec![ScopePattern {
            glob: "docs/**/*.md".into(),
            may_be_empty: false,
        }];
        config.rules.body_line = vec![BodyLineRuleConfig {
            name: "decision".into(),
            pattern: r"Decision: (?P<value>\w+)".into(),
            kinds: vec![],
            enums: BTreeMap::from([("value".into(), vec!["approved".into()])]),
        }];
        let mut session = BuildSession::default();
        let initial = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        assert_eq!(initial.stats.body_line_matches, 1);
        let initial_parse = parser::ParseConfig::new(&config).cache_key();
        let initial_graph = graph_config_hash(&config);
        config.rules.body_line[0]
            .enums
            .get_mut("value")
            .unwrap()
            .push("deferred".into());
        assert_eq!(parser::ParseConfig::new(&config).cache_key(), initial_parse);
        assert_eq!(graph_config_hash(&config), initial_graph);
        config.rules.body_line[0].kinds = vec!["spec".into()];
        assert_eq!(parser::ParseConfig::new(&config).cache_key(), initial_parse);
        assert_ne!(graph_config_hash(&config), initial_graph);
        let filtered = session
            .build_of_ref(root, root, &config, RefRead::Project)
            .unwrap();
        assert_eq!(
            (
                filtered.stats.cached,
                filtered.stats.parsed,
                filtered.stats.body_line_matches
            ),
            (1, 0, 0)
        );
        config.rules.body_line[0].pattern = r"Other: (?P<value>\w+)".into();
        assert_eq!(
            session
                .build_of_ref(root, root, &config, RefRead::Project)
                .unwrap()
                .stats
                .parsed,
            1
        );
    }

    fn node(id: &str, kind: &str) -> Node {
        Node {
            id: id.into(),
            path: PathBuf::from(format!("{id}.md")),
            title: id.into(),
            kind: Kind::new(kind),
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
            orphan_ok: false,
            attrs: BTreeMap::new(),
            frontmatter_relations: Default::default(),
            body_hash: String::new(),
            body_lines_hash: Vec::new(),
            body_structure: Default::default(),
            body_start_line: 1,
            content_hash: String::new(),
            parse_issues: vec![],
            inferred_fields: vec![],
        }
    }

    #[test]
    fn a_declaration_may_say_its_emptiness_is_expected() {
        // Three declaration families report selecting nothing, and one idle
        // area trips all three — on both the working tree and the baseline.
        // Whether an area is allowed to be idle is a project fact, so the
        // project says it at the declaration, and the claim is about the
        // declaration rather than about why the walk missed it: a pattern
        // `prune_dirs` puts out of reach goes quiet like any other, because
        // the walk misses a pattern in more ways than there are detectors
        // for, and reporting only the detected one is an asymmetry that
        // grows. What no attribute can take back is a scan that read
        // nothing: that is a statement about the project.
        let mut config = Config::default();
        config.kinds.allowed = vec!["generic".into(), "spec".into()];
        config.scope.include = vec![
            "docs/**/*.md".into(),
            ScopePattern {
                glob: "specs/**/*.md".into(),
                may_be_empty: true,
            },
            ScopePattern {
                glob: "target/**/*.md".into(),
                may_be_empty: true,
            },
            "unreachable/**/*.md".into(),
        ];
        config.identity.kind_rules = vec![
            KindRule {
                glob: "**/*.md".into(),
                kind: "generic".into(),
                may_be_empty: false,
            },
            KindRule {
                glob: "specs/**/*.md".into(),
                kind: "spec".into(),
                may_be_empty: true,
            },
        ];
        config.identity.id_rules = vec![IdRule {
            kind: "spec".into(),
            glob: Some("specs/**/*.md".into()),
            template: "spec-{stem}".into(),
            may_be_empty: true,
        }];

        let paths = vec![PathBuf::from("docs/a.md")];
        let nodes = build_map(vec![node("a", "generic")]);
        let messages = scope_coverage_warnings(&config, &paths, &Default::default(), &nodes);
        assert_eq!(
            messages,
            vec!["scope.include pattern \"unreachable/**/*.md\" matched no files".to_string()],
            "a declaration that claimed nothing is reported; one that claimed emptiness is not, \
             whatever the walk's reason for missing it"
        );

        // The one an operator can never switch off: a scan that read nothing
        // is a fact about the project, not about any pattern.
        assert!(
            scanner::coverage_warning(&scanner::ScopeScan::default(), "graph").is_some(),
            "an empty scan speaks whatever the declarations claim"
        );
    }

    /// The attribute silences one declaration, and the family it belongs to
    /// is not the unit. A fixture whose other declarations all match
    /// something cannot tell that apart from an attribute that silences
    /// whatever is idle beside it, because nothing there is in a position to
    /// be wrongly silenced — so each family carries a declaration that claims
    /// nothing and says nothing about being allowed to, and the only quiet
    /// declaration in the project is the one that asked to be.
    #[test]
    fn an_expected_emptiness_is_one_declarations_and_reaches_no_other() {
        let mut config = Config::default();
        config.kinds.allowed = vec!["generic".into(), "spec".into()];
        config.scope.include = vec![
            "docs/**/*.md".into(),
            ScopePattern {
                glob: "specs/**/*.md".into(),
                may_be_empty: true,
            },
        ];
        config.identity.kind_rules = vec![
            KindRule {
                glob: "**/*.md".into(),
                kind: "generic".into(),
                may_be_empty: false,
            },
            KindRule {
                glob: "nowhere/**/*.md".into(),
                kind: "spec".into(),
                may_be_empty: false,
            },
        ];
        config.identity.id_rules = vec![IdRule {
            kind: "spec".into(),
            glob: Some("elsewhere/**/*.md".into()),
            template: "spec-{stem}".into(),
            may_be_empty: false,
        }];
        config.scope.conditional_exclude = vec![
            crate::config::ConditionalExclude {
                parent_glob: "absent/*.md".into(),
                child_glob: "absent/*.notes.md".into(),
                condition: "status_terminal".into(),
                may_be_empty: false,
            },
            crate::config::ConditionalExclude {
                parent_glob: "idle/*.md".into(),
                child_glob: "idle/*.notes.md".into(),
                condition: "status_terminal".into(),
                may_be_empty: true,
            },
        ];

        let paths = vec![PathBuf::from("docs/a.md")];
        let nodes = build_map(vec![node("a", "generic")]);
        let messages = scope_coverage_warnings(&config, &paths, &Default::default(), &nodes);
        assert_eq!(
            messages,
            vec![
                "identity.kind_rules glob \"nowhere/**/*.md\" (kind \"spec\") matched no files"
                    .to_string(),
                "scope.conditional_exclude parent_glob \"absent/*.md\" matched no files, so the \
                 rule drops nothing"
                    .to_string(),
                "scope.conditional_exclude child_glob \"absent/*.notes.md\" matched no files, so \
                 the rule drops nothing"
                    .to_string(),
                "identity.id_rules[0] (kind \"spec\", glob \"elsewhere/**/*.md\") applied to no \
                 node"
                    .to_string(),
            ],
            "an include that may be empty takes no sibling's report with it"
        );
    }

    #[test]
    fn the_config_hash_moves_with_what_a_build_reads_and_nothing_else() {
        // Two wrong projections this rejects. One that carries a disclosure
        // attribute declares every existing graph outdated the moment a
        // project writes down that an area may be idle — a full reparse for
        // a value neither the walk nor the parser can reach. One that drops
        // a membership or resolution field serves a snapshot built under a
        // scope the project no longer has, and `status` calls it current.
        let mut base = Config::default();
        base.kinds.allowed = vec!["generic".into(), "spec".into()];
        base.scope.include = vec!["docs/**/*.md".into()];
        base.identity.kind_rules = vec![KindRule {
            glob: "specs/**/*.md".into(),
            kind: "spec".into(),
            may_be_empty: false,
        }];
        base.identity.id_rules = vec![IdRule {
            kind: "spec".into(),
            glob: Some("specs/**/*.md".into()),
            template: "spec-{stem}".into(),
            may_be_empty: false,
        }];
        // Declared up front rather than pushed by a case: adding the *first*
        // `conditional_exclude` also turns `terminal` and `completion`
        // from `None` to `Some`, so a case that pushed one would move the
        // hash for a neighbour's reason and never exercise the field it
        // names.
        base.scope.conditional_exclude = vec![crate::config::ConditionalExclude {
            parent_glob: "docs/*.md".into(),
            child_glob: "docs/*.notes.md".into(),
            condition: "status_terminal".into(),
            may_be_empty: false,
        }];
        base.statuses.allowed = vec!["active".into(), "archived".into()];
        base.statuses.terminal = vec!["archived".into()];
        base.annotations = vec![crate::config::AnnotationConfig {
            name: "todo".into(),
            pattern: r"\[TODO: (?P<task>[^\]]+)\]".into(),
            key: "task".into(),
            kinds: vec![],
        }];
        base.rules.body_line = vec![crate::config::BodyLineRuleConfig {
            name: "gate".into(),
            pattern: r"^- (?P<gate>[a-z]+)".into(),
            kinds: vec![],
            enums: [("gate".to_string(), vec!["ship".to_string()])].into(),
        }];
        let hash = graph_config_hash(&base);

        for (what, mutate) in [
            (
                "an include pattern's may_be_empty",
                Box::new(|c: &mut Config| c.scope.include[0].may_be_empty = true)
                    as Box<dyn Fn(&mut Config)>,
            ),
            (
                "a kind rule's may_be_empty",
                Box::new(|c: &mut Config| c.identity.kind_rules[0].may_be_empty = true),
            ),
            (
                "an id rule's may_be_empty",
                Box::new(|c: &mut Config| c.identity.id_rules[0].may_be_empty = true),
            ),
            (
                "a conditional_exclude rule's may_be_empty",
                Box::new(|c: &mut Config| c.scope.conditional_exclude[0].may_be_empty = true),
            ),
        ] {
            let mut config = base.clone();
            mutate(&mut config);
            assert_eq!(
                graph_config_hash(&config),
                hash,
                "{what} is read by no build and must not invalidate one"
            );
        }

        for (what, mutate) in [
            (
                "an include glob",
                Box::new(|c: &mut Config| c.scope.include[0].glob = "other/**/*.md".into())
                    as Box<dyn Fn(&mut Config)>,
            ),
            (
                "an exclude glob",
                Box::new(|c: &mut Config| c.scope.exclude.push("docs/x.md".into())),
            ),
            (
                "a pruned directory",
                Box::new(|c: &mut Config| c.scope.prune_dirs.push("vendor".into())),
            ),
            (
                "symlink following",
                Box::new(|c: &mut Config| c.scope.follow_symlinks = true),
            ),
            (
                "a conditional exclude's parent glob",
                Box::new(|c: &mut Config| {
                    c.scope.conditional_exclude[0].parent_glob = "docs/*/SPEC.md".into()
                }),
            ),
            (
                "a conditional exclude's child glob",
                Box::new(|c: &mut Config| {
                    c.scope.conditional_exclude[0].child_glob = "docs/*.log.md".into()
                }),
            ),
            (
                "the terminal vocabulary a conditional exclude consults",
                Box::new(|c: &mut Config| c.statuses.terminal.push("active".into())),
            ),
            // Hashed twice, by both projections, so this pins that a build
            // reads it and not which projection carries it: dropping
            // `ScanConfig`'s copy leaves the verdict right, because
            // `ParseConfig` resolves the same value. The scan's copy earns
            // its place at runtime, where the `conditional_exclude` probe
            // asks it what status a bare document has.
            (
                "the initial status a build resolves through",
                Box::new(|c: &mut Config| c.statuses.initial = Some("archived".into())),
            ),
            (
                "the output directory",
                Box::new(|c: &mut Config| c.output.dir = "_other".into()),
            ),
            (
                "the kinds an annotation is materialised for",
                Box::new(|c: &mut Config| c.annotations[0].kinds = vec!["spec".into()]),
            ),
            (
                "the kinds a body-line match is materialised for",
                Box::new(|c: &mut Config| c.rules.body_line[0].kinds = vec!["spec".into()]),
            ),
            (
                "a kind rule's glob",
                Box::new(|c: &mut Config| c.identity.kind_rules[0].glob = "other/**".into()),
            ),
            (
                "a kind rule's kind",
                Box::new(|c: &mut Config| c.identity.kind_rules[0].kind = "generic".into()),
            ),
            (
                "an id rule's template",
                Box::new(|c: &mut Config| c.identity.id_rules[0].template = "s-{stem}".into()),
            ),
            (
                "an id rule's glob",
                Box::new(|c: &mut Config| c.identity.id_rules[0].glob = None),
            ),
            (
                "an id rule's kind",
                Box::new(|c: &mut Config| c.identity.id_rules[0].kind = "generic".into()),
            ),
        ] {
            let mut config = base.clone();
            mutate(&mut config);
            assert_ne!(
                graph_config_hash(&config),
                hash,
                "{what} decides what a build produces and must invalidate one"
            );
        }
    }

    fn build_map(nodes: Vec<Node>) -> IndexMap<String, Node> {
        let mut m = IndexMap::new();
        for n in nodes {
            m.insert(n.id.clone(), n);
        }
        m
    }

    fn config_with(annotations: Vec<AnnotationConfig>, kinds: Vec<&str>) -> Config {
        Config {
            kinds: KindsConfig {
                allowed: kinds.into_iter().map(String::from).collect(),
            },
            annotations,
            ..Config::default()
        }
    }

    fn raw(pattern: &str, key: &str, line: usize) -> RawAnnotation {
        RawAnnotation {
            name: pattern.into(),
            key: key.into(),
            line,
        }
    }

    fn kind_rule(glob: &str, kind: &str) -> crate::config::KindRule {
        crate::config::KindRule {
            glob: glob.into(),
            kind: kind.into(),
            may_be_empty: false,
        }
    }

    #[test]
    fn unknown_superseded_by_becomes_unresolved_edge() {
        // A typo'd `superseded_by` must surface as an unresolved edge (so
        // `query issues` reports it), never be silently dropped.
        let mut m = node("m", "generic");
        m.superseded_by = Some("ghost".to_string());
        let edges = derive_superseded_by_edges(&[("m".to_string(), m)]);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].source, "m");
        assert_eq!(edges[0].relation, "superseded_by");
        assert!(matches!(
            &edges[0].target,
            crate::model::ResolvedTarget::Unresolved { raw, .. } if raw == "ghost"
        ));
    }

    #[test]
    fn known_superseded_by_becomes_canonical_supersedes_edge() {
        let mut m = node("m", "generic");
        m.superseded_by = Some("y".to_string());
        let y = node("y", "generic");
        let edges = derive_superseded_by_edges(&[("m".to_string(), m), ("y".to_string(), y)]);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].source, "y");
        assert_eq!(edges[0].relation, "supersedes");
        assert_eq!(edges[0].target.id(), Some("m"));
    }

    #[test]
    fn fallback_kind_warns_only_on_slip_through_when_rules_declared() {
        // A classification scheme exists (`specs/**` → spec), but a
        // generic node sits outside it → observable gap.
        let mut config = config_with(vec![], vec!["generic", "spec"]);
        config.identity.kind_rules = vec![kind_rule("specs/**", "spec")];
        let nodes = build_map(vec![node("loose", "generic")]);
        let paths = vec![PathBuf::from("loose.md")];
        let warnings = scope_coverage_warnings(&config, &paths, &Default::default(), &nodes);
        assert!(
            warnings.iter().any(
                |w| w.contains("loose.md") && w.contains("no identity.kind_rules glob matches")
            ),
            "expected slip-through warning, got {warnings:?}"
        );
    }

    #[test]
    fn fallback_kind_silent_when_no_rules_declared() {
        // No kind_rules → classification opted out; generic-everywhere is
        // intentional, so no gap to report.
        let config = config_with(vec![], vec!["generic"]);
        let nodes = build_map(vec![node("loose", "generic")]);
        let paths = vec![PathBuf::from("loose.md")];
        let warnings = scope_coverage_warnings(&config, &paths, &Default::default(), &nodes);
        assert!(
            warnings.is_empty(),
            "expected no warnings, got {warnings:?}"
        );
    }

    #[test]
    fn fallback_kind_silent_when_rule_covers_it() {
        // A generic node whose path is explicitly mapped to generic by a
        // rule is intentional — no warning.
        let mut config = config_with(vec![], vec!["generic"]);
        config.identity.kind_rules = vec![kind_rule("**/*.md", "generic")];
        let nodes = build_map(vec![node("loose", "generic")]);
        let paths = vec![PathBuf::from("loose.md")];
        let warnings = scope_coverage_warnings(&config, &paths, &Default::default(), &nodes);
        assert!(
            warnings.is_empty(),
            "expected no warnings, got {warnings:?}"
        );
    }

    /// Zero files scanned is either a new project or a typo'd `scope.include`
    /// that misses the real docs, and the latter makes every command pass on
    /// an unread corpus. Exactly one warning says so — from the scan, so a
    /// command that scans without building says it too — and the
    /// per-declaration diagnostics stay quiet, because with nothing scanned
    /// each of them would repeat it.
    #[test]
    fn empty_scan_warns_once_so_a_mis_scoped_project_is_not_a_silent_false_pass() {
        let config = config_with(vec![], vec!["generic"]);
        let nodes = build_map(vec![]);
        assert!(scope_coverage_warnings(&config, &[], &Default::default(), &nodes).is_empty());

        let warning = scanner::coverage_warning(&scanner::ScopeScan::default(), "graph")
            .expect("an empty scan is disclosed by the scan itself");
        assert_eq!(warning.code, WarningCode::ScopeCoverage);
        assert!(
            warning.message.contains("scope matched no files"),
            "got {}",
            warning.message
        );
        let evicted = scanner::ScopeScan {
            conditionally_excluded: vec![PathBuf::from("docs/a.notes.md")],
            ..Default::default()
        };
        assert!(
            scanner::coverage_warning(&evicted, "graph").is_none(),
            "a scan whose one file a conditional_exclude dropped read that file"
        );
    }

    #[test]
    fn materialise_empty_input_returns_empty() {
        let nodes = build_map(vec![]);
        let cfg = Config::default();
        assert!(materialise_annotations(&nodes, &[], &cfg).is_empty());
    }

    #[test]
    fn materialise_passes_when_no_kind_filter() {
        let nodes = build_map(vec![node("doc-a", "generic")]);
        let cfg = config_with(
            vec![AnnotationConfig {
                name: "promotes".into(),
                pattern: r"(?P<id>\w+)".into(),
                key: "id".into(),

                kinds: vec![],
            }],
            vec!["generic"],
        );
        let raws = vec![("doc-a".into(), vec![raw("promotes", "spec-x", 5)])];
        let out = materialise_annotations(&nodes, &raws, &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source, "doc-a");
        assert_eq!(out[0].key, "spec-x");
    }

    #[test]
    fn materialise_filters_by_kind_when_filter_set() {
        // Pattern restricted to "learning" — a "generic" doc's match
        // must be dropped. This is the load-bearing self-consistency
        // check: without it, every kind would surface in `query
        // annotations` and the per-pattern semantic would mean nothing.
        let nodes = build_map(vec![node("a", "generic"), node("b", "learning")]);
        let cfg = config_with(
            vec![AnnotationConfig {
                name: "promotes".into(),
                pattern: r"(?P<id>\w+)".into(),
                key: "id".into(),
                kinds: vec!["learning".into()],
            }],
            vec!["generic", "learning"],
        );
        let raws = vec![
            ("a".into(), vec![raw("promotes", "spec-x", 1)]),
            ("b".into(), vec![raw("promotes", "spec-y", 2)]),
        ];
        let out = materialise_annotations(&nodes, &raws, &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source, "b");
    }

    #[test]
    fn materialise_drops_raw_with_pattern_no_longer_in_config() {
        // The cache may still hold a raw match for a `[[annotations]]`
        // block the operator removed from `nodex.toml`. The canonical
        // answer comes from `config + current bodies` — the stale raw
        // must be silently dropped, not surfaced.
        let nodes = build_map(vec![node("a", "generic")]);
        let cfg = config_with(vec![], vec!["generic"]);
        let raws = vec![("a".into(), vec![raw("removed-pattern", "x", 1)])];
        let out = materialise_annotations(&nodes, &raws, &cfg);
        assert!(out.is_empty());
    }

    #[test]
    fn materialise_drops_raw_for_missing_source_node() {
        // A raw entry whose source id never made it into the node map
        // (parse failure, scope exclusion) must not produce a dangling
        // annotation. Defensive guard against partial-state inputs.
        let nodes = build_map(vec![]);
        let cfg = config_with(
            vec![AnnotationConfig {
                name: "promotes".into(),
                pattern: r"(?P<id>\w+)".into(),
                key: "id".into(),

                kinds: vec![],
            }],
            vec!["generic"],
        );
        let raws = vec![("ghost".into(), vec![raw("promotes", "x", 1)])];
        assert!(materialise_annotations(&nodes, &raws, &cfg).is_empty());
    }

    // ─── materialise_body_line_matches ─────────────────────────────────

    fn raw_match(rule: &str, line: usize, captures: &[(&str, &str)]) -> RawBodyLineMatch {
        RawBodyLineMatch {
            name: rule.into(),
            line,
            captures: captures
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        }
    }

    fn body_line_config(blocks: Vec<BodyLineRuleConfig>) -> Config {
        Config {
            kinds: KindsConfig {
                allowed: vec!["spec".into(), "generic".into(), "learning".into()],
            },
            rules: crate::config::RulesConfig {
                body_line: blocks,
                ..Default::default()
            },
            ..Config::default()
        }
    }

    fn block_for(name: &str, kinds: Vec<String>) -> BodyLineRuleConfig {
        let mut enums = BTreeMap::new();
        enums.insert("k".into(), vec!["v".into()]);
        BodyLineRuleConfig {
            name: name.into(),
            pattern: r"(?P<k>\w+)".into(),
            kinds,
            enums,
        }
    }

    #[test]
    fn materialise_body_line_empty_input_returns_empty() {
        let nodes = build_map(vec![]);
        let cfg = body_line_config(vec![block_for("r", vec![])]);
        assert!(materialise_body_line_matches(&nodes, &[], &cfg).is_empty());
    }

    #[test]
    fn materialise_body_line_filters_by_kind() {
        // Block restricted to "spec" — a "generic" doc's match must
        // be dropped. Parallel guarantee to materialise_annotations.
        let nodes = build_map(vec![node("a", "generic"), node("b", "spec")]);
        let cfg = body_line_config(vec![block_for("r", vec!["spec".into()])]);
        let raws = vec![
            ("a".into(), vec![raw_match("r", 1, &[("k", "v")])]),
            ("b".into(), vec![raw_match("r", 2, &[("k", "v")])]),
        ];
        let out = materialise_body_line_matches(&nodes, &raws, &cfg);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source, "b");
    }

    #[test]
    fn materialise_body_line_drops_stale_rule() {
        // A cached raw match for a `[[rules.body_line]]` block the
        // operator removed from `nodex.toml` must not surface — the
        // canonical answer comes from config + current bodies.
        let nodes = build_map(vec![node("a", "generic")]);
        let cfg = body_line_config(vec![]); // no blocks configured
        let raws = vec![("a".into(), vec![raw_match("removed", 1, &[("k", "v")])])];
        assert!(materialise_body_line_matches(&nodes, &raws, &cfg).is_empty());
    }

    #[test]
    fn materialise_body_line_drops_match_for_missing_source() {
        let nodes = build_map(vec![]);
        let cfg = body_line_config(vec![block_for("r", vec![])]);
        let raws = vec![("ghost".into(), vec![raw_match("r", 1, &[("k", "v")])])];
        assert!(materialise_body_line_matches(&nodes, &raws, &cfg).is_empty());
    }

    #[test]
    fn materialise_body_line_output_sorted_by_rule_source_line() {
        let nodes = build_map(vec![node("a", "generic"), node("b", "generic")]);
        let cfg = body_line_config(vec![block_for("alpha", vec![]), block_for("beta", vec![])]);
        let raws = vec![
            (
                "b".into(),
                vec![
                    raw_match("beta", 1, &[("k", "v")]),
                    raw_match("alpha", 5, &[("k", "v")]),
                ],
            ),
            (
                "a".into(),
                vec![
                    raw_match("alpha", 9, &[("k", "v")]),
                    raw_match("alpha", 2, &[("k", "v")]),
                ],
            ),
        ];
        let out = materialise_body_line_matches(&nodes, &raws, &cfg);
        let sig: Vec<(&str, &str, usize)> = out
            .iter()
            .map(|m| (m.name.as_str(), m.source.as_str(), m.line))
            .collect();
        assert_eq!(
            sig,
            vec![
                ("alpha", "a", 2),
                ("alpha", "a", 9),
                ("alpha", "b", 5),
                ("beta", "b", 1),
            ]
        );
    }

    #[test]
    fn materialise_output_sorted_by_pattern_key_source_line() {
        let nodes = build_map(vec![node("a", "generic"), node("b", "generic")]);
        let cfg = config_with(
            vec![
                AnnotationConfig {
                    name: "research".into(),
                    pattern: r"(?P<t>\w+)".into(),
                    key: "t".into(),

                    kinds: vec![],
                },
                AnnotationConfig {
                    name: "promotes".into(),
                    pattern: r"(?P<id>\w+)".into(),
                    key: "id".into(),

                    kinds: vec![],
                },
            ],
            vec!["generic"],
        );
        let raws = vec![
            (
                "b".into(),
                vec![raw("promotes", "k", 9), raw("research", "z", 1)],
            ),
            (
                "a".into(),
                vec![raw("promotes", "k", 5), raw("promotes", "j", 1)],
            ),
        ];
        let out = materialise_annotations(&nodes, &raws, &cfg);
        // Expected order: promotes/j(a,1), promotes/k(a,5), promotes/k(b,9), research/z(b,1).
        let signature: Vec<(&str, &str, &str, usize)> = out
            .iter()
            .map(|a| (a.name.as_str(), a.key.as_str(), a.source.as_str(), a.line))
            .collect();
        assert_eq!(
            signature,
            vec![
                ("promotes", "j", "a", 1),
                ("promotes", "k", "a", 5),
                ("promotes", "k", "b", 9),
                ("research", "z", "b", 1),
            ]
        );
    }

    /// A declaration whose files a terminal parent's `conditional_exclude`
    /// dropped selected them: an include, a kind rule and a child glob that
    /// name only those files are working, not dead config.
    #[test]
    fn a_declaration_whose_files_a_terminal_parent_drops_selected_them() {
        let dir = tempfile::TempDir::new().unwrap();
        let one = dir.path().join("specs/one");
        std::fs::create_dir_all(one.join("tasks")).unwrap();
        std::fs::write(
            one.join("SPEC.md"),
            "---\nid: one\ntitle: One\nstatus: archived\n---\n# One\n",
        )
        .unwrap();
        std::fs::write(
            one.join("tasks/t1.md"),
            "---\nid: t1\ntitle: T1\n---\n# T1\n",
        )
        .unwrap();

        let mut config = Config::default();
        config.kinds.allowed = vec!["generic".into(), "spec".into(), "task".into()];
        config.statuses.allowed = vec!["active".into(), "archived".into()];
        config.statuses.terminal = vec!["archived".into()];
        config.scope.include = vec!["specs/*/SPEC.md".into(), "specs/*/tasks/*.md".into()];
        config.identity.kind_rules = vec![
            kind_rule("specs/*/SPEC.md", "spec"),
            kind_rule("specs/*/tasks/*.md", "task"),
        ];
        config.scope.conditional_exclude = vec![crate::config::ConditionalExclude {
            parent_glob: "specs/*/SPEC.md".into(),
            child_glob: "specs/*/tasks/*.md".into(),
            condition: "status_terminal".into(),
            may_be_empty: false,
        }];

        let outcome = build(dir.path(), &config, true).unwrap();
        assert_eq!(outcome.conditionally_excluded, ["specs/one/tasks/t1.md"]);
        let coverage: Vec<&str> = outcome
            .warnings
            .iter()
            .filter(|w| w.code == WarningCode::ScopeCoverage)
            .map(|w| w.message.as_str())
            .collect();
        assert!(coverage.is_empty(), "{coverage:?}");
    }

    #[test]
    fn malformed_doc_becomes_a_typed_parse_failure_without_halting_the_build() {
        // A whole-document failure (unparseable YAML) never halts the
        // build: the good doc enters the graph, the bad one is recorded
        // as canonical graph data — path, full error chain, and the
        // content digest the cache keys on.
        let dir = tempfile::TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(
            docs.join("good.md"),
            "---\nid: good\ntitle: Good\n---\n# Good\n",
        )
        .unwrap();
        let bad_bytes = "---\nid: [unclosed\n---\n# Bad\n";
        std::fs::write(docs.join("bad.md"), bad_bytes).unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];

        let outcome = build(dir.path(), &config, true).expect("build never halts on one bad doc");
        assert_eq!(outcome.graph.node_count(), 1, "good doc graphed");
        let failures = outcome.graph.parse_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].path, "docs/bad.md");
        assert!(
            failures[0].message.contains("docs/bad.md") && failures[0].message.contains("yaml"),
            "message carries the full chain: {}",
            failures[0].message
        );
        assert_eq!(
            failures[0].content_hash,
            crate::hash::sha256_hex(bad_bytes),
            "the digest matches the bytes the failed parse consumed"
        );
        assert!(
            !outcome
                .warnings
                .iter()
                .any(|w| w.message.contains("bad.md")),
            "the drop is typed data, not a warning string: {:?}",
            outcome.warnings
        );

        // A warm rebuild reports the same failure (failed docs are never
        // cached) and keeps the good doc served from the cache.
        let warm = build(dir.path(), &config, false).expect("warm build");
        assert_eq!(warm.graph.parse_failures().len(), 1);
        assert_eq!(warm.stats.cached, 1, "good doc served from cache");
    }

    #[test]
    fn non_utf8_doc_becomes_a_typed_parse_failure_with_its_byte_digest() {
        // An in-scope file the read seam cannot deliver as text is
        // exactly as unbuildable as one whose YAML fails: a typed
        // ParseFailure carrying the digest of the raw bytes — never a
        // warning string, never a silent vanish.
        let dir = tempfile::TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(
            docs.join("good.md"),
            "---\nid: good\ntitle: Good\n---\n# Good\n",
        )
        .unwrap();
        let raw_bytes: &[u8] = &[0xFF, 0xFE, 0x01, 0x02];
        std::fs::write(docs.join("raw.md"), raw_bytes).unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];

        let outcome = build(dir.path(), &config, true).expect("build never halts on one bad doc");
        assert_eq!(outcome.graph.node_count(), 1, "good doc graphed");
        let failures = outcome.graph.parse_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].path, "docs/raw.md");
        assert!(
            failures[0].message.contains("docs/raw.md") && failures[0].message.contains("utf-8"),
            "message names the file and the cause: {}",
            failures[0].message
        );
        assert_eq!(
            failures[0].content_hash,
            crate::hash::sha256_hex(raw_bytes),
            "the digest covers the raw bytes the read delivered"
        );
        assert!(
            !outcome
                .warnings
                .iter()
                .any(|w| w.message.contains("raw.md")),
            "the failure is typed data, not a warning string: {:?}",
            outcome.warnings
        );

        // The recorded failure feeds every downstream channel like a
        // YAML failure: an Error-severity `parse_failure` violation…
        let report = crate::rules::check(
            &outcome.graph,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(dir.path()),
            &crate::history::ProjectHistory::of(&config, dir.path()).unwrap(),
            crate::rules::Since::None,
            None,
            crate::test_today(),
        )
        .unwrap();
        assert!(
            report
                .violations
                .iter()
                .any(|v| v.rule_id == "parse_failure" && v.path.as_deref() == Some("docs/raw.md")),
            "{:?}",
            report.violations
        );
        // …and covered-but-unbuildable for the divergence probe (never
        // membership divergence a rebuild could not clear).
        let outcome = crate::status::compute_divergence(
            &outcome.graph,
            &config,
            dir.path(),
            crate::status::DivergenceProbe::Content,
        )
        .expect("probe");
        assert!(
            outcome.divergence.added_paths.is_empty(),
            "a recorded failure is covered, not added: {outcome:?}"
        );
        assert_eq!(outcome.divergence.changed_paths, Some(vec![]));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_doc_becomes_a_typed_parse_failure_with_the_empty_sentinel_hash() {
        // A hard I/O failure (permissions) delivers no bytes at all —
        // the read seam records a typed ParseFailure whose message is
        // the io error chain and whose content_hash is the empty-string
        // sentinel: no sha256 renders empty, so the status content
        // probe can never confirm `current` for a file the build could
        // not read, even one that is later readable and empty.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(
            docs.join("good.md"),
            "---\nid: good\ntitle: Good\n---\n# Good\n",
        )
        .unwrap();
        let blocked = docs.join("blocked.md");
        std::fs::write(&blocked, "---\nid: blocked\n---\n# Blocked\n").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];

        let outcome = build(dir.path(), &config, true).expect("build never halts on one bad doc");
        assert_eq!(outcome.graph.node_count(), 1, "good doc graphed");
        let failures = outcome.graph.parse_failures();
        assert_eq!(failures.len(), 1, "exactly one failure: {failures:?}");
        assert_eq!(failures[0].path, "docs/blocked.md");
        assert!(
            failures[0].message.contains("io error at docs/blocked.md")
                && failures[0].message.contains("os error"),
            "message is the io error chain: {}",
            failures[0].message
        );
        assert_eq!(
            failures[0].content_hash, "",
            "no bytes to hash — the empty-string sentinel, never a real digest"
        );
        assert!(
            !outcome
                .warnings
                .iter()
                .any(|w| w.message.contains("blocked.md")),
            "the failure is typed data, not a warning string: {:?}",
            outcome.warnings
        );

        // The recorded failure feeds check as a node-less Error-severity
        // parse_failure violation…
        let report = crate::rules::check(
            &outcome.graph,
            &config,
            crate::builder::scanner::ProjectFiles::working_tree(dir.path()),
            &crate::history::ProjectHistory::of(&config, dir.path()).unwrap(),
            crate::rules::Since::None,
            None,
            crate::test_today(),
        )
        .unwrap();
        assert!(
            report.violations.iter().any(|v| {
                v.rule_id == "parse_failure"
                    && v.node_id.is_none()
                    && v.path.as_deref() == Some("docs/blocked.md")
            }),
            "{:?}",
            report.violations
        );

        // …and the content probe can never confirm `current` for it:
        // still-unreadable reads as changed, and so does a later
        // readable-and-empty file — sha256("") is a real digest, the
        // sentinel is not.
        let changed_while_blocked = crate::status::compute_divergence(
            &outcome.graph,
            &config,
            dir.path(),
            crate::status::DivergenceProbe::Content,
        )
        .expect("probe")
        .divergence
        .changed_paths
        .expect("content probe measures");
        assert!(
            changed_while_blocked.contains(&"docs/blocked.md".to_string()),
            "unreadable now ⇒ unconfirmable: {changed_while_blocked:?}"
        );

        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&blocked, "").unwrap();
        let changed_when_empty = crate::status::compute_divergence(
            &outcome.graph,
            &config,
            dir.path(),
            crate::status::DivergenceProbe::Content,
        )
        .expect("probe")
        .divergence
        .changed_paths
        .expect("content probe measures");
        assert!(
            changed_when_empty.contains(&"docs/blocked.md".to_string()),
            "an unreadable-at-build file must never read current: {changed_when_empty:?}"
        );
    }

    #[test]
    fn build_records_provenance_meta_on_the_graph() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];

        let outcome = build(dir.path(), &config, true).expect("build");
        let meta = outcome.graph.meta();
        assert_eq!(meta.nodex_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            meta.config_hash,
            graph_config_hash(&config),
            "the recorded hash is the graph-shaping config hash"
        );
    }

    #[test]
    fn graph_config_hash_ignores_check_only_config_and_tracks_membership() {
        // Check-only tuning (similarity / detection / schema) never perturbs
        // the hash — a snapshot must not read stale for config the
        // graph's content never consumed. Membership surface (scope)
        // always does. `statuses.terminal` participates only when a
        // conditional_exclude rule exists to consult it.
        let baseline = Config::default();
        let mut tuned = Config::default();
        tuned.search.weights.title_exact = 0.9;
        tuned.detection.stale_days = Some(7);
        tuned.schema.required = vec!["created".into()];
        assert_eq!(graph_config_hash(&baseline), graph_config_hash(&tuned));

        let mut scoped = Config::default();
        scoped.scope.include = vec!["docs/**/*.md".into()];
        assert_ne!(graph_config_hash(&baseline), graph_config_hash(&scoped));

        let mut terminal_only = Config::default();
        terminal_only.statuses.terminal = vec!["archived".into()];
        assert_eq!(
            graph_config_hash(&baseline),
            graph_config_hash(&terminal_only),
            "terminal retuning is invisible without a conditional_exclude"
        );

        let with_rule = |terminal: Vec<String>| {
            let mut c = Config::default();
            c.statuses.allowed = vec!["active".into(), "archived".into()];
            c.statuses.terminal = terminal;
            c.scope.conditional_exclude = vec![crate::config::ConditionalExclude {
                parent_glob: "specs/*/spec.md".into(),
                child_glob: "specs/**/tasks/**".into(),
                condition: "status_terminal".into(),
                may_be_empty: false,
            }];
            c
        };
        assert_ne!(
            graph_config_hash(&with_rule(vec![])),
            graph_config_hash(&with_rule(vec!["archived".into()])),
            "with a conditional_exclude, the consulted terminal set is hashed"
        );
    }

    #[test]
    fn config_hash_changes_when_id_rules_reordered() {
        let mut config1 = Config::default();
        let mut config2 = Config::default();

        // Add two id_rules
        config1.identity.id_rules = vec![
            crate::config::IdRule {
                kind: "adr".into(),
                glob: Some("docs/decisions/*.md".into()),
                template: "adr-{stem}".into(),
                may_be_empty: false,
            },
            crate::config::IdRule {
                kind: "*".into(),
                glob: None,
                template: "{kind}-{stem}".into(),
                may_be_empty: false,
            },
        ];

        // config2 has same rules but reversed order
        config2.identity.id_rules = vec![
            crate::config::IdRule {
                kind: "*".into(),
                glob: None,
                template: "{kind}-{stem}".into(),
                may_be_empty: false,
            },
            crate::config::IdRule {
                kind: "adr".into(),
                glob: Some("docs/decisions/*.md".into()),
                template: "adr-{stem}".into(),
                may_be_empty: false,
            },
        ];

        let hash1 = crate::parser::ParseConfig::new(&config1).cache_key();
        let hash2 = crate::parser::ParseConfig::new(&config2).cache_key();

        assert_ne!(hash1, hash2, "id_rules reordering must change config hash");
    }

    #[test]
    fn config_hash_same_when_kind_rules_reordered_but_same_semantics() {
        let mut config1 = Config::default();
        let mut config2 = Config::default();

        // Both have same kind_rules in same order
        config1.identity.kind_rules = vec![crate::config::KindRule {
            glob: "docs/decisions/*.md".into(),
            kind: "adr".into(),
            may_be_empty: false,
        }];
        config2.identity.kind_rules = config1.identity.kind_rules.clone();

        let hash1 = crate::parser::ParseConfig::new(&config1).cache_key();
        let hash2 = crate::parser::ParseConfig::new(&config2).cache_key();

        assert_eq!(hash1, hash2, "identical semantics must have same hash");
    }

    #[test]
    fn config_hash_changes_when_annotations_reordered() {
        let mut config1 = Config::default();
        let mut config2 = Config::default();

        config1.annotations = vec![
            crate::config::AnnotationConfig {
                name: "todo".into(),
                pattern: "TODO:(.*)".into(),
                key: "message".into(),
                kinds: vec![],
            },
            crate::config::AnnotationConfig {
                name: "fixme".into(),
                pattern: "FIXME:(.*)".into(),
                key: "message".into(),
                kinds: vec![],
            },
        ];

        config2.annotations = vec![
            config1.annotations[1].clone(),
            config1.annotations[0].clone(),
        ];

        let hash1 = crate::parser::ParseConfig::new(&config1).cache_key();
        let hash2 = crate::parser::ParseConfig::new(&config2).cache_key();

        assert_ne!(
            hash1, hash2,
            "annotation reordering must change hash (order is critical for materialisation)"
        );
    }

    #[test]
    fn config_hash_changes_when_link_patterns_reordered() {
        let mut config1 = Config::default();
        let mut config2 = Config::default();

        config1.parser.link_patterns = vec![
            crate::config::LinkPattern {
                relation: "implements".into(),
                pattern: "SPEC:(.*)".into(),
                code_spans: false,
            },
            crate::config::LinkPattern {
                relation: "cites".into(),
                pattern: "@cite(.*)".into(),
                code_spans: false,
            },
        ];

        config2.parser.link_patterns = vec![
            config1.parser.link_patterns[1].clone(),
            config1.parser.link_patterns[0].clone(),
        ];

        let hash1 = crate::parser::ParseConfig::new(&config1).cache_key();
        let hash2 = crate::parser::ParseConfig::new(&config2).cache_key();

        assert_ne!(
            hash1, hash2,
            "link_pattern reordering must change hash (first match wins in extraction)"
        );
    }

    #[test]
    fn config_hash_ignores_parse_irrelevant_config() {
        // The cache stores per-document *parse* output. Config that only
        // steers query ranking or validation — similarity /
        // detection weights and thresholds — never changes a parsed
        // node, so tuning it must NOT invalidate the whole cache. This
        // is the precision the hand-rolled hash lacked: it folded every
        // config field in and forced a full reparse on a one-line weight
        // tweak.
        let baseline = Config::default();
        let mut tuned = Config::default();
        tuned.search.weights.title_exact = 0.9;
        tuned.similarity.default_limit = 99;
        tuned.detection.stale_days = Some(7);

        assert_eq!(
            crate::parser::ParseConfig::new(&baseline).cache_key(),
            crate::parser::ParseConfig::new(&tuned).cache_key(),
            "parse-irrelevant config must not change the cache key"
        );
    }

    #[test]
    fn config_hash_changes_when_status_fallback_changes() {
        // A document declaring no status takes one from config
        // (`initial_status`), so the status-fallback inputs are a
        // genuine parse dependency. Changing `statuses.initial` must
        // invalidate the cache or a cached node keeps a stale default.
        let mut config1 = Config::default();
        let mut config2 = Config::default();
        config1.statuses.initial = Some("draft".into());
        config2.statuses.initial = Some("active".into());

        assert_ne!(
            crate::parser::ParseConfig::new(&config1).cache_key(),
            crate::parser::ParseConfig::new(&config2).cache_key(),
            "status-fallback change must change the cache key"
        );
    }

    #[test]
    fn config_hash_follows_where_a_flow_starts_and_ignores_how_it_moves() {
        // A flow moves where a document declaring no status starts only
        // through an entry point that differs from the global one, for the
        // kinds it governs; its transitions are judged at check time only.
        let key = |flow: Option<(&[&str], Option<&str>, &str)>| {
            let mut config = Config::default();
            config.statuses.initial = Some("active".into());
            config.statuses.flow = flow
                .map(|(kinds, initial, to)| crate::config::StatusFlowConfig {
                    kinds: kinds.iter().map(|kind| kind.to_string()).collect(),
                    initial: initial.map(str::to_string),
                    transitions: [("active".to_string(), vec![to.to_string()])].into(),
                })
                .into_iter()
                .collect();
            crate::parser::ParseConfig::new(&config).cache_key()
        };
        let base = key(Some((&[], Some("draft"), "archived")));
        assert_eq!(
            base,
            key(Some((&[], Some("draft"), "paused"))),
            "transitions"
        );
        assert_ne!(
            base,
            key(Some((&[], Some("paused"), "archived"))),
            "entry point"
        );
        assert_ne!(
            base,
            key(Some((&["generic"], Some("draft"), "archived"))),
            "scope, kinds outside the vocabulary included"
        );
        assert_eq!(
            key(Some((&["generic", "spec"], Some("draft"), "archived"))),
            key(Some((&["spec", "generic"], Some("draft"), "archived"))),
            "the scope is a set"
        );
        let unflowed = key(None);
        for (kinds, initial) in [
            (&[][..], None),
            (&["generic"][..], None),
            (&[][..], Some("active")),
            (&["generic"][..], Some("active")),
        ] {
            assert_eq!(
                unflowed,
                key(Some((kinds, initial, "archived"))),
                "a flow starting where the global does moves no answer: {kinds:?} {initial:?}"
            );
        }
    }

    #[test]
    fn config_hash_ignores_terminal_statuses() {
        // `statuses.terminal` is a pure check-time / lifecycle concern —
        // parsing reads only the resolved initial status. Editing it must
        // NOT bust the build cache; ParseConfig stores the resolved
        // `&str`, so the key cannot depend on `terminal` by construction.
        let baseline = Config::default();
        let mut retuned = Config::default();
        retuned.statuses.terminal = vec!["archived".into()];

        assert_eq!(
            crate::parser::ParseConfig::new(&baseline).cache_key(),
            crate::parser::ParseConfig::new(&retuned).cache_key(),
            "a terminal-status edit must not invalidate the parse cache"
        );
    }
}
