use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Stable category keys used in issue-report summaries
/// (`query issues` → `summary.by_category`).
///
/// Exposed as `const` so command-line consumers, the config validator
/// (the reserved-name guard on `[[detection.unresolved_policy]]` row
/// names), and tests reference the same identifiers; violations are
/// reported as `violation_<rule_id>`.
pub mod categories {
    pub const UNRESOLVED_EDGE: &str = "unresolved_edge";
    pub const VIOLATION_PREFIX: &str = "violation_";
    /// Name of the default `[[detection.unresolved_policy]]` row
    /// (`config::default_unresolved_policy`): links whose target exists
    /// on disk but sits outside scan scope report under this category at
    /// `info` severity — out of `summary.total`, because the reference
    /// points at a real, intentionally-ungraphed file. Unlike the keys
    /// above it is *not* reserved: a project that declares its own
    /// policy table re-declares this row to keep the behavior.
    pub const EXCLUDED_TARGET: &str = "excluded_target";
}

/// Why a reference target could not be resolved. Stable JSON surface so
/// external tooling can branch on the cause without string-matching
/// `reason` strings — and the typed vocabulary
/// `[[detection.unresolved_policy]]` rows declare their `cause` in.
///
/// The resolver records a cause on every [`ResolvedTarget::Unresolved`]
/// at the refusal site; the unresolved-edge classifier
/// (`query::issues`) refines the path-shaped [`Self::Missing`] into
/// [`Self::TargetUnparsed`] / [`Self::ExcludedFromScope`] through its
/// `Graph::parse_failures` and disk probes. [`Display`] renders each
/// cause's one human prose line — the single source every `reason`
/// string derives from.
///
/// [`Display`]: std::fmt::Display
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedCause {
    /// An id relation (`supersedes` / `superseded_by` / `implements` /
    /// `related`) whose value isn't a known node id.
    IdNotFound,
    /// A document reference no rung of the ladder bound — neither a path
    /// in scope nor a node id. The build records every unbound reference
    /// with this cause but one naming a document it could not graph
    /// (`TargetUnparsed`), and never stats the disk; a *reported* `Missing`
    /// has additionally survived the classifier's disk probe, so no file on
    /// disk under the project root answers it either.
    Missing,
    /// A reference whose file is in scope but failed to parse and so has
    /// no node — the path is recorded in
    /// [`crate::model::Graph::parse_failures`]. The reference is not
    /// excluded-by-design and not missing: fixing the target document
    /// resolves it.
    TargetUnparsed,
    /// A reference written in decomposed Unicode (NFD) to a document whose
    /// name the project holds composed (NFC), as git and every other reader
    /// of the repository do. macOS alone opens it.
    Decomposed,
    /// A reference whose file exists on disk but isn't in the graph's
    /// scan scope.
    ExcludedFromScope,
    /// A path that walks above the source file's directory via `..`
    /// segments. Refused as a security guard, never resolved.
    EscapesSource,
    /// A path opening with `/` in a wikilink, a link pattern or a `covers`
    /// entry. A Markdown link's is read from the project root instead.
    Absolute,
}

impl UnresolvedCause {
    /// Whether an edge with this cause names something the resolution
    /// looked up — the set a `[[detection.unresolved_policy]]` row's
    /// `glob` matches against
    /// (`crate::builder::resolver::Sought`).
    ///
    /// A reference names an id or a path according to its relation, and
    /// either is a name a row may select on. What has no name is a
    /// spelling normalization refused before resolution began: such an
    /// absolute or an escaping path was never looked up, so a row
    /// for those causes is cause-only and `Config::validate` rejects a
    /// `glob` on them at load. The match is exhaustive by variant so
    /// adding a cause forces this decision at compile time.
    pub fn names_a_target(&self) -> bool {
        match self {
            Self::IdNotFound
            | Self::Missing
            | Self::TargetUnparsed
            | Self::Decomposed
            | Self::ExcludedFromScope => true,
            Self::EscapesSource | Self::Absolute => false,
        }
    }

    /// Whether the project holds nothing where the reference looked: no
    /// document binds it and, for a path, no file stands there. Only then is
    /// whether a document ever stood there a question for history, which a
    /// `[[detection.unresolved_policy]]` row's `history` asks; `Config::validate`
    /// refuses the axis on every other cause. Exhaustive by variant, as
    /// [`Self::names_a_target`] is.
    pub fn target_absent(&self) -> bool {
        match self {
            Self::IdNotFound | Self::Missing => true,
            Self::TargetUnparsed
            | Self::Decomposed
            | Self::ExcludedFromScope
            | Self::EscapesSource
            | Self::Absolute => false,
        }
    }

    /// Whether an ID-only or path-based lookup can fail with this cause.
    ///
    /// Resolution mode decides it, and the two partitions line up exactly: an
    /// id relation is looked up in the id index and fails only as
    /// [`Self::IdNotFound`], nothing else ever reaches that arm, and every
    /// other relation walks the path ladder — whose refusals are the rest of
    /// the vocabulary. So a `[[detection.unresolved_policy]]` row pairing the
    /// two the other way selects a set no project can produce, which
    /// `Config::validate` refuses at load.
    pub fn reachable_for(&self, id_relation: bool) -> bool {
        id_relation == matches!(self, Self::IdNotFound)
    }
}

/// The one prose rendering per cause — every human-facing `reason`
/// (issue reports, violation messages) derives from here, so the typed
/// cause and its prose can never disagree.
///
/// Each line states what failed, never which plane it failed in: the
/// relation on the edge says whether the target was an id or a path, and
/// a cause claiming one of them describes a reference it does not always
/// hold — a bare-id body citation is bound through the same ladder as a
/// path and fails it as `Missing`.
impl std::fmt::Display for UnresolvedCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::IdNotFound => "node id not found in graph",
            Self::Missing => "nothing in scope resolves this target",
            Self::TargetUnparsed => "target is in scope but failed to parse",
            Self::Decomposed => {
                "written in decomposed Unicode (NFD) where the file's name is composed (NFC); \
                 it looks the same and only macOS opens it, so write it composed"
            }
            Self::ExcludedFromScope => "target exists on disk but is excluded from scope",
            Self::EscapesSource => "path escapes source scope",
            Self::Absolute => "only a Markdown link may open with `/` for the project root",
        })
    }
}

/// The built-in relations a document can write down. A project's declarations
/// cannot replace their resolution or lifecycle behavior.
pub(crate) const AUTHORED_RELATIONS: &[&str] = &[
    "references",
    "supersedes",
    "superseded_by",
    "implements",
    "related",
    "covers",
];

/// The built-in relations an edge runs along: `AUTHORED_RELATIONS` less
/// `SUPERSEDED_BY_RELATION`, whose edge runs as its successor's
/// `supersedes`. A setting that reads edges takes these and no more
/// (`Config::edge_relations`): one naming the other would load, match nothing
/// and report a clean run over it.
pub const BUILTIN_EDGE_RELATIONS: &[&str] = &[
    "references",
    "supersedes",
    "implements",
    "related",
    "covers",
];

/// The relation a `superseded_by:` scalar declares. Resolved, its edge is the
/// successor's `supersedes` and the text is read back through
/// [`Edge::mentions`]; unresolved, it is the edge's own.
pub(crate) const SUPERSEDED_BY_RELATION: &str = "superseded_by";

/// The one relation resolved strictly by path: `covers` names
/// out-of-graph code paths, so extension-append and id-fallback would
/// corrupt its drift signal by binding a covered path to a
/// coincidentally-named node. Single source for the name, consumed by
/// [`is_document_ref_relation`] and the `Config::validate` guard that
/// keeps it off user-declared link patterns, so the boundary is never
/// spelled twice.
pub(crate) const PATH_ONLY_RELATION: &str = "covers";

/// Built-in ID relations. Config extends this vocabulary with declared
/// frontmatter relations; authored frontmatter syntax selects ID resolution.
pub(crate) const ID_RESOLVED_RELATIONS: &[&str] = &[
    "supersedes",
    SUPERSEDED_BY_RELATION,
    "implements",
    "related",
];

/// The relation a body reference is resolved as when the asker has no
/// relation of its own to offer. Every reference the rewriter's body reader
/// surfaces is a body reference — the id-resolved and path-only relations
/// are producible only by their frontmatter fields, which it never reads —
/// and `references` resolves in document-reference mode exactly as all of
/// them do, so asking the ladder under this name shifts no semantics.
pub(crate) const BODY_REFERENCE_RELATION: &str = "references";

/// Whether the target can be a document rather than an out-of-graph code path.
/// Frontmatter uses exact IDs; body syntax uses document lookup.
pub(crate) fn is_document_ref_relation(relation: &str) -> bool {
    relation != PATH_ONLY_RELATION
}

/// Whether `relation` is the path-only relation (`covers`). A path-only
/// target names out-of-graph code — a file or a whole directory (git
/// measures either) — so the disk probes admit directories for it,
/// while document references stay file-only.
pub(crate) fn is_path_only_relation(relation: &str) -> bool {
    relation == PATH_ONLY_RELATION
}

/// The grammar that authored a reference. Markdown destinations use the
/// referring document as their base; graph citations use document lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceSyntax {
    Markdown,
    Wikilink,
    Pattern,
    Frontmatter,
}

impl ReferenceSyntax {
    pub(crate) fn is_id_relation(self, relation: &str) -> bool {
        self == Self::Frontmatter
            && relation != PATH_ONLY_RELATION
            && relation != BODY_REFERENCE_RELATION
    }
}

/// The parser-owned source of an authored reference. Body lines are one-based
/// file lines, and `end_line` includes the definition or code span supplying
/// its meaning.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReferenceLocation {
    Body { start_line: usize, end_line: usize },
    Frontmatter { field: String },
}

impl std::fmt::Display for ReferenceLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Body { start_line, .. } => write!(f, "L{start_line}"),
            Self::Frontmatter { field } => write!(f, "frontmatter:{field}"),
        }
    }
}

/// Protection of an authored reference in the evaluated snapshots. Unprotected
/// means no evaluated immutability lock holds it, not that an edit will pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceProtection {
    Protected,
    Unprotected,
    Unknown,
}

/// What the project's history holds of a reference nothing binds now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetHistory {
    /// A revision of a document some commit `HEAD` reaches held, `HEAD`
    /// included, would have bound it.
    Recorded,
    /// No recorded revision would have.
    Unrecorded,
}

/// What the project's history holds of a reference nothing binds now, with the
/// document it would have bound.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TargetRecord {
    /// History records it bound to the document `id` — at a path several
    /// documents held, the one recorded there last — which `nodex history`
    /// lists.
    Recorded { id: String },
    /// No recorded revision would have.
    Unrecorded,
}

impl TargetRecord {
    /// The answer a policy row's `history` selects on.
    pub fn history(&self) -> TargetHistory {
        match self {
            Self::Recorded { .. } => TargetHistory::Recorded,
            Self::Unrecorded => TargetHistory::Unrecorded,
        }
    }
}

/// An authored reference and the rules constraining its source.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct ReferenceSource {
    pub reference: Reference,
    pub protection: ReferenceProtection,
    pub rules: Vec<String>,
}

/// Authored reference evidence, retained even when its target resolves.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Reference {
    pub source: String,
    pub syntax: ReferenceSyntax,
    pub target: String,
    pub location: ReferenceLocation,
}

/// A resolved edge in the graph.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Edge {
    pub references: Vec<Reference>,
    pub source: String,
    pub target: ResolvedTarget,
    pub relation: String,
    /// Source location, e.g. "L42" or "frontmatter:supersedes".
    pub location: String,
}

/// One document naming another in text of its own: an edge, seen from the
/// document whose text it is. An edge runs the way its relation does, and
/// `superseded_by: new` is kept as `new` superseding its author, so the
/// document an edge starts at is not always the one that wrote it.
#[derive(Debug, Clone)]
pub struct Mention<'g> {
    /// The document whose text names `of`.
    pub by: &'g str,
    /// The document named, or `None` where the text reaches none.
    pub of: Option<&'g str>,
    /// The relation the text declares.
    pub relation: &'g str,
    pub references: Vec<&'g Reference>,
}

impl Edge {
    /// What the documents that authored this edge name in it: one each, and
    /// two where a supersession is written down at both ends.
    pub fn mentions(&self) -> impl Iterator<Item = Mention<'_>> {
        let (own, mirrored): (Vec<&Reference>, Vec<&Reference>) = self
            .references
            .iter()
            .partition(|reference| reference.source == self.source);
        let own = (!own.is_empty()).then(|| Mention {
            by: &self.source,
            of: self.target.id(),
            relation: &self.relation,
            references: own,
        });
        let mirrored = mirrored.first().copied().map(|first| Mention {
            by: &first.source,
            of: Some(&self.source),
            relation: SUPERSEDED_BY_RELATION,
            references: mirrored,
        });
        own.into_iter().chain(mirrored)
    }

    /// An edge its source authored once, at `location`.
    #[cfg(test)]
    pub(crate) fn authored(
        source: impl Into<String>,
        target: ResolvedTarget,
        relation: impl Into<String>,
        location: impl Into<String>,
    ) -> Self {
        let (source, location) = (source.into(), location.into());
        let (syntax, at) = match location.strip_prefix("frontmatter:") {
            Some(field) => (
                ReferenceSyntax::Frontmatter,
                ReferenceLocation::Frontmatter {
                    field: field.into(),
                },
            ),
            None => (
                ReferenceSyntax::Markdown,
                ReferenceLocation::Body {
                    start_line: 1,
                    end_line: 1,
                },
            ),
        };
        let named = match &target {
            ResolvedTarget::Resolved { id } => id,
            ResolvedTarget::Unresolved { raw, .. } => raw,
        };
        Self {
            references: vec![Reference {
                source: source.clone(),
                syntax,
                target: named.clone(),
                location: at,
            }],
            source,
            target,
            relation: relation.into(),
            location,
        }
    }

    /// This supersession, written down by the record it supersedes as well.
    #[cfg(test)]
    pub(crate) fn mirrored(mut self) -> Self {
        let older = self.target.id().expect("a resolved supersession").into();
        self.references.push(Reference {
            source: older,
            syntax: ReferenceSyntax::Frontmatter,
            target: self.source.clone(),
            location: ReferenceLocation::Frontmatter {
                field: SUPERSEDED_BY_RELATION.into(),
            },
        });
        self
    }

    pub fn syntax(&self) -> ReferenceSyntax {
        self.references
            .first()
            .map_or(ReferenceSyntax::Frontmatter, |r| r.syntax)
    }
}

/// Resolved document identity or unresolved lookup evidence. Deduplication
/// retains unresolved grammar and raw target, independently of diagnostic cause.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResolvedTarget {
    /// Successfully resolved to a node id.
    Resolved { id: String },
    /// Could not be resolved; `cause` is the typed refusal recorded at
    /// the resolver's refusal site (prose derives from its `Display`).
    Unresolved { raw: String, cause: UnresolvedCause },
}

impl ResolvedTarget {
    pub fn resolved(id: impl Into<String>) -> Self {
        Self::Resolved { id: id.into() }
    }

    pub fn unresolved(raw: impl Into<String>, cause: UnresolvedCause) -> Self {
        Self::Unresolved {
            raw: raw.into(),
            cause,
        }
    }

    /// Returns the resolved node id, or `None` if unresolved.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Resolved { id } => Some(id),
            Self::Unresolved { .. } => None,
        }
    }

    /// Component used for edge deduplication. For unresolved targets we
    /// key on the raw target and grammar, and ignore the diagnostic
    /// `cause`, so two callers' different explanations don't yield a
    /// duplicate edge.
    fn dedup_target(&self, syntax: ReferenceSyntax) -> DedupTarget {
        match self {
            Self::Resolved { id } => DedupTarget::Resolved(id.clone()),
            Self::Unresolved { raw, .. } => DedupTarget::Unresolved(raw.clone(), syntax),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DedupTarget {
    Resolved(String),
    Unresolved(String, ReferenceSyntax),
}

impl Edge {
    /// Identity for deduplication: source, target and relation. Unresolved
    /// targets retain their grammar because identical text can seek different paths.
    /// Authored locations do not change the logical relation.
    pub(crate) fn identity(&self) -> EdgeIdentity {
        EdgeIdentity {
            source: self.source.clone(),
            target: self.target.dedup_target(self.syntax()),
            relation: self.relation.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EdgeIdentity {
    source: String,
    target: DedupTarget,
    relation: String,
}

/// An edge before target resolution (produced by the parser).
///
/// Carries `Serialize` / `Deserialize` so the build cache stores it
/// directly — there is no mirror struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEdge {
    pub syntax: ReferenceSyntax,
    /// Raw target path or id from the document.
    pub target_path: String,
    pub relation: String,
    /// Source location, e.g. "L42" or "frontmatter:supersedes".
    pub location: ReferenceLocation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_covers_is_path_only() {
        // The predicate's domain splits exactly once: `covers` is the
        // single path-only relation; every other built-in and any
        // user-declared link-pattern relation is a document reference.
        assert!(!is_document_ref_relation(PATH_ONLY_RELATION));
        for relation in BUILTIN_EDGE_RELATIONS {
            assert_eq!(
                is_document_ref_relation(relation),
                *relation != PATH_ONLY_RELATION,
                "built-in {relation:?} misclassified"
            );
        }
        assert!(is_document_ref_relation("cites"));
    }

    #[test]
    fn edge_relations_partition_into_resolution_modes() {
        // The relations an edge can carry partition exactly into the
        // three resolution modes: path-only (`covers`), id-resolved (the
        // frontmatter id relations), and the document-reference default
        // (`references`). Sorted multiset equality catches a relation
        // missing from every mode, claimed by two modes, or duplicated —
        // a vocabulary edit cannot silently widen or narrow the
        // resolver's closed dispatch.
        let mut expected: Vec<&str> = vec![PATH_ONLY_RELATION, BODY_REFERENCE_RELATION];
        expected.extend_from_slice(ID_RESOLVED_RELATIONS);
        expected.sort_unstable();
        let mut actual: Vec<&str> = AUTHORED_RELATIONS.to_vec();
        actual.sort_unstable();
        assert_eq!(
            actual, expected,
            "AUTHORED_RELATIONS must partition into \
             {{PATH_ONLY_RELATION}} ∪ ID_RESOLVED_RELATIONS ∪ {{BODY_REFERENCE_RELATION}}"
        );
    }

    #[test]
    fn only_the_unresolved_only_relation_is_kept_off_the_resolved_vocabulary() {
        // A resolved `superseded_by:` is materialised as a `supersedes`
        // edge, so no resolved edge carries the relation and no
        // traversal, cycle check or drift measurement may name it. Every
        // other relation an edge can carry is nameable there — a
        // built-in absent from both sets would be one no surface can
        // filter on, and one present in both would be a filter that
        // matches nothing.
        let mut expected: Vec<&str> = AUTHORED_RELATIONS
            .iter()
            .copied()
            .filter(|relation| *relation != SUPERSEDED_BY_RELATION)
            .collect();
        expected.sort_unstable();
        let mut actual: Vec<&str> = BUILTIN_EDGE_RELATIONS.to_vec();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn every_cause_that_names_a_target_is_one_a_glob_can_select() {
        // The predicate gates `[[detection.unresolved_policy]]` globs at
        // load, and what it admits must be what `Sought` produces a name
        // for — a cause admitted here whose edges seek nothing would
        // accept a row that can never fire.
        for cause in [
            UnresolvedCause::IdNotFound,
            UnresolvedCause::Missing,
            UnresolvedCause::TargetUnparsed,
            UnresolvedCause::Decomposed,
            UnresolvedCause::ExcludedFromScope,
        ] {
            assert!(cause.names_a_target(), "{cause:?}");
        }
        for cause in [UnresolvedCause::EscapesSource, UnresolvedCause::Absolute] {
            assert!(!cause.names_a_target(), "{cause:?}");
        }
    }
}
