//! Rules a project judges with programs of its own (`[[rules.external]]`).
//!
//! The protocol, version [`PROTOCOL`]: nodex writes one JSON request to the
//! program's stdin and reads one JSON answer from its stdout.
//!
//! ```json
//! {"protocol": 1, "rule": "external/<name>", "tree": "/abs/dir",
//!  "documents": [{"id": "…", "path": "docs/a.md", "kind": "…", "status": "…",
//!                 "title": "…", "content": "…", "frontmatter": {"tags": ["x"]},
//!                 "references": [{"relation": "references", "target": "b.md",
//!                                 "location": {"type": "body", "start_line": 8, "end_line": 8},
//!                                 "id": "b"}],
//!                 "change": "changed",
//!                 "before": {"path": "docs/a.md", "kind": "…", "status": "…",
//!                            "title": "…", "content": "…", "frontmatter": {}}}],
//!  "removed": [{"id": "…", "path": "docs/c.md", "kind": "…", "status": "…",
//!               "title": "…", "content": "…", "frontmatter": {}}]}
//! ```
//!
//! `documents` are the graphed documents of the block's `kinds`, and
//! `content` is the text the pass judges — a proposal's bytes under
//! `check --content` or a write gate, the index's under `check --staged` —
//! so the program reads documents from the request, never from disk. `tree`
//! is the directory the documents a proposal leaves alone are read from:
//! the index's checkout under `check --staged`, the ref's checkout in the
//! pass `check --since <ref> --introduced` judges the ref with, and otherwise
//! the project as it stands, which does not hold what a proposal changes.
//!
//! The rest of a document is what the built-in rules read of it, so a program
//! parses no YAML, resolves no link and runs no git to answer as they do.
//! `frontmatter` holds its fields as nodex reads them. `references` are its
//! authored references, by the relation it authored them under: `id` is the
//! document one resolved to, and `cause` why one resolved to none. `change` is how the document stands against the
//! project the pass is compared with, the one the locks judge against:
//! `added`, `changed` (its text or its path differs, and `before` is what that
//! project holds) or `unchanged`. `removed` are the documents of those kinds
//! that project holds and this one does not. Without a project to compare with
//! there is no `change` and no `removed`, and a program that judges changes
//! counts the document `unjudged`.
//!
//! ```json
//! {"protocol": 1, "unjudged": 0,
//!  "findings": [{"id": "…", "message": "…", "line": 3, "data": {}}]}
//! ```
//!
//! A finding names a document it was given by `id`, or none for a finding
//! about the project. `data` is what the finding is: the gates pair a
//! proposal's findings with the standing ones by rule, document and `data`,
//! so `message` and `line` can move with the text without a write reading
//! them as introduced. `unjudged` counts the documents the program could
//! not judge; the rest are the rule's `subjects`.
//!
//! The program runs in the project's directory in the operator's working
//! tree, so a staged check judges the index's bytes with the tools the
//! operator has installed. A program that fails to start, exits other than
//! zero, or answers outside the protocol refuses the command
//! ([`Error::ExternalRule`]): a rule that could not judge never passes.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::detail::{Evidence, ViolationDetails};
use super::{Rule, RuleContext, RuleRun, RuleSource, Severity, SubjectUnit, Violation};
use crate::builder::scanner::ProjectFiles;
use crate::config::{Config, ExternalRuleConfig};
use crate::diff::Touched;
use crate::error::{Error, Result};
use crate::model::edge::SUPERSEDED_BY_RELATION;
use crate::model::{Graph, Node, ReferenceLocation, ResolvedTarget, UnresolvedCause};

/// The protocol version a request carries and an answer must repeat.
pub const PROTOCOL: u32 = 1;

/// Characters of a failed program's stderr a refusal quotes, from its end.
const STDERR_TAIL: usize = 2000;

/// One `[[rules.external]]` block. It reads what its program answered from
/// [`RuleContext::external`], asked before the pass ran.
pub struct ExternalRule {
    config: ExternalRuleConfig,
    qualified_id: String,
}

impl ExternalRule {
    pub fn new(config: ExternalRuleConfig) -> Self {
        let qualified_id = qualified_id(&config.name);
        Self {
            config,
            qualified_id,
        }
    }
}

fn qualified_id(name: &str) -> String {
    format!("external/{name}")
}

impl Rule for ExternalRule {
    fn id(&self) -> &str {
        &self.qualified_id
    }

    fn severity(&self) -> Severity {
        self.config.severity
    }

    fn declares_severity(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "External rule: the declared program judges the documents of its kinds"
    }

    fn source(&self) -> RuleSource {
        RuleSource::Config
    }

    fn params(&self, _config: &Config) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("command".into(), json!(self.config.command));
        m.insert("kinds".into(), json!(self.config.kinds));
        m.insert("protocol".into(), json!(PROTOCOL));
        m
    }

    fn subject_unit(&self) -> SubjectUnit {
        SubjectUnit::Nodes
    }

    fn check(&self, ctx: &RuleContext<'_>) -> RuleRun {
        ctx.external.answer_for(&self.qualified_id)
    }

    fn reads_a_baseline(&self) -> bool {
        true
    }

    /// Every finding: nodex cannot tell which documents, or which other
    /// files, decided what a program found, so a range that touched none of
    /// them is never known to have left a finding alone.
    fn touched_by(&self, _ctx: &RuleContext<'_>, _since: &Touched, _violation: &Violation) -> bool {
        true
    }
}

/// What each external rule's program answered for one pass. Asked before
/// any rule runs, because it is the one reading of a pass that can fail,
/// and a failure has to refuse the command rather than reach a verdict.
pub struct ExternalAnswers(BTreeMap<String, Answered>);

struct Answered {
    subjects: usize,
    unjudged: usize,
    violations: Vec<Violation>,
}

impl ExternalAnswers {
    /// A pass that runs no external rule.
    pub const fn none() -> Self {
        Self(BTreeMap::new())
    }

    /// Ask the program of every external rule among `rules` about the
    /// documents of its kinds `graph` holds, as `files` reads them, beside
    /// what `prior` holds of each, and those `prior` holds and `graph` does
    /// not. A rule whose kinds select no document of either guards nothing, and
    /// its program is not run.
    pub(crate) fn ask(
        rules: &[Box<dyn Rule>],
        graph: &Graph,
        config: &Config,
        files: ProjectFiles<'_>,
        prior: Option<&PriorDocuments>,
    ) -> Result<Self> {
        let mut answers = BTreeMap::new();
        let mut references = None;
        for block in &config.rules.external {
            let id = qualified_id(&block.name);
            if !rules.iter().any(|rule| rule.id() == id) {
                continue;
            }
            let documents: Vec<&Node> = graph
                .nodes()
                .values()
                .filter(|node| node.matches_kinds(&block.kinds))
                .collect();
            let removed = prior.map(|prior| prior.removed_from(graph, &block.kinds));
            let answered = if documents.is_empty() && removed.as_ref().is_none_or(Vec::is_empty) {
                Answered {
                    subjects: 0,
                    unjudged: 0,
                    violations: Vec::new(),
                }
            } else {
                let references =
                    references.get_or_insert_with(|| authored_references(graph, config, files));
                let sent = files
                    .graphed_texts(&documents, config.scope.follow_symlinks)?
                    .into_iter()
                    .zip(&documents)
                    .map(|(content, node)| {
                        let read = Reading::of(node, content);
                        let (change, before) = match prior {
                            Some(prior) => {
                                let (change, before) = prior.against(&node.id, &read);
                                (Some(change), before)
                            }
                            None => (None, None),
                        };
                        Document {
                            id: &node.id,
                            read,
                            references: references
                                .get(node.id.as_str())
                                .cloned()
                                .unwrap_or_default(),
                            change,
                            before,
                        }
                    })
                    .collect();
                ask(block, &id, sent, removed, files)?
            };
            answers.insert(id, answered);
        }
        Ok(Self(answers))
    }

    fn answer_for(&self, id: &str) -> RuleRun {
        let answered = self
            .0
            .get(id)
            .expect("a pass asks every external rule it runs before running it");
        RuleRun {
            subjects: answered.subjects,
            unjudged: answered.unjudged,
            violations: answered.violations.clone(),
        }
    }
}

#[derive(Serialize)]
struct Request<'a> {
    protocol: u32,
    rule: &'a str,
    tree: String,
    documents: Vec<Document<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed: Option<Vec<Removed<'a>>>,
}

#[derive(Serialize)]
struct Document<'a> {
    id: &'a str,
    #[serde(flatten)]
    read: Reading,
    references: Vec<AuthoredReference<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change: Option<Change>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<&'a Reading>,
}

/// A document the project a pass is compared with holds and the judged one
/// does not.
#[derive(Serialize)]
struct Removed<'a> {
    id: &'a str,
    #[serde(flatten)]
    read: &'a Reading,
}

/// A document as one project holds it.
#[derive(Debug, PartialEq, Serialize)]
struct Reading {
    path: String,
    kind: String,
    status: String,
    title: String,
    content: String,
    frontmatter: Map<String, Value>,
}

impl Reading {
    fn of(node: &Node, content: String) -> Self {
        let mut frontmatter = crate::diff::frontmatter_fields(node);
        frontmatter.retain(|field, _| match field.as_str() {
            "title" | "kind" => false,
            // Every node holds one, and `false` is what leaving it out says.
            "orphan_ok" => node.orphan_ok,
            _ => !super::schema::is_field_missing(node, field),
        });
        Self {
            path: crate::path_guard::forward_string(&node.path),
            kind: node.kind.to_string(),
            status: node.status.to_string(),
            title: node.title.clone(),
            content,
            frontmatter,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Change {
    Added,
    Changed,
    Unchanged,
}

#[derive(Clone, Serialize)]
struct AuthoredReference<'a> {
    relation: &'a str,
    /// As the document spells it.
    target: &'a str,
    location: &'a ReferenceLocation,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<UnresolvedCause>,
}

/// Every reference `graph` carries, by the document that wrote it, frontmatter
/// first and then by line. A `superseded_by` is graphed as the successor's edge,
/// and is handed back to its author.
fn authored_references<'a>(
    graph: &'a Graph,
    config: &Config,
    files: ProjectFiles<'_>,
) -> HashMap<&'a str, Vec<AuthoredReference<'a>>> {
    let mut authored: HashMap<&str, Vec<AuthoredReference<'_>>> = HashMap::new();
    for edge in graph.edges() {
        let (id, cause) = match &edge.target {
            ResolvedTarget::Resolved { id } => (Some(id.as_str()), None),
            ResolvedTarget::Unresolved { raw, cause } => {
                let source = graph.node(&edge.source);
                let (_, cause) = crate::query::issues::refine_unresolved(
                    edge, raw, *cause, source, config, files,
                );
                (None, Some(cause))
            }
        };
        for reference in &edge.references {
            let (relation, id) = match reference.source == edge.source {
                true => (edge.relation.as_str(), id),
                false => (SUPERSEDED_BY_RELATION, Some(edge.source.as_str())),
            };
            authored
                .entry(&reference.source)
                .or_default()
                .push(AuthoredReference {
                    relation,
                    target: &reference.target,
                    location: &reference.location,
                    id,
                    cause,
                });
        }
    }
    for references in authored.values_mut() {
        references.sort_by_key(|reference| match reference.location {
            ReferenceLocation::Frontmatter { field } => (0, field.as_str()),
            ReferenceLocation::Body { start_line, .. } => (*start_line, ""),
        });
    }
    authored
}

/// The documents of the project a pass is compared with, as external rules are
/// handed them, by id. Read while that project's files are on disk: a ref's are
/// checked out only for as long as it takes to graph them.
#[derive(Debug, Default)]
pub struct PriorDocuments(BTreeMap<String, Reading>);

impl PriorDocuments {
    /// Every document of `graph`, from the `files` it was built of, whatever
    /// its kind: one a rule judges now may have been of another. A project that
    /// declares no external rule reads none.
    pub fn read(config: &Config, graph: &Graph, files: ProjectFiles<'_>) -> Result<Self> {
        if config.rules.external.is_empty() {
            return Ok(Self::default());
        }
        let documents: Vec<&Node> = graph.nodes().values().collect();
        let texts = files.graphed_texts(&documents, config.scope.follow_symlinks)?;
        Ok(Self(
            documents
                .into_iter()
                .zip(texts)
                .map(|(node, content)| (node.id.clone(), Reading::of(node, content)))
                .collect(),
        ))
    }

    /// The documents of `kinds` this holds and `graph` does not. One whose file
    /// no longer parses is still there, and is reported as that.
    fn removed_from(&self, graph: &Graph, kinds: &[String]) -> Vec<Removed<'_>> {
        let unparsed = |path: &str| graph.parse_failures().iter().any(|f| f.path == path);
        (self.0.iter())
            .filter(|(id, read)| {
                crate::model::kind_allowed(kinds, &read.kind)
                    && graph.node(id).is_none()
                    && !unparsed(&read.path)
            })
            .map(|(id, read)| Removed { id, read })
            .collect()
    }

    /// How the document `id`, now `read`, stands against what this holds of it,
    /// and that where the two differ. Compared as a program is handed them, so a
    /// checkout that converts line endings changes nothing.
    fn against(&self, id: &str, read: &Reading) -> (Change, Option<&Reading>) {
        match self.0.get(id) {
            None => (Change::Added, None),
            Some(prior) if prior == read => (Change::Unchanged, None),
            Some(prior) => (Change::Changed, Some(prior)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    protocol: u32,
    #[serde(default)]
    unjudged: usize,
    #[serde(default)]
    findings: Vec<Finding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    #[serde(default)]
    id: Option<String>,
    message: String,
    #[serde(default)]
    line: Option<usize>,
    #[serde(default)]
    data: Map<String, Value>,
}

fn ask(
    block: &ExternalRuleConfig,
    id: &str,
    documents: Vec<Document<'_>>,
    removed: Option<Vec<Removed<'_>>>,
    files: ProjectFiles<'_>,
) -> Result<Answered> {
    let tree = std::path::absolute(files.root()).map_err(|source| Error::Io {
        path: files.root().to_path_buf(),
        source,
    })?;
    let given: BTreeMap<String, String> = (documents.iter())
        .map(|document| (document.id, &document.read))
        .chain((removed.iter().flatten()).map(|removed| (removed.id, removed.read)))
        .map(|(id, read)| (id.to_string(), read.path.clone()))
        .collect();
    let request = serde_json::to_vec(&Request {
        protocol: PROTOCOL,
        rule: id,
        tree: tree.to_string_lossy().into_owned(),
        documents,
        removed,
    })
    .map_err(|e| Error::Internal(format!("external rule request did not encode: {e}")))?;
    let failed = |reason: String| Error::ExternalRule {
        rule: id.to_string(),
        reason,
    };
    let output = run(&block.command, files.work_tree(), &request).map_err(failed)?;
    let refused = |reason: String| failed(format!("{reason}{}", stderr_note(&output.stderr)));
    let answer: Answer = serde_json::from_slice(&output.stdout)
        .map_err(|e| refused(format!("its answer is not protocol {PROTOCOL}: {e}")))?;
    judge(answer, id, block.severity, &given).map_err(refused)
}

/// Run `command` in `work_tree` with `request` on its stdin, returning what
/// it wrote once it exits cleanly.
fn run(
    command: &[String],
    work_tree: &Path,
    request: &[u8],
) -> std::result::Result<std::process::Output, String> {
    let (program, args) = command
        .split_first()
        .expect("load refuses an external rule without a program");
    let path = Path::new(program);
    let resolved = if path.components().count() > 1 {
        work_tree.join(path)
    } else {
        path.to_path_buf()
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "an external rule runs the program its block declares, which is never git"
    )]
    let mut child = std::process::Command::new(resolved)
        .args(args)
        .current_dir(work_tree)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program:?} did not start: {e}"))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // Written beside the wait: a program that answers before it has read the
    // whole request would otherwise fill its stdout pipe while nodex is still
    // blocked filling its stdin.
    let (written, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(request));
        let output = child.wait_with_output();
        (
            writer.join().expect("the stdin writer does not panic"),
            output,
        )
    });
    let output = output.map_err(|e| format!("{program:?} could not be waited on: {e}"))?;
    if !output.status.success() {
        let how = match output.status.code() {
            Some(code) => format!("exited with status {code}"),
            None => "was stopped by a signal".to_string(),
        };
        return Err(format!("{program:?} {how}{}", stderr_note(&output.stderr)));
    }
    // A program may answer without reading every document it was handed.
    if let Err(e) = written
        && e.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(format!(
            "{program:?} could not be handed the documents: {e}"
        ));
    }
    Ok(output)
}

fn stderr_note(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let start = text
        .char_indices()
        .rev()
        .nth(STDERR_TAIL - 1)
        .map_or(0, |(at, _)| at);
    format!("; stderr: {}", &text[start..])
}

/// Read `answer` as findings on the documents `given`, each id with its path,
/// refusing anything the protocol does not let a program say.
fn judge(
    answer: Answer,
    id: &str,
    severity: Severity,
    given: &BTreeMap<String, String>,
) -> std::result::Result<Answered, String> {
    if answer.protocol != PROTOCOL {
        return Err(format!(
            "it answered protocol {}, and this nodex speaks protocol {PROTOCOL}",
            answer.protocol
        ));
    }
    if answer.unjudged > given.len() {
        return Err(format!(
            "it counted {} documents unjudged of the {} it was given",
            answer.unjudged,
            given.len()
        ));
    }
    let subjects = given.len() - answer.unjudged;
    if subjects == 0 && !answer.findings.is_empty() {
        return Err(
            "it reported findings while counting every document it was given unjudged".to_string(),
        );
    }
    let mut violations = Vec::with_capacity(answer.findings.len());
    for finding in answer.findings {
        if finding.message.trim().is_empty() {
            return Err("it reported a finding with no message".to_string());
        }
        let path = match &finding.id {
            Some(subject) => Some(given.get(subject).ok_or_else(|| {
                format!(
                    "it reported a finding on {subject:?}, which is not among the documents it \
                     was given"
                )
            })?),
            None => None,
        };
        match (finding.line, path) {
            (Some(0), _) => {
                return Err("it reported a finding at line 0; lines are one-based".to_string());
            }
            (Some(_), None) => {
                return Err("it reported a line for a finding that names no document".to_string());
            }
            _ => {}
        }
        violations.push(Violation::new(
            id,
            severity,
            finding.id,
            path.cloned(),
            ViolationDetails::External {
                message: Evidence(finding.message),
                line: Evidence(finding.line),
                data: finding.data,
            },
        ));
    }
    Ok(Answered {
        subjects,
        unjudged: answer.unjudged,
        violations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(ids: &[&str]) -> BTreeMap<String, String> {
        (ids.iter())
            .map(|id| (id.to_string(), format!("docs/{id}.md")))
            .collect()
    }

    fn answer(json: &str) -> Answer {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_finding_is_identified_by_its_document_and_data_not_its_wording() {
        let documents = given(&["a"]);
        let read = |json: &str| {
            judge(answer(json), "external/x", Severity::Error, &documents)
                .unwrap()
                .violations
        };
        let before = read(
            r#"{"protocol": 1, "findings": [
                {"id": "a", "message": "word \"foo\" at line 3", "line": 3, "data": {"word": "foo"}}]}"#,
        );
        let moved = read(
            r#"{"protocol": 1, "findings": [
                {"id": "a", "message": "word \"foo\" at line 4", "line": 4, "data": {"word": "foo"}}]}"#,
        );
        let other = read(
            r#"{"protocol": 1, "findings": [
                {"id": "a", "message": "word \"bar\"", "data": {"word": "bar"}}]}"#,
        );
        assert_eq!(before[0].path.as_deref(), Some("docs/a.md"));
        assert_eq!(before[0].message, "line 3: word \"foo\" at line 3");
        assert!(super::super::introduced_violations(moved, &before).is_empty());
        assert_eq!(super::super::introduced_violations(other, &before).len(), 1);
    }

    #[test]
    fn the_subjects_are_the_documents_the_program_judged() {
        let answered = judge(
            answer(r#"{"protocol": 1, "unjudged": 1}"#),
            "external/x",
            Severity::Error,
            &given(&["a", "b"]),
        )
        .unwrap();
        assert_eq!((answered.subjects, answered.unjudged), (1, 1));
    }

    #[test]
    fn an_answer_outside_the_protocol_is_refused_naming_what_it_said() {
        let documents = given(&["a"]);
        for (json, refusal) in [
            (r#"{"protocol": 2}"#, "protocol 2"),
            (
                r#"{"protocol": 1, "unjudged": 2}"#,
                "2 documents unjudged of the 1",
            ),
            (
                r#"{"protocol": 1, "unjudged": 1, "findings": [{"message": "m"}]}"#,
                "counting every document it was given unjudged",
            ),
            (
                r#"{"protocol": 1, "findings": [{"id": "b", "message": "m"}]}"#,
                "\"b\", which is not among",
            ),
            (
                r#"{"protocol": 1, "findings": [{"message": " "}]}"#,
                "no message",
            ),
            (
                r#"{"protocol": 1, "findings": [{"id": "a", "message": "m", "line": 0}]}"#,
                "line 0",
            ),
            (
                r#"{"protocol": 1, "findings": [{"message": "m", "line": 2}]}"#,
                "names no document",
            ),
        ] {
            let Err(reason) = judge(answer(json), "external/x", Severity::Error, &documents) else {
                panic!("{json} was accepted");
            };
            assert!(reason.contains(refusal), "{json}: {reason}");
        }
        assert!(
            serde_json::from_str::<Answer>(r#"{"protocol": 1, "finding": []}"#).is_err(),
            "a misspelt key is refused rather than read as no findings"
        );
    }
}
