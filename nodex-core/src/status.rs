//! Whether the `graph.json` the last build wrote still says what the project
//! says: [`compute_status`] behind `nodex status`, which classifies the file
//! into one of five machine-coded states and par-hashes the corpus against
//! the per-node `content_hash` the build recorded.
//!
//! No command answers from the file. A query graphs the working tree
//! ([`crate::builder::read`]); the file is for a consumer that reads it.
//!
//! Coverage is nodes ∪ [`Graph::parse_failures`]: a path the build saw
//! but could not parse is *covered* by the snapshot — it never counts
//! as membership divergence, because a rebuild alone cannot clear it.
//! `check`'s `parse_failure` rule owns that signal; `nodex status`
//! surfaces the same paths distinctly as [`StatusReport::unbuildable_paths`].

use rayon::prelude::*;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::config::Config;
use crate::error::Result;
use crate::model::Graph;
use crate::model::graph::SCHEMA_VERSION;

/// Machine-coded state of the project's graph snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GraphState {
    /// No `graph.json` exists — the project has never been built.
    Absent,
    /// The file exists but cannot be read as a graph (invalid JSON or
    /// invalid shape); [`StatusReport::unreadable_reason`] carries the cause.
    Unreadable,
    /// The recorded `schema_version` differs from this binary's
    /// [`SCHEMA_VERSION`]; `nodex build` rewrites it.
    SchemaMismatch,
    /// The snapshot parsed but diverges from the working tree (content,
    /// membership, or graph-shaping config).
    Outdated,
    /// The snapshot faithfully reflects the working tree under the
    /// current config.
    Current,
}

/// `nodex status` payload: the snapshot's state plus everything needed
/// to act on it without a second probe.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StatusReport {
    pub state: GraphState,
    /// Root-relative snapshot location (`<output.dir>/graph.json`).
    pub graph_path: String,
    /// The schema version this binary reads and writes.
    pub supported_schema_version: u32,
    /// The schema version the snapshot records — absent when no
    /// readable version probe exists (`absent` / unparseable file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_schema_version: Option<u32>,
    /// The nodex version that produced the snapshot. A binary upgrade
    /// flags the snapshot `outdated` (the config hash carries a version
    /// salt, mirroring the cache policy); this field names the cause.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_nodex_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable_reason: Option<String>,
    /// In-scope paths the snapshot recorded as parse failures. They are
    /// covered by the snapshot — never membership divergence, so they
    /// cannot hold `state` at `outdated` — and the remedy is fixing the
    /// document, not a rebuild: `check`'s `parse_failure` rule reds the
    /// same paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbuildable_paths: Vec<String>,
    /// Present exactly when `state` is `outdated`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub divergence: Option<SnapshotDivergence>,
}

impl StatusReport {
    fn new(state: GraphState, graph_path: String) -> Self {
        Self {
            state,
            graph_path,
            supported_schema_version: SCHEMA_VERSION,
            snapshot_schema_version: None,
            snapshot_nodex_version: None,
            unreadable_reason: None,
            unbuildable_paths: Vec::new(),
            divergence: None,
        }
    }
}

/// Exact delta between a snapshot and the working tree.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SnapshotDivergence {
    /// The graph-shaping config surface (`builder::graph_config_hash`)
    /// no longer matches the recorded `meta.config_hash`. Also true
    /// after a binary upgrade (the hash carries the version salt).
    pub config_changed: bool,
    /// In-scope paths the snapshot does not cover.
    pub added_paths: Vec<String>,
    /// Covered paths no longer in scope on disk.
    pub removed_paths: Vec<String>,
    /// Covered paths whose current bytes hash differently from the
    /// recorded `content_hash`.
    pub changed_paths: Vec<String>,
}

impl SnapshotDivergence {
    fn is_divergent(&self) -> bool {
        self.config_changed
            || !self.added_paths.is_empty()
            || !self.removed_paths.is_empty()
            || !self.changed_paths.is_empty()
    }
}

/// Diff a snapshot against the working tree, and hand back the scan it was
/// diffed over. Membership is computed from the single scope authority
/// (`scanner::scan_scope`) against the snapshot's coverage — nodes ∪ recorded
/// parse failures. An unreadable covered file counts as changed: the snapshot
/// cannot be confirmed faithful for it. The same holds from the other side: a
/// hard-I/O parse failure records the empty-string sentinel hash, which no
/// byte digest equals, so a file the *build* could not read also never
/// confirms `current` — even if it is readable (or empty) at probe time.
pub(crate) fn diverge(
    graph: &Graph,
    config: &Config,
    root: &Path,
) -> Result<(SnapshotDivergence, crate::builder::scanner::ScopeScan)> {
    let scan = crate::builder::scanner::scan_scope(root, config)?;
    let scanned: BTreeSet<String> = scan
        .paths
        .iter()
        .map(|p| crate::path_guard::forward_string(p))
        .collect();

    // Coverage = nodes ∪ recorded parse failures, each carrying the
    // content digest the build saw. A recorded failure is covered: the
    // snapshot honestly states "seen, unbuildable", and only a byte
    // change (or its removal) makes the snapshot stale for that path.
    let mut covered: BTreeMap<String, &str> = BTreeMap::new();
    for node in graph.nodes().values() {
        covered.insert(
            crate::path_guard::forward_string(&node.path),
            node.content_hash.as_str(),
        );
    }
    for failure in graph.parse_failures() {
        covered.insert(failure.path.clone(), failure.content_hash.as_str());
    }

    let added_paths: Vec<String> = scanned
        .iter()
        .filter(|p| !covered.contains_key(*p))
        .cloned()
        .collect();
    let removed_paths: Vec<String> = covered
        .keys()
        .filter(|p| !scanned.contains(*p))
        .cloned()
        .collect();
    let config_changed = graph.meta().config_hash != crate::builder::graph_config_hash(config);

    let intersecting: Vec<(&String, &&str)> = covered
        .iter()
        .filter(|(path, _)| scanned.contains(*path))
        .collect();
    let mut changed_paths: Vec<String> = intersecting
        .par_iter()
        .filter(|(path, recorded)| {
            std::fs::read(root.join(Path::new(path)))
                .map_or(true, |bytes| crate::hash::sha256_hex(&bytes) != **recorded)
        })
        .map(|(path, _)| (*path).clone())
        .collect();
    changed_paths.sort();

    Ok((
        SnapshotDivergence {
            config_changed,
            added_paths,
            removed_paths,
            changed_paths,
        },
        scan,
    ))
}

#[derive(serde::Deserialize)]
struct SnapshotHeader {
    schema_version: u32,
    #[serde(default)]
    meta: serde_json::Value,
}

impl SnapshotHeader {
    fn parse(content: &str) -> serde_json::Result<Self> {
        struct HeaderVisitor;

        impl<'de> serde::de::Visitor<'de> for HeaderVisitor {
            type Value = SnapshotHeader;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a graph snapshot JSON object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                serde::Deserialize::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }

        let mut deserializer = serde_json::Deserializer::from_str(content);
        let header = serde::Deserializer::deserialize_map(&mut deserializer, HeaderVisitor)?;
        deserializer.end()?;
        Ok(header)
    }
}

/// Probe `<output.dir>/graph.json` and classify it into one of the five
/// [`GraphState`]s, running the full content probe on a readable
/// snapshot. A probe, not a gate: every reachable file state is a
/// successful report (the `query issues` precedent) — only a broken
/// `nodex.toml` or a scope-walk failure is an `Err`.
pub fn compute_status(root: &Path, config: &Config) -> Result<(StatusReport, Vec<crate::Warning>)> {
    let rel_path = format!(
        "{}/{}",
        config.output.dir.trim_end_matches('/'),
        crate::output::GRAPH_FILE
    );
    let graph_path = root
        .join(&config.output.dir)
        .join(crate::output::GRAPH_FILE);

    let content = match std::fs::read_to_string(&graph_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((StatusReport::new(GraphState::Absent, rel_path), Vec::new()));
        }
        Err(e) => {
            let mut report = StatusReport::new(GraphState::Unreadable, rel_path);
            report.unreadable_reason = Some(format!("io error: {e}"));
            return Ok((report, Vec::new()));
        }
    };

    let probe = match SnapshotHeader::parse(&content) {
        Ok(probe) => probe,
        Err(e) => {
            let mut report = StatusReport::new(GraphState::Unreadable, rel_path);
            report.unreadable_reason = Some(e.to_string());
            return Ok((report, Vec::new()));
        }
    };
    if probe.schema_version != SCHEMA_VERSION {
        let mut report = StatusReport::new(GraphState::SchemaMismatch, rel_path);
        report.snapshot_schema_version = Some(probe.schema_version);
        report.snapshot_nodex_version = probe
            .meta
            .get("nodex_version")
            .and_then(serde_json::Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        return Ok((report, Vec::new()));
    }

    let graph: Graph = match serde_json::from_str(&content) {
        Ok(graph) => graph,
        Err(e) => {
            let mut report = StatusReport::new(GraphState::Unreadable, rel_path);
            report.snapshot_schema_version = Some(probe.schema_version);
            report.unreadable_reason = Some(e.to_string());
            return Ok((report, Vec::new()));
        }
    };

    let (divergence, scan) = diverge(&graph, config, root)?;
    let state = if divergence.is_divergent() {
        GraphState::Outdated
    } else {
        GraphState::Current
    };
    let mut report = StatusReport::new(state, rel_path);
    report.snapshot_schema_version = Some(probe.schema_version);
    report.snapshot_nodex_version = Some(graph.meta().nodex_version.clone());
    report.unbuildable_paths = graph
        .parse_failures()
        .iter()
        .map(|f| f.path.clone())
        .collect();
    if divergence.is_divergent() {
        report.divergence = Some(divergence);
    }
    // `current` over a project the scan never reached is the state this probe
    // cannot express: a snapshot of nothing matches a working tree of nothing
    // exactly, and every gate reading `state` alone would call that healthy.
    // The same holds for what the walk declined to cross — faithful to a
    // corpus that never held what lies behind it.
    let mut warnings = Vec::new();
    if graph.corpus() == crate::error::Corpus::Empty {
        warnings.extend(crate::builder::scanner::coverage_warning(
            &scan,
            "report on",
        ));
    }
    warnings.extend(scan.unread_warnings("report on"));
    Ok((report, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use tempfile::TempDir;

    fn project_with(docs: &[(&str, &str)]) -> (TempDir, Config) {
        let dir = TempDir::new().unwrap();
        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];
        for (rel, content) in docs {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        (dir, config)
    }

    fn write_snapshot(root: &Path, config: &Config, graph: &Graph) {
        let out_dir = root.join(&config.output.dir);
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::write(
            out_dir.join("graph.json"),
            crate::output::json::render_graph_json(graph),
        )
        .unwrap();
    }

    fn build_and_snapshot(root: &Path, config: &Config) -> Graph {
        let outcome = crate::builder::build(root, config, true).expect("build");
        write_snapshot(root, config, &outcome.graph);
        outcome.graph
    }

    const DOC_A: (&str, &str) = ("docs/a.md", "---\nid: doc-a\ntitle: A\n---\n# A\n");

    #[test]
    fn compute_status_reports_absent_without_snapshot() {
        let (dir, config) = project_with(&[DOC_A]);
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Absent);
        assert_eq!(report.graph_path, "_index/graph.json");
        assert!(report.snapshot_schema_version.is_none());
        assert!(report.divergence.is_none());
    }

    #[test]
    fn compute_status_reports_unreadable_on_corrupt_json() {
        let (dir, config) = project_with(&[DOC_A]);
        std::fs::create_dir_all(dir.path().join("_index")).unwrap();
        std::fs::write(dir.path().join("_index/graph.json"), "not json").unwrap();
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Unreadable);
        assert!(report.unreadable_reason.is_some());
    }

    #[test]
    fn compute_status_reports_schema_mismatch_with_recorded_version() {
        // The version pre-probe classifies an old snapshot as its own
        // state — never blurred into an unreadable-shape error.
        let (dir, config) = project_with(&[DOC_A]);
        std::fs::create_dir_all(dir.path().join("_index")).unwrap();
        std::fs::write(
            dir.path().join("_index/graph.json"),
            r#"{"schema_version": 1, "nodes": {}, "edges": []}"#,
        )
        .unwrap();
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::SchemaMismatch);
        assert_eq!(report.snapshot_schema_version, Some(1));
        assert_eq!(report.supported_schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn version_probe_tolerates_foreign_meta_shapes() {
        // `schema_version` alone discriminates; a snapshot whose `meta`
        // shape this binary does not recognise still classifies as
        // `schema_mismatch` — the probe must not be failed into
        // `unreadable` by the very field a different version reshaped.
        let (dir, config) = project_with(&[DOC_A]);
        std::fs::create_dir_all(dir.path().join("_index")).unwrap();
        std::fs::write(
            dir.path().join("_index/graph.json"),
            r#"{"schema_version": 99, "meta": {"nodex_version": 42, "extra": [1]}, "nodes": {}}"#,
        )
        .unwrap();
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::SchemaMismatch);
        assert_eq!(report.snapshot_schema_version, Some(99));
        assert_eq!(
            report.snapshot_nodex_version, None,
            "a non-string nodex_version is simply absent, never a failure"
        );
    }

    #[test]
    fn compute_status_reports_current_on_pristine_snapshot() {
        let (dir, config) = project_with(&[DOC_A]);
        build_and_snapshot(dir.path(), &config);
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Current);
        assert_eq!(report.snapshot_schema_version, Some(SCHEMA_VERSION));
        assert_eq!(
            report.snapshot_nodex_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert!(report.divergence.is_none());
    }

    /// A snapshot of nothing matches a working tree of nothing exactly, so
    /// fidelity is the only thing the probe can report and emptiness the only
    /// thing it cannot — and `state: "current"` is what a gate reads.
    #[test]
    fn a_snapshot_that_matches_an_empty_working_tree_says_it_read_nothing() {
        let (dir, mut config) = project_with(&[DOC_A]);
        config.scope.include = vec!["nowhere/**/*.md".into()];
        build_and_snapshot(dir.path(), &config);

        let (report, warnings) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Current);
        assert!(
            warnings
                .iter()
                .any(|w| w.code == crate::WarningCode::ScopeCoverage),
            "a `current` over an unread corpus must say so: {warnings:?}"
        );
    }

    /// A boundary the walk declined to cross bounds what any answer can
    /// contain, and the snapshot is faithful to a corpus that never held what
    /// lies behind it — so fidelity is exactly what fails to state it.
    #[cfg(unix)]
    #[test]
    fn a_boundary_the_walk_did_not_cross_is_stated_on_the_snapshot_plane() {
        let (dir, config) = project_with(&[DOC_A]);
        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("hidden.md"), DOC_A.1).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("docs/vault")).unwrap();
        build_and_snapshot(dir.path(), &config);

        let (_, warnings) = compute_status(dir.path(), &config).unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.message.contains("were not descended")),
            "{warnings:?}"
        );
    }

    /// The remedy a missed lookup states has to be one that can succeed.
    /// Over a project governing nothing, no correction to the id resolves, and
    /// `NOT_FOUND` alone sends the caller to try another id forever — the one
    /// place the disclosure cannot ride a warning, because an error envelope
    /// carries none.
    #[test]
    fn a_lookup_that_misses_names_what_the_project_held() {
        let (dir, mut config) = project_with(&[DOC_A]);
        let populated = crate::builder::build(dir.path(), &config, true)
            .unwrap()
            .graph;
        assert_eq!(
            populated.require_node("nope").unwrap_err().to_string(),
            "missing node: id \"nope\""
        );
        assert_eq!(
            populated
                .require_node("./docs/a.md")
                .unwrap_err()
                .to_string(),
            "missing node: id \"./docs/a.md\" — that is the path of the document \"doc-a\""
        );

        config.scope.include = vec!["nowhere/**/*.md".into()];
        let empty = crate::builder::build(dir.path(), &config, true)
            .unwrap()
            .graph;
        let message = empty.require_node("nope").unwrap_err().to_string();
        assert!(
            message.contains("governs no documents") && message.contains("[scope]"),
            "an empty corpus names the scope, not the id: {message}"
        );
    }

    #[test]
    fn compute_status_reports_outdated_with_changed_paths_on_edit() {
        let (dir, config) = project_with(&[DOC_A]);
        build_and_snapshot(dir.path(), &config);
        std::fs::write(
            dir.path().join("docs/a.md"),
            "---\nid: doc-a\ntitle: A\n---\n# A\n\nedited\n",
        )
        .unwrap();
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Outdated);
        let divergence = report.divergence.expect("outdated carries the delta");
        assert_eq!(divergence.changed_paths, vec!["docs/a.md".to_string()]);
        assert!(divergence.added_paths.is_empty());
        assert!(!divergence.config_changed);
    }

    #[test]
    fn compute_status_flags_graph_shaping_config_change() {
        let (dir, mut config) = project_with(&[DOC_A]);
        build_and_snapshot(dir.path(), &config);
        config.identity.kind_rules = vec![crate::config::KindRule {
            glob: "docs/**".into(),
            kind: "generic".into(),
            may_be_empty: false,
        }];
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Outdated);
        assert!(report.divergence.unwrap().config_changed);
    }

    #[test]
    fn divergence_reports_added_and_removed_paths_exactly() {
        let (dir, config) = project_with(&[DOC_A]);
        let graph = build_and_snapshot(dir.path(), &config);
        std::fs::write(dir.path().join("docs/new.md"), "# New\n").unwrap();
        std::fs::remove_file(dir.path().join("docs/a.md")).unwrap();
        let (divergence, _) = diverge(&graph, &config, dir.path()).unwrap();
        assert_eq!(divergence.added_paths, vec!["docs/new.md".to_string()]);
        assert_eq!(divergence.removed_paths, vec!["docs/a.md".to_string()]);
        assert!(divergence.is_divergent());
    }

    #[test]
    fn byte_level_rewrite_counts_as_changed() {
        // The probe hashes raw bytes — the same digest the build
        // records — so a covered file rewritten with bytes that are not
        // even valid UTF-8 still compares against its recorded hash and
        // reports changed.
        let (dir, config) = project_with(&[DOC_A]);
        let graph = build_and_snapshot(dir.path(), &config);
        std::fs::write(dir.path().join("docs/a.md"), [0xFF, 0xFE, 0x01]).unwrap();
        let (divergence, _) = diverge(&graph, &config, dir.path()).unwrap();
        assert_eq!(divergence.changed_paths, vec!["docs/a.md".to_string()]);
    }

    #[test]
    fn recorded_non_utf8_failure_with_unchanged_bytes_is_current() {
        // A non-UTF-8 in-scope file is covered-but-unbuildable: the
        // snapshot records its byte digest, so unchanged bytes read
        // `current` (a rebuild could change nothing) and the path
        // surfaces as unbuildable, never as membership divergence.
        let (dir, config) = project_with(&[DOC_A]);
        let raw_bytes: &[u8] = &[0xFF, 0xFE, 0x01, 0x02];
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/raw.md"), raw_bytes).unwrap();
        let graph = build_and_snapshot(dir.path(), &config);
        assert_eq!(graph.parse_failures().len(), 1, "fixture failed to fail");

        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Current);
        assert_eq!(report.unbuildable_paths, vec!["docs/raw.md".to_string()]);

        // Different broken bytes: the recorded digest distinguishes
        // them, and a rebuild genuinely refreshes the record.
        std::fs::write(dir.path().join("docs/raw.md"), [0xFF, 0xFE, 0x09]).unwrap();
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Outdated);
        assert_eq!(
            report.divergence.unwrap().changed_paths,
            vec!["docs/raw.md".to_string()]
        );
    }

    #[test]
    fn recorded_parse_failure_is_covered_not_divergent() {
        // Coverage = nodes ∪ parse_failures: a faithfully-built snapshot
        // with an unbuildable doc is CURRENT — `check`'s parse_failure
        // rule owns the breakage signal, and status surfaces the path
        // distinctly instead of claiming a staleness a rebuild could
        // never clear.
        let (dir, config) =
            project_with(&[DOC_A, ("docs/bad.md", "---\nid: [unclosed\n---\n# Bad\n")]);
        let graph = build_and_snapshot(dir.path(), &config);
        assert_eq!(graph.parse_failures().len(), 1, "fixture failed to fail");

        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Current);
        assert_eq!(report.unbuildable_paths, vec!["docs/bad.md".to_string()]);
    }

    #[test]
    fn changed_parse_failure_bytes_flag_outdated() {
        // Same broken doc, new bytes: the recorded failure's
        // content_hash distinguishes "same broken bytes" (current) from
        // "changed since build" (outdated) — a rebuild genuinely
        // refreshes the record, so the remedy holds.
        let (dir, config) =
            project_with(&[DOC_A, ("docs/bad.md", "---\nid: [unclosed\n---\n# Bad\n")]);
        build_and_snapshot(dir.path(), &config);
        std::fs::write(
            dir.path().join("docs/bad.md"),
            "---\nid: [still-unclosed\n---\n# Bad v2\n",
        )
        .unwrap();
        let (report, _) = compute_status(dir.path(), &config).unwrap();
        assert_eq!(report.state, GraphState::Outdated);
        assert_eq!(
            report.divergence.unwrap().changed_paths,
            vec!["docs/bad.md".to_string()]
        );
    }

    #[test]
    fn the_schema_is_checked_before_a_foreign_payload_is_decoded() {
        let (dir, config) = project_with(&[DOC_A]);
        let graph_path = dir.path().join(&config.output.dir).join("graph.json");
        std::fs::create_dir_all(graph_path.parent().unwrap()).unwrap();

        for version in [SCHEMA_VERSION - 1, SCHEMA_VERSION + 1] {
            for payload in [
                r#""nodes": {}, "edges": [{"source": "doc-a", "reference": null}]"#,
                r#""nodes": [], "edges": {}, "meta": [42]"#,
            ] {
                for content in [
                    format!(r#"{{"schema_version": {version}, {payload}}}"#),
                    format!(r#"{{{payload}, "schema_version": {version}}}"#),
                ] {
                    std::fs::write(&graph_path, &content).unwrap();
                    let (report, _) = compute_status(dir.path(), &config).unwrap();
                    assert_eq!(report.state, GraphState::SchemaMismatch);
                    assert_eq!(report.snapshot_schema_version, Some(version));
                }
            }
        }
    }

    #[test]
    fn corruption_is_not_a_schema_mismatch() {
        let (dir, config) = project_with(&[DOC_A]);
        let graph_path = dir.path().join(&config.output.dir).join("graph.json");
        std::fs::create_dir_all(graph_path.parent().unwrap()).unwrap();

        for content in [
            "not json".to_string(),
            "[]".to_string(),
            "[15]".to_string(),
            "[15, {}]".to_string(),
            r#"{"nodes": {}, "edges": []}"#.to_string(),
            r#"{"schema_version": "15"}"#.to_string(),
            r#"{"schema_version": -1}"#.to_string(),
            r#"{"schema_version": 4294967296}"#.to_string(),
            r#"{"schema_version": 15, "schema_version": 16}"#.to_string(),
            r#"{"schema_version": 15, "edges": ["#.to_string(),
            r#"{"schema_version": 15} null"#.to_string(),
            format!(
                r#"{{"schema_version": {SCHEMA_VERSION}, "nodes": {{}}, "edges": [{{"source": "doc-a", "reference": null}}]}}"#
            ),
        ] {
            std::fs::write(&graph_path, &content).unwrap();
            let (report, _) = compute_status(dir.path(), &config).unwrap();
            assert_eq!(report.state, GraphState::Unreadable, "{content}");
        }
    }
}
