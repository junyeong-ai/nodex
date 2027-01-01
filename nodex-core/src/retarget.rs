//! Repointing references by resolved document identity.
//!
//! Frontmatter relations and parsed body references, including Markdown paths,
//! are rewritten through the resolver. Prose mentions are outside this surface.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::config::{Config, ParserConfig, RepointPolicy};
use crate::error::Result;
use crate::model::Node;
use crate::parser::editor::FrontmatterEditor;
use crate::parser::frontmatter::split_frontmatter;
use crate::reference_rewrite::{relations_naming, rewrite_references};
use crate::rules::superseded_reference::OnRecord;

/// Built-in list-valued ID fields; project fields carry their own policy.
/// A narrower set than [`crate::model::edge::ID_RESOLVED_RELATIONS`] by
/// design: `superseded_by` is a scalar, edited separately below.
const LIST_RELATION_FIELDS: [&str; 3] = ["supersedes", "implements", "related"];

/// What a retarget did to one document: the rewritten content when it
/// changed, every body reference it had a replacement for and could not
/// write, and what goes on naming the predecessor because it should.
///
/// Frontmatter relation fields carry no spelling of their own — an id
/// field holds the id — so there is nothing there a rewrite can fail to
/// respell, and everything [`Self::refused`] reports comes from the body.
#[derive(Debug, Default)]
pub struct Retargeted {
    pub content: Option<String>,
    pub refused: Vec<String>,
    pub kept: BTreeMap<KeptBecause, KeptSites>,
}

/// Why a reference to the predecessor is no reference to move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeptBecause {
    /// The successor holds it, and would come to name itself.
    Successor,
    /// Its field declares `retarget = "keep"`.
    Declared,
    /// It says what was so when it was written.
    OnRecord(OnRecord),
}

/// Where a document goes on naming the predecessor: the frontmatter fields by
/// name, and how many places in its body.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KeptSites {
    pub fields: Vec<String>,
    pub body_references: usize,
}

impl KeptSites {
    /// An id field holds one reference, and each body reference is one.
    pub fn len(&self) -> usize {
        self.fields.len() + self.body_references
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Rewrite every reference to `old_id` in `content` so it names `new_id`.
///
/// Covers built-in ID fields, declared fields with `retarget = "repoint"`,
/// and body references (Markdown paths, wikilinks and configured patterns).
/// What [`KeptBecause`] names is left as it is and reported, but for one: the
/// successor's own `supersedes: [old]`, which is what makes it the successor
/// and would be in the report of every succession there is.
pub fn retarget_document(
    content: &str,
    node: &Node,
    old_id: &str,
    new_id: &str,
    bound: &crate::builder::resolver::Bindings,
    config: &Config,
) -> Result<Retargeted> {
    // Operate on the same canonical form the builder parsed (BOM stripped,
    // CRLF → LF), so `split_frontmatter` — which only recognizes `---\n` —
    // and the body scan agree with the node's parsed fields. A CRLF or
    // BOM-prefixed document would otherwise fail to split and the
    // frontmatter edit below would have nothing to act on.
    let canonical = crate::parser::frontmatter::canonicalize(content);
    let content = canonical.as_ref();
    let source_dir = node.path.parent().unwrap_or_else(|| Path::new(""));
    let parser = &config.parser;
    let unreadable = |source| crate::error::Error::Parse {
        path: node.path.clone(),
        source,
    };

    let because = |relation: &str| match node.id == new_id {
        true => Some(KeptBecause::Successor),
        false => OnRecord::of(config, node, relation).map(KeptBecause::OnRecord),
    };
    let mut kept: BTreeMap<KeptBecause, KeptSites> = BTreeMap::new();
    let mut edits: Vec<(&str, Vec<Edit<'_>>)> = Vec::new();
    for field in relation_fields(parser) {
        let values = node.relation_values(field.name).unwrap_or_default();
        if !values.iter().any(|value| value == old_id) {
            continue;
        }
        let declared = (field.policy == RepointPolicy::Keep).then_some(KeptBecause::Declared);
        match because(field.relation).or(declared) {
            Some(KeptBecause::Successor) if field.name == "supersedes" => {}
            Some(why) => kept.entry(why).or_default().fields.push(field.name.into()),
            None => edits.push((field.name, replace_dedup(values, old_id, new_id))),
        }
    }
    if node.superseded_by.as_deref() == Some(old_id) {
        let why = because("superseded_by").expect("a succession is on record");
        let sites = kept.entry(why).or_default();
        sites.fields.push("superseded_by".into());
    }
    for why in relations_naming(content, old_id, source_dir, bound, parser)
        .map_err(unreadable)?
        .iter()
        .filter_map(|relation| because(relation))
    {
        kept.entry(why).or_default().body_references += 1;
    }

    let body = rewrite_references(
        content,
        old_id,
        new_id,
        source_dir,
        bound,
        parser,
        |relation| because(relation).is_some(),
    )
    .map_err(unreadable)?;
    let mut rewritten = body.content;
    if !edits.is_empty() {
        // Body rewriting leaves frontmatter untouched, so the frontmatter of
        // whatever content it left is the one to edit.
        let working = rewritten.unwrap_or_else(|| content.to_string());
        let (yaml, body) = split_frontmatter(&working).map_err(unreadable)?;
        let yaml = yaml.expect("node with relation frontmatter has a frontmatter block");
        let mut editor = FrontmatterEditor::parse(yaml, &node.path)?;
        for (field, values) in &edits {
            editor.edit_list(field, values);
        }
        rewritten = Some(format!("---\n{}---\n{body}", editor.render()));
    }
    Ok(Retargeted {
        content: rewritten,
        refused: body.refused,
        kept,
    })
}

/// A frontmatter field holding ids, with the relation it declares.
struct RelationField<'a> {
    name: &'a str,
    relation: &'a str,
    policy: RepointPolicy,
}

fn relation_fields(parser: &ParserConfig) -> impl Iterator<Item = RelationField<'_>> {
    LIST_RELATION_FIELDS
        .into_iter()
        .map(|field| RelationField {
            name: field,
            relation: field,
            policy: RepointPolicy::Repoint,
        })
        .chain(
            parser
                .frontmatter_relations
                .iter()
                .map(|entry| RelationField {
                    name: entry.field.as_str(),
                    relation: entry.relation(),
                    policy: entry.retarget,
                }),
        )
}

/// A value a list holds and what it becomes, `None` dropping it.
type Edit<'a> = (&'a str, Option<&'a str>);

/// Each of `values` with what it becomes: `new_id` for `old_id`, and nothing for
/// a duplicate, since the successor may already be referenced alongside the
/// predecessor.
fn replace_dedup<'a>(values: &'a [String], old_id: &str, new_id: &'a str) -> Vec<Edit<'a>> {
    let mut seen = BTreeSet::new();
    (values.iter().map(String::as_str))
        .map(|held| {
            let becomes = if held == old_id { new_id } else { held };
            (held, seen.insert(becomes).then_some(becomes))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::resolver::Bindings;

    /// The world a scope makes, each document's id being its own path.
    fn bound_of(paths: &BTreeSet<String>) -> Bindings {
        Bindings::of(
            paths
                .iter()
                .map(|path| (Path::new(path.as_str()), path.as_str())),
        )
    }
    use crate::model::{Kind, Status};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn node(id: &str) -> Node {
        Node {
            id: id.into(),
            path: PathBuf::from(format!("docs/{id}.md")),
            title: id.into(),
            kind: Kind::new("generic"),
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
            body_start_line: 1,
            content_hash: String::new(),
            parse_issues: vec![],
            inferred_fields: vec![],
        }
    }

    fn project() -> Config {
        Config::default()
    }

    /// A parser that reads `[[wikilink]]`, so the body carries id
    /// references at all.
    fn wikilink_project() -> Config {
        let mut config = Config::default();
        config.parser.wikilink_enabled = true;
        config
    }

    #[test]
    fn rewrites_related_field_value() {
        let mut n = node("doc");
        n.related = vec!["spec-old".into(), "other".into()];
        let content = "---\nid: doc\nrelated: [spec-old, other]\n---\n# Doc\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &bound_of(&BTreeSet::new()),
            &project(),
        )
        .unwrap()
        .content
        .expect("changed");
        assert!(out.contains("spec-new"), "out: {out}");
        assert!(!out.contains("spec-old"), "out: {out}");
        assert!(out.contains("other"), "unrelated value preserved: {out}");
    }

    /// A third document's succession, whatever a retired one says and what a
    /// kind or a relation the project lists cites were so when written: each
    /// stays and is named, while a claim beside them moves.
    #[test]
    fn what_is_on_record_stays_and_is_named() {
        let mut config = wikilink_project();
        config.statuses.terminal = vec!["retired".into()];
        config.detection.superseded_reference_ok_kinds = vec!["log".into()];
        config.detection.superseded_reference_ok_relations = vec!["implements".into()];
        let kept = |node: Node, content: &str| {
            let bound = Bindings::of([
                (Path::new("old.md"), "spec-old"),
                (Path::new("new.md"), "spec-new"),
            ]);
            retarget_document(content, &node, "spec-old", "spec-new", &bound, &config).unwrap()
        };
        let sites = |fields: &[&str], body_references| KeptSites {
            fields: fields.iter().map(|field| (*field).to_string()).collect(),
            body_references,
        };

        let mut older = node("older");
        older.superseded_by = Some("spec-old".into());
        older.related = vec!["spec-old".into()];
        older.implements = vec!["spec-old".into()];
        let out = kept(
            older,
            "---\nsuperseded_by: spec-old\nrelated: [spec-old]\nimplements: [spec-old]\n---\n\
             [[spec-old]]\n",
        );
        let written = out.content.expect("the claims move");
        assert!(written.contains("superseded_by: spec-old\n"), "{written}");
        assert!(written.contains("implements: [spec-old]\n"), "{written}");
        assert!(written.ends_with("[[spec-new]]\n"), "{written}");
        assert_eq!(written.matches("spec-new").count(), 2, "{written}");
        assert_eq!(
            out.kept,
            BTreeMap::from([
                (
                    KeptBecause::OnRecord(OnRecord::Succession),
                    sites(&["superseded_by"], 0)
                ),
                (
                    KeptBecause::OnRecord(OnRecord::Relation),
                    sites(&["implements"], 0)
                ),
            ])
        );

        for (status, kind, why) in [
            ("retired", "generic", OnRecord::Terminal),
            ("active", "log", OnRecord::Kind),
        ] {
            let mut record = node("record");
            record.status = Status::new(status);
            record.kind = Kind::new(kind);
            record.related = vec!["spec-old".into()];
            let out = kept(record, "---\nrelated: [spec-old]\n---\n[[spec-old]]\n");
            assert_eq!(out.content, None);
            assert_eq!(
                out.kept,
                BTreeMap::from([(KeptBecause::OnRecord(why), sites(&["related"], 1))])
            );
        }
    }

    #[test]
    fn dedups_when_successor_already_referenced() {
        let mut n = node("doc");
        n.related = vec!["spec-new".into(), "spec-old".into()];
        let content = "---\nid: doc\nrelated: [spec-new, spec-old]\n---\n#\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &bound_of(&BTreeSet::new()),
            &project(),
        )
        .unwrap()
        .content
        .expect("changed");
        assert_eq!(out.matches("spec-new").count(), 1, "deduped: {out}");
    }

    #[test]
    fn skips_the_successor_document() {
        // The successor's own `supersedes: [old]` must stay — never become
        // a self-edge. It is the succession record, so nothing is reported
        // either: a line here would be on for every succession there is.
        let mut n = node("spec-new");
        n.supersedes = vec!["spec-old".into()];
        let content = "---\nid: spec-new\nsupersedes: [spec-old]\n---\n#\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &Bindings::default(),
            &project(),
        )
        .unwrap();
        assert!(out.content.is_none());
        assert!(out.kept.is_empty(), "{:?}", out.kept);
    }

    #[test]
    fn the_successor_names_every_reference_it_keeps() {
        // Everything but the succession record is a reference a repoint
        // would have moved anywhere else, and it stands only because of
        // where it sits — which the command is the only place to know.
        let mut n = node("spec-new");
        n.supersedes = vec!["spec-old".into()];
        n.implements = vec!["spec-old".into()];
        n.related = vec!["spec-old".into()];
        let content = "---\nid: spec-new\nsupersedes: [spec-old]\nimplements: [spec-old]\n\
                       related: [spec-old]\n---\n\
                       # N\n\nsee [[spec-old]] and again [[spec-old]]\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &Bindings::of([(Path::new("old.md"), "spec-old")]),
            &wikilink_project(),
        )
        .unwrap();
        assert!(out.content.is_none(), "the successor is never rewritten");
        let kept = &out.kept[&KeptBecause::Successor];
        assert_eq!(kept.fields, ["implements", "related"]);
        assert_eq!(kept.body_references, 2);
    }

    #[test]
    fn the_successor_names_a_superseded_by_naming_its_predecessor() {
        // The inverse of the succession record, and not its twin: on the
        // successor it claims the predecessor replaced it, which contradicts
        // the repoint rather than recording it. Fixtured alone, because a
        // document holding both is a succession cycle no build accepts.
        let mut n = node("spec-new");
        n.superseded_by = Some("spec-old".into());
        let content = "---\nid: spec-new\nsuperseded_by: spec-old\n---\n# N\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &Bindings::default(),
            &project(),
        )
        .unwrap();
        assert!(out.content.is_none(), "the successor is never rewritten");
        assert_eq!(out.kept[&KeptBecause::Successor].fields, ["superseded_by"]);
    }

    #[test]
    fn two_readers_of_one_body_reference_count_once() {
        // `[[old]]` bound by the wikilink reader and by a pattern of the
        // same relation is one span, one relation, one target — the graph
        // holds it once and a rewrite writes it once, so the account of what
        // a repoint left has to say one too.
        let mut config = wikilink_project();
        config.parser.link_patterns = vec![crate::config::LinkPattern {
            pattern: r"\[\[([^\]]+)\]\]".to_string(),
            relation: "references".to_string(),
            code_spans: false,
        }];
        let mut n = node("spec-new");
        n.related = vec!["spec-old".into()];
        let content = "---\nid: spec-new\nrelated: [spec-old]\n---\n# N\n\nonce: [[spec-old]]\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &Bindings::of([(Path::new("old.md"), "spec-old")]),
            &config,
        )
        .unwrap();
        assert_eq!(out.kept[&KeptBecause::Successor].body_references, 1);
    }

    #[test]
    fn a_successor_body_reference_bound_by_path_is_not_kept_as_an_id() {
        // The build reads `[[spec-old]]` beside `spec-old.md` as a path
        // edge, so a repoint has no replacement for it anywhere — and the
        // successor must not claim it declined one.
        let mut n = node("spec-new");
        n.related = vec!["spec-old".into()];
        let content = "---\nid: spec-new\nrelated: [spec-old]\n---\n# N\n\nsee [[spec-old]]\n";
        let world = BTreeSet::from(["docs/spec-old.md".to_string()]);
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &bound_of(&world),
            &wikilink_project(),
        )
        .unwrap();
        let kept = &out.kept[&KeptBecause::Successor];
        assert_eq!(kept.fields, ["related"]);
        assert_eq!(kept.body_references, 0);
    }

    #[test]
    fn untouched_when_no_reference() {
        let n = node("doc");
        let content = "---\nid: doc\n---\nMentions spec-old in prose only.\n";
        assert!(
            retarget_document(
                content,
                &n,
                "spec-old",
                "spec-new",
                &Bindings::default(),
                &project()
            )
            .unwrap()
            .content
            .is_none(),
            "prose mention of the id must not be rewritten"
        );
    }

    #[test]
    fn handles_crlf_frontmatter_without_panicking() {
        // A CRLF document still parses into the graph (the builder
        // canonicalizes), so retarget must canonicalize too rather than
        // panic when `split_frontmatter` can't see a `---\n` delimiter.
        let mut n = node("doc");
        n.related = vec!["spec-old".into()];
        let content = "---\r\nid: doc\r\nrelated: [spec-old]\r\n---\r\n# Doc\r\n";
        let out = retarget_document(
            content,
            &n,
            "spec-old",
            "spec-new",
            &bound_of(&BTreeSet::new()),
            &project(),
        )
        .unwrap()
        .content
        .expect("changed");
        assert!(out.contains("spec-new"), "out: {out}");
        assert!(!out.contains("spec-old"), "out: {out}");
    }
}
