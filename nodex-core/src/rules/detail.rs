//! Typed, machine-actionable payload of a [`crate::rules::Violation`].
//!
//! Every violation carries a [`ViolationDetails`] — an internally-tagged
//! enum whose `type` discriminator is the stable machine category a
//! consumer branches on, and whose variant fields are the structured
//! parameters an agent needs to propose a fix (the offending field, the
//! expected set, the failing value) without parsing the human `message`.
//!
//! The `message` on a [`crate::rules::Violation`] is a *rendered projection* of the
//! details, produced once by [`ViolationDetails::render_message`] — the
//! same single-source discipline [`crate::model::edge::UnresolvedCause`]
//! uses for its `Display`. Structured data and prose can never disagree
//! because there is only one constructor ([`crate::rules::Violation::new`]) and it
//! derives the message from the details.
//!
//! The tagged-enum shape mirrors the project's sole internally-tagged
//! precedent, [`crate::model::edge::ResolvedTarget`] (`#[serde(tag =
//! "type")]`). Adding a rule means adding a variant; the exhaustive
//! `match` in `render_message` then forces a prose rendering for it at
//! compile time, so a new rule can never ship a category without a
//! message.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{BodyImmutableMode, FieldType, ImmutableTrigger};
use crate::model::edge::UnresolvedCause;

/// The runtime shape of a JSON value, for type-mismatch reporting. A
/// consumer reads this to know what the document actually held versus
/// the declared [`FieldType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Null,
    Bool,
    Integer,
    Float,
    String,
    Array,
    Object,
}

impl ValueKind {
    /// Classify a parsed JSON value. A number is `Integer` when it fits
    /// `i64`/`u64`, else `Float` — matching the validator's own split.
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Bool,
            Value::Number(n) if n.is_i64() || n.is_u64() => Self::Integer,
            Value::Number(_) => Self::Float,
            Value::String(_) => Self::String,
            Value::Array(_) => Self::Array,
            Value::Object(_) => Self::Object,
        }
    }

    fn prose(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool => "bool",
            Self::Integer => "integer",
            Self::Float => "float",
            Self::String => "string",
            Self::Array => "array",
            Self::Object => "object",
        }
    }
}

/// A payload that says where a finding is, or how it reads — never which
/// finding it is.
///
/// A proposal gate pairs the findings a project carries before a mutation
/// against the ones it carries after, and answers for the difference. So
/// anything that moves while the finding does not has to stay out of that
/// comparison: a body line number shifts when a paragraph is inserted above
/// it, a route around a cycle lengthens when a chord is removed without
/// freeing anybody, the operating system words a failed read its own way on
/// each platform. Left in, each of those reads as a finding the mutation
/// introduced, and the gate refuses a mutation that introduced nothing.
///
/// Wrapping the field is what keeps it out: every `Evidence` equals every
/// other, so the derived `PartialEq` on the payload *is* the "same finding"
/// question and there is no second pass to normalise anything. The decision
/// lands at the field, where its meaning is being written down, instead of
/// in a `match` a new variant has to remember to join and can join wrongly
/// by copying its neighbour.
///
/// Nothing about it reaches a consumer: the JSON carries the value, the
/// exported schema describes the value, and a rendered message reads the
/// value — [`JsonSchema`], [`Serialize`] and [`std::fmt::Debug`] below each
/// delegate whole rather than describing a wrapper. A generated client
/// naming an `Evidence3` would publish a private decision and renumber it
/// every time a field moved, and a violation message reading
/// `value Evidence("zz")` publishes the same decision to a human.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Evidence<T>(pub T);

/// Delegated for the reason serde is: `{:?}` is how `render_message` quotes
/// a value, so a derived `Debug` would put the wrapper's name in the prose
/// every rule renders.
impl<T: std::fmt::Debug> std::fmt::Debug for Evidence<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: JsonSchema> JsonSchema for Evidence<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        T::schema_id()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        T::json_schema(generator)
    }

    fn inline_schema() -> bool {
        T::inline_schema()
    }
}

impl<T> PartialEq for Evidence<T> {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl<T> Eq for Evidence<T> {}

/// Constant, because every `Evidence` is equal to every other and a hash
/// that disagreed with that would put equal keys in different buckets.
impl<T> std::hash::Hash for Evidence<T> {
    fn hash<H: std::hash::Hasher>(&self, _state: &mut H) {}
}

impl<T: Default> Default for Evidence<T> {
    fn default() -> Self {
        Self(T::default())
    }
}

impl<T> Evidence<Option<T>> {
    /// Serde's skip predicate for an optional payload the wrapper holds.
    fn is_none(&self) -> bool {
        self.0.is_none()
    }
}

impl<T> Evidence<Vec<T>> {
    /// Serde's skip predicate for a list the wrapper holds.
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T> From<T> for Evidence<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T: std::fmt::Display> std::fmt::Display for Evidence<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Reading evidence is what it is for — `render_message` says it, and
/// consumers read it out of the JSON. Only the comparison is blind to it.
impl<T> std::ops::Deref for Evidence<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The document that contributed the most commits to a `git_drift`
/// total — the single edge an operator should review first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct DriftHotspot {
    /// Referenced document id (or raw path for an unresolved covered path).
    pub id: String,
    /// Commits to that document since the source was reviewed.
    pub commits: u32,
}

/// The structured cause of a [`crate::rules::Violation`]. Internally tagged on
/// `type`; each variant carries exactly the data its human `message`
/// renders from, so [`render_message`](Self::render_message) is a total
/// function over the typed payload and never loses information.
// What a finding is about goes in its variant, never only in `Violation::path`:
// the write gates pair findings by these details, so two findings without a
// node that differ in `path` alone cancel each other. (A plain comment: the doc
// comment above is published in the envelope schema.)
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViolationDetails {
    /// An in-scope document failed to parse and has no node. `path` is what
    /// the finding is about — a document that failed to parse has no id to
    /// be known by, so the path is the whole of its identity — and
    /// `content_digest` is the byte state it failed in, so the write-gate
    /// before/after delta cancels only a proposal that leaves the same
    /// document broken the same way. The digest is empty — never a hash of
    /// nothing — when the file could not be read at all, because there were
    /// no bytes to hash. `reason` is the operator's full error chain, which
    /// `render_message` shows with a short prefix of the digest.
    ParseFailure {
        path: String,
        /// The operator's full error chain. Evidence: it renders the path
        /// and the operating system's own wording for a read that failed.
        reason: Evidence<String>,
        content_digest: String,
    },
    /// A built-in frontmatter field failed its type and reads as absent.
    FieldParse {
        field: String,
        expected: String,
        /// Evidence: the field is the subject, and one unusable value
        /// replaced by another unusable one leaves the same field unusable.
        found: Evidence<String>,
    },
    /// A required frontmatter field is missing.
    RequiredField { field: String },
    /// A frontmatter field the document's kind forbids is present.
    ForbiddenField {
        field: String,
        /// Evidence: a document moved between two kinds that both forbid
        /// the field still carries one it must not.
        kind: Evidence<String>,
    },
    /// An inferrable built-in (`id` / `title` / `kind` / `status`) was
    /// left to inference where `schema.require_explicit` demands it be
    /// authored.
    ExplicitField { field: String },
    /// A typed `attrs` field does not parse as its declared [`FieldType`].
    /// `invalid_date` carries the offending string when the value *is* a
    /// string but not a valid `YYYY-MM-DD` date.
    FieldType {
        field: String,
        expected: FieldType,
        /// Evidence, with `invalid_date`: what the value happens to be,
        /// where the finding is that it is not what the field declares.
        /// Whether there is an `invalid_date` at all is derived from that
        /// same value — a non-date string has one and an integer does not —
        /// so the option is inside the evidence rather than around it, or
        /// exchanging one failing value for a differently failing one would
        /// read as a finding introduced.
        found: Evidence<ValueKind>,
        #[serde(default, skip_serializing_if = "Evidence::is_none")]
        invalid_date: Evidence<Option<String>>,
    },
    /// An enum-constrained field holds a value outside its allowed set.
    FieldEnum {
        field: String,
        /// Evidence: one value outside the set exchanged for another value
        /// outside it is the same field still holding one.
        found: Evidence<String>,
        allowed: Vec<String>,
    },
    /// Strict mode: a frontmatter key is neither built-in nor declared.
    UnknownField { field: String },
    /// A `when X require Y` predicate held but `Y` is absent.
    CrossField { when: String, require: String },
    /// No other document references this one, and none of the four
    /// exemptions covers it — it is live, its kind is not in
    /// `detection.orphan_ok_kinds`, it does not carry `orphan_ok`, and it
    /// is past `detection.orphan_grace_days`. The finding is about the
    /// document `node_id` names.
    Orphan {
        /// The documents it supersedes, none of which names it in
        /// `superseded_by`: a supersession authored at one end. Evidence:
        /// it is one way out of the finding, not what the finding is.
        #[serde(default, skip_serializing_if = "Evidence::is_empty")]
        supersedes: Evidence<Vec<String>>,
        /// The documents that did not parse, whose references are unread.
        #[serde(default, skip_serializing_if = "Evidence::is_empty")]
        unparsed: Evidence<Vec<String>>,
    },
    /// A file outside the graph names a document by an id or a path the
    /// project no longer answers to.
    RemovedCitation {
        line: Evidence<usize>,
        /// The name as the file writes it.
        cites: String,
        /// The id of the document it named.
        document: String,
        /// Where that document stands now, if it moved.
        #[serde(skip_serializing_if = "Option::is_none")]
        moved_to: Option<String>,
    },
    /// A live document's `created`, `updated` or `reviewed` lies ahead.
    FutureDate {
        field: String,
        /// Evidence: one day ahead exchanged for another is the same field
        /// still holding one.
        date: Evidence<String>,
    },
    /// An active document has not been reviewed within the stale threshold.
    StaleReview {
        /// How far past the threshold, which grows every day the document
        /// sits unreviewed. Evidence: the finding is that it is stale.
        days: Evidence<i64>,
        threshold_days: u32,
    },
    /// Referenced documents accrued more commits since review than the
    /// drift threshold allows.
    GitDrift {
        /// Evidence: the count grows with every commit to a referenced
        /// document, and which document contributed most can change hands,
        /// while the drift being reported is the one document's.
        total_commits: Evidence<u32>,
        threshold: u32,
        reviewed: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hottest: Option<Evidence<DriftHotspot>>,
    },
    /// Every drift edge a document offered was unmeasurable, so the drift
    /// gate is off for it. Reported rather than counted because the coverage
    /// census can only say how many documents are in this state, and a
    /// document nobody can name is a document nobody can fix: the targets
    /// are what to correct, and they are here.
    GitDriftUnmeasurable {
        /// The `covers` / relation targets git could not measure, sorted.
        /// Not evidence — a different set of targets is a different finding,
        /// and this set is what a fix changes.
        targets: Vec<String>,
        reviewed: String,
    },
    /// The clone's history cannot be counted, so no document offering a path
    /// to count is judged. About the clone, not a document: the cause and how
    /// many documents it leaves unjudged are evidence of its state, and the
    /// remedy is the same whatever they are.
    GitDriftHistoryIncomplete {
        reason: Evidence<String>,
        documents: Evidence<usize>,
    },
    /// A filename does not match its configured pattern.
    FilenamePattern {
        /// Evidence: the document is the subject and carries the node id;
        /// renaming one unmatched name to another unmatched name is the
        /// same document still not matching.
        filename: Evidence<String>,
        pattern: String,
    },
    /// A gap in the numbering of one sequential `[[rules.naming]]` block,
    /// the sequence its `glob` and `pattern` select: they are what makes the
    /// gap this one, since two blocks can open a gap between the same
    /// numbers. The number width matches `scaffold`'s `u64` sequence so write
    /// and check agree.
    SequentialNumbering {
        glob: String,
        pattern: String,
        previous: u64,
        current: u64,
    },
    /// Two files in a directory share the same number.
    UniqueNumbering {
        number: u64,
        /// The documents sharing the number, by node id and sorted — what
        /// makes this conflict *this* conflict, since a document keeps its id
        /// wherever it sits.
        members: Vec<String>,
        /// Where they sit, for the operator to go and look. Evidence, not
        /// identity: a member that moved is the same member.
        paths: Evidence<Vec<String>>,
    },
    /// A finding an external rule's program reported. `data` is what the
    /// program says the finding is, the whole of its identity beside the
    /// rule and the document; `message` and `line` only describe it, so a
    /// finding whose wording or position moved is the same finding.
    External {
        message: Evidence<String>,
        /// One-based file line in the document the finding names.
        #[serde(default, skip_serializing_if = "Evidence::is_none")]
        line: Evidence<Option<usize>>,
        #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
        data: serde_json::Map<String, serde_json::Value>,
    },
    /// A locked frontmatter field changed while the block's lock was armed.
    FrontmatterFieldImmutable {
        /// The commit that violated the lock; absent for an uncommitted change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        field: String,
        trigger: ImmutableTrigger,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_status: Option<String>,
        /// Evidence: creation locks do not depend on the current status.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_status: Option<Evidence<String>>,
    },
    /// `status` itself changed while the block's lock was armed.
    StatusImmutable {
        /// The commit that violated the lock; absent for an uncommitted change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        trigger: ImmutableTrigger,
        from: String,
        to: String,
    },
    /// A status moved somewhere `statuses.flow` does not declare.
    /// `declared` is where the document could have gone from `from`, so a
    /// consumer can repair the value without reading the config.
    StatusTransition {
        from: String,
        to: String,
        declared: Vec<String>,
        /// The commit whose step made the move; absent for the uncommitted
        /// change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// A record entered `statuses.flow` at a status other than the one the
    /// flow starts at, so nothing established that it passed the entry it
    /// now sits past.
    StatusEntry {
        status: String,
        initial: String,
        /// The commit whose step the record entered in; absent for the
        /// uncommitted change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        /// The kind the record held where the flow did not govern it, when
        /// that is how it entered — a document whose kind follows its path,
        /// moved into a governed kind's territory. Absent where it arrived
        /// with no prior record at all, whose remedies are different ones.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_kind: Option<String>,
    },
    /// A locked body changed. `trigger`/`mode` are the policy that locked
    /// it; the optional fields carry what the policy's message reports.
    BodyImmutable {
        /// The commit that violated the lock; absent for an uncommitted change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        trigger: ImmutableTrigger,
        mode: BodyImmutableMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_status: Option<String>,
        /// Evidence: creation locks do not depend on the current status.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_status: Option<Evidence<String>>,
        /// Evidence: how much of the locked body moved, where the finding
        /// is that it moved at all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_lines: Option<Evidence<usize>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_lines: Option<Evidence<usize>>,
    },
    /// One document caught in a region of a declared-acyclic relation whose
    /// documents all reach each other. `member` is what the finding is
    /// about: a document is in a cycle or it is not, and that does not
    /// change when the region around it grows, shrinks, or splits — which is
    /// what lets a repair that frees somebody else pair against itself
    /// instead of minting a smaller region the project never had.
    Cycle {
        relation: String,
        member: String,
        /// The region's smallest member — the same value on every finding
        /// from one region, and different on findings from another, so
        /// grouping by it recovers which documents are tangled together.
        /// Evidence: it moves when the region does, which is exactly when
        /// the finding must not.
        region: Evidence<String>,
        /// One outgoing edge of `member` that stays inside the region: an
        /// edge on a cycle, and a concrete thing to cut. Evidence, and only
        /// that — each member picks its own smallest in-region successor
        /// independently, so these do not compose into a route and chasing
        /// them can wander into a sub-ring that excludes where it started.
        /// The region is `region`; a ring through one particular member is
        /// not carried, because it is not constant-sized and one finding per
        /// member holding one is quadratic.
        via: Evidence<String>,
    },
    /// A reference does not resolve. Reuses the build resolver's typed
    /// [`UnresolvedCause`] so the gate and the report share one cause
    /// vocabulary.
    UnresolvedReference {
        relation: String,
        raw_target: String,
        /// Evidence: `L<n>` in the body, or the frontmatter field it was
        /// read from — a line number moves when text above it does.
        location: Evidence<String>,
        cause: UnresolvedCause,
        /// Location and lock evidence do not change the unresolved relation.
        sources: Evidence<Vec<crate::model::ReferenceSource>>,
        source_protection: Evidence<crate::model::ReferenceProtection>,
        /// What history holds of the target, where a policy row reads it.
        /// Evidence: it describes the target, not the reference.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<Evidence<crate::model::TargetRecord>>,
    },
    /// A superseded document at the live status its successor holds.
    UnfinishedSupersession {
        /// Evidence: whichever live status the two hold.
        status: Evidence<String>,
        /// Evidence: who holds it too, where the finding is that one does.
        successors: Evidence<Vec<String>>,
    },
    /// A live document cites `target`, a retired document whose lineage
    /// continues in a live one.
    SupersededReference {
        relation: String,
        target: String,
        /// Evidence: `L<n>` in the body, or the frontmatter field it was
        /// read from — a line number moves when text above it does.
        location: Evidence<String>,
        /// Where the lineage continues — on each path forward, the first
        /// successor not retired — sorted. Evidence: a lineage moving past
        /// them moves where the citation belongs, not whether it is stale.
        current: Evidence<Vec<String>>,
        /// Authored source evidence does not change the cited relation.
        sources: Evidence<Vec<crate::model::ReferenceSource>>,
    },
}

/// The part of a document a finding is about.
///
/// A document is a frontmatter block and a body, and every rule a baseline
/// feeds locks one or the other. A write seam holds back exactly the parts
/// its baseline refuses and lands the rest, so the unit a refusal is stated
/// in has to be the unit a rule judges in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DocumentPart {
    Body,
    Field(String),
}

impl std::fmt::Display for DocumentPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Body => f.write_str("its body"),
            Self::Field(field) => write!(f, "frontmatter `{field}`"),
        }
    }
}

impl ViolationDetails {
    /// Name the commit whose step broke a lock; a lock's finding without one
    /// reads as about the uncommitted change.
    pub(crate) fn set_lock_commit(&mut self, value: Option<String>) {
        match self {
            Self::BodyImmutable { commit, .. }
            | Self::FrontmatterFieldImmutable { commit, .. }
            | Self::StatusImmutable { commit, .. } => *commit = value,
            Self::ParseFailure { .. }
            | Self::FieldParse { .. }
            | Self::RequiredField { .. }
            | Self::ForbiddenField { .. }
            | Self::ExplicitField { .. }
            | Self::FieldType { .. }
            | Self::FieldEnum { .. }
            | Self::UnknownField { .. }
            | Self::CrossField { .. }
            | Self::Orphan { .. }
            | Self::RemovedCitation { .. }
            | Self::FutureDate { .. }
            | Self::StaleReview { .. }
            | Self::GitDrift { .. }
            | Self::GitDriftUnmeasurable { .. }
            | Self::GitDriftHistoryIncomplete { .. }
            | Self::FilenamePattern { .. }
            | Self::SequentialNumbering { .. }
            | Self::UniqueNumbering { .. }
            | Self::External { .. }
            | Self::StatusTransition { .. }
            | Self::StatusEntry { .. }
            | Self::Cycle { .. }
            | Self::UnresolvedReference { .. }
            | Self::SupersededReference { .. }
            | Self::UnfinishedSupersession { .. } => {}
        }
    }

    /// Name by the id `change` gives it a document this finding is about.
    ///
    /// A `RemovedCitation` keeps the id of the baseline, which holds the
    /// document it is about, and an unresolved target is what its author wrote.
    pub(crate) fn follow_id(&mut self, change: crate::mutate::IdChange<'_>) {
        let follow = |id: &mut String| {
            if id == change.from {
                *id = change.to.to_string();
            }
        };
        match self {
            Self::Cycle { member, .. } => follow(member),
            Self::SupersededReference { target, .. } => follow(target),
            Self::UniqueNumbering { members: ids, .. }
            | Self::GitDriftUnmeasurable { targets: ids, .. } => {
                ids.iter_mut().for_each(follow);
                ids.sort_unstable();
            }
            Self::ParseFailure { .. }
            | Self::FieldParse { .. }
            | Self::RequiredField { .. }
            | Self::ForbiddenField { .. }
            | Self::ExplicitField { .. }
            | Self::FieldType { .. }
            | Self::FieldEnum { .. }
            | Self::UnknownField { .. }
            | Self::CrossField { .. }
            | Self::Orphan { .. }
            | Self::RemovedCitation { .. }
            | Self::FutureDate { .. }
            | Self::StaleReview { .. }
            | Self::GitDrift { .. }
            | Self::GitDriftHistoryIncomplete { .. }
            | Self::FilenamePattern { .. }
            | Self::SequentialNumbering { .. }
            | Self::External { .. }
            | Self::FrontmatterFieldImmutable { .. }
            | Self::StatusImmutable { .. }
            | Self::StatusTransition { .. }
            | Self::StatusEntry { .. }
            | Self::BodyImmutable { .. }
            | Self::UnresolvedReference { .. }
            | Self::UnfinishedSupersession { .. } => {}
        }
    }

    /// Name a reference this finding is about by what `respelled` says it was
    /// written as, each pair what it said and what it says now.
    pub(crate) fn follow_references(&mut self, respelled: &[(String, String)]) {
        if let Self::UnresolvedReference { raw_target, .. } = self
            && let Some((_, says)) = respelled.iter().find(|(said, _)| said == raw_target)
        {
            raw_target.clone_from(says);
        }
    }

    /// The part of the document this finding is about, or `None` when it is
    /// about the document as a whole.
    ///
    /// A write seam reads this to hold back a locked part while the rest of
    /// its write lands. `None` is the conservative answer and holds back
    /// everything, which is what a finding about the document — its bytes,
    /// its identity, its place in the graph — leaves as the only option.
    pub fn part(&self) -> Option<DocumentPart> {
        match self {
            Self::FrontmatterFieldImmutable { field, .. } => {
                Some(DocumentPart::Field(field.clone()))
            }
            Self::StatusImmutable { .. }
            | Self::StatusTransition { .. }
            | Self::StatusEntry { .. } => Some(DocumentPart::Field("status".to_string())),
            Self::BodyImmutable { .. } => Some(DocumentPart::Body),
            Self::ParseFailure { .. }
            | Self::FieldParse { .. }
            | Self::RequiredField { .. }
            | Self::ForbiddenField { .. }
            | Self::ExplicitField { .. }
            | Self::FieldType { .. }
            | Self::FieldEnum { .. }
            | Self::UnknownField { .. }
            | Self::CrossField { .. }
            | Self::Orphan { .. }
            | Self::RemovedCitation { .. }
            | Self::FutureDate { .. }
            | Self::StaleReview { .. }
            | Self::GitDrift { .. }
            | Self::GitDriftUnmeasurable { .. }
            | Self::GitDriftHistoryIncomplete { .. }
            | Self::FilenamePattern { .. }
            | Self::SequentialNumbering { .. }
            | Self::UniqueNumbering { .. }
            | Self::External { .. }
            | Self::Cycle { .. }
            | Self::UnresolvedReference { .. }
            | Self::SupersededReference { .. }
            | Self::UnfinishedSupersession { .. } => None,
        }
    }

    /// Whether this finding is about the clone a run reads rather than the
    /// project it judges. A judgment of another commit in the same clone
    /// meets it too, so no such judgment carried it before.
    pub fn about_the_clone(&self) -> bool {
        match self {
            Self::GitDriftHistoryIncomplete { .. } => true,
            Self::FrontmatterFieldImmutable { .. }
            | Self::StatusImmutable { .. }
            | Self::StatusTransition { .. }
            | Self::StatusEntry { .. }
            | Self::BodyImmutable { .. }
            | Self::ParseFailure { .. }
            | Self::FieldParse { .. }
            | Self::RequiredField { .. }
            | Self::ForbiddenField { .. }
            | Self::ExplicitField { .. }
            | Self::FieldType { .. }
            | Self::FieldEnum { .. }
            | Self::UnknownField { .. }
            | Self::CrossField { .. }
            | Self::Orphan { .. }
            | Self::RemovedCitation { .. }
            | Self::FutureDate { .. }
            | Self::StaleReview { .. }
            | Self::GitDrift { .. }
            | Self::GitDriftUnmeasurable { .. }
            | Self::FilenamePattern { .. }
            | Self::SequentialNumbering { .. }
            | Self::UniqueNumbering { .. }
            | Self::External { .. }
            | Self::Cycle { .. }
            | Self::UnresolvedReference { .. }
            | Self::SupersededReference { .. }
            | Self::UnfinishedSupersession { .. } => false,
        }
    }

    /// Render the one human-readable line for this violation. The single
    /// source every `Violation::message` derives from.
    pub fn render_message(&self) -> String {
        match self {
            Self::ParseFailure {
                reason,
                content_digest,
                ..
            } => {
                // `content_digest` is the full hash; the human line shows a
                // short, readable prefix. The reason already names the path.
                let short = content_digest.get(..12).unwrap_or(content_digest);
                format!("{reason} (content {short})")
            }
            Self::FieldParse {
                field,
                expected,
                found,
            } => format!(
                "field {field:?}: expected {expected}, got {found} — the value was not parsed and \
                 the field reads as absent"
            ),
            Self::RequiredField { field } => format!("missing required field: {field}"),
            Self::ForbiddenField { field, kind } => format!(
                "field {field:?} is forbidden for kind {kind:?} (schema.overrides forbidden)"
            ),
            Self::ExplicitField { field } => format!(
                "field {field:?} must be authored explicitly; it was left to inference \
                 (schema.require_explicit)"
            ),
            Self::FieldType {
                field,
                expected,
                found,
                invalid_date,
            } => {
                let inner = if let Some(s) = &invalid_date.0 {
                    format!("invalid date {s:?}, expected YYYY-MM-DD")
                } else {
                    let expected_prose = match expected {
                        FieldType::String => "expected string",
                        FieldType::Integer => "expected integer",
                        FieldType::Bool => "expected bool",
                        FieldType::Date => "expected date (YYYY-MM-DD)",
                    };
                    format!("{expected_prose}, got {}", found.prose())
                };
                format!("field {field:?}: {inner}")
            }
            Self::FieldEnum {
                field,
                found,
                allowed,
            } => format!("field {field:?} has value {found:?}; expected one of {allowed:?}"),
            Self::UnknownField { field } => format!(
                "unknown frontmatter field {field:?}; correct its spelling, or, where the project \
                 means it as a field of its own, declare it in [schema].types or [schema].enums \
                 (per-kind override allowed)"
            ),
            Self::CrossField { when, require } => {
                format!("when {when}, field {require:?} is required")
            }
            Self::Orphan {
                supersedes,
                unparsed,
            } => {
                let unread = match unparsed.len() {
                    0 => String::new(),
                    unread => format!(
                        "; {unread} document(s) did not parse and may reference it, so fix those \
                         first"
                    ),
                };
                let (one_sided, complete) = match supersedes.as_slice() {
                    [] => (String::new(), ""),
                    ids => (
                        format!(
                            ", and the `superseded_by` of {ids:?}, which it supersedes, does not \
                             name it"
                        ),
                        "complete the supersession, ",
                    ),
                };
                format!(
                    "no document references this one{one_sided}; {complete}link it, set \
                     `orphan_ok: true`, or add its kind to [detection].orphan_ok_kinds{unread}"
                )
            }
            Self::RemovedCitation {
                line,
                cites,
                document,
                moved_to,
            } => match moved_to {
                Some(path) => {
                    format!("line {line:?} cites {cites:?}, and {document} moved to {path}")
                }
                None => format!("line {line:?} cites {cites:?}, a document that was removed"),
            },
            Self::FutureDate { field, date } => format!(
                "field {field:?} holds {date}, a day still to come, and no check counts its age until \
                 then; correct the date"
            ),
            Self::StaleReview {
                days,
                threshold_days,
            } => format!("not reviewed for {days} days (threshold: {threshold_days} days)"),
            Self::GitDrift {
                total_commits,
                threshold,
                reviewed,
                hottest,
            } => {
                let suffix = hottest
                    .as_ref()
                    .map(|h| format!(" (hottest: {} with {})", h.id, h.commits))
                    .unwrap_or_default();
                format!(
                    "{total_commits} commits to the targets this document points at since \
                     reviewed={reviewed} (threshold {threshold}){suffix}"
                )
            }
            Self::GitDriftUnmeasurable { targets, reviewed } => format!(
                "drift is unmeasurable for every target this document offers ({}), so nothing \
                 gates it against reviewed={reviewed}; point them at paths the repository tracks",
                targets.join(", ")
            ),
            Self::GitDriftHistoryIncomplete { reason, documents } => format!(
                "drift is not counted for {documents} document(s): {reason}; fetch the whole \
                 history (`git fetch --unshallow`, or `fetch-depth: 0` in CI) to count it"
            ),
            Self::FilenamePattern { filename, pattern } => {
                format!("filename {filename:?} does not match pattern {pattern:?}")
            }
            Self::SequentialNumbering {
                glob,
                previous,
                current,
                ..
            } => format!("gap in numbering under {glob}: {previous} → {current}"),
            Self::UniqueNumbering { number, paths, .. } => {
                format!("duplicate number {number} in files: {}", paths.join(", "))
            }
            Self::External { message, line, .. } => match line.0 {
                Some(line) => format!("line {line}: {message}"),
                None => message.0.clone(),
            },
            Self::FrontmatterFieldImmutable {
                field,
                trigger,
                before_status,
                current_status,
                commit,
            } => {
                let message = match trigger {
                    ImmutableTrigger::Terminal => format!(
                        "field {field:?} is immutable once status is terminal (was: {:?})",
                        before_status.as_deref().unwrap_or_default()
                    ),
                    ImmutableTrigger::Status => format!(
                        "field {field:?} is immutable once status {:?} arms this lock \
                     (trigger=status)",
                        before_status.as_deref().unwrap_or_default()
                    ),
                    ImmutableTrigger::Creation => format!(
                        "field {field:?} is immutable on a document locked from creation \
                     (trigger=creation; status {:?} does not exempt it)",
                        current_status
                            .as_ref()
                            .map(|status| status.as_str())
                            .unwrap_or_default()
                    ),
                };
                match commit {
                    Some(commit) => format!("{message} {}", step_of(Some(commit))),
                    None => message,
                }
            }
            Self::StatusImmutable {
                trigger,
                from,
                to,
                commit,
            } => {
                let armed = match trigger {
                    ImmutableTrigger::Terminal => "once terminal".to_string(),
                    ImmutableTrigger::Status => format!("once {from:?} arms this lock"),
                    ImmutableTrigger::Creation => "from creation".to_string(),
                };
                let message = format!("field \"status\" is immutable {armed}: {from:?} → {to:?}");
                match commit {
                    Some(commit) => format!("{message} {}", step_of(Some(commit))),
                    None => message,
                }
            }
            Self::StatusTransition {
                from,
                to,
                declared,
                commit,
            } => {
                let step = step_of(commit.as_deref());
                match declared.as_slice() {
                    [] => format!(
                        "status moved {from:?} → {to:?} {step}, and statuses.flow declares no \
                         transition out of {from:?}"
                    ),
                    declared => format!(
                        "status moved {from:?} → {to:?} {step}, which statuses.flow does not \
                         declare; from {from:?} a document may move to {declared:?}"
                    ),
                }
            }
            Self::StatusEntry {
                status,
                initial,
                commit,
                from_kind,
            } => {
                // A record that kept its id and changed kind is already
                // where `nodex rename` would leave it, so the identity
                // remedy is the wrong one to offer: what moved it into the
                // flow is the kind, and only the kind or the status can
                // answer for it.
                let (entered, remedy) = match from_kind {
                    Some(from) => (
                        format!(
                            "record enters statuses.flow at status {status:?} {step}, arriving \
                             from {from:?}, a kind the flow does not govern",
                            step = step_of(commit.as_deref())
                        ),
                        format!(
                            "Give it {initial:?} in the change that moves it, or leave it under a \
                             kind the flow does not govern"
                        ),
                    ),
                    None => (
                        format!(
                            "record enters statuses.flow at status {status:?} {step}, with no \
                             prior status the flow governs",
                            step = step_of(commit.as_deref())
                        ),
                        format!(
                            "{start}; a document that already existed keeps its record by keeping \
                             its id and kind — anchor `id` in frontmatter, or move it with \
                             `nodex rename`, which anchors it",
                            start = match commit {
                                Some(_) => format!(
                                    "Author it at {initial:?} and move it in a later commit"
                                ),
                                None => format!("Commit it at {initial:?} before moving it"),
                            }
                        ),
                    ),
                };
                format!(
                    "{entered}; a record enters at {initial:?} and reaches {status:?} by declared \
                     transitions. {remedy}"
                )
            }
            Self::BodyImmutable {
                trigger,
                mode,
                before_status,
                current_status,
                before_lines,
                after_lines,
                commit,
            } => {
                let locked_because = match trigger {
                    ImmutableTrigger::Terminal => format!(
                        "body changed while status is terminal (was: {:?})",
                        before_status.as_deref().unwrap_or_default()
                    ),
                    ImmutableTrigger::Status => format!(
                        "body changed while status {:?} arms this lock (trigger=status)",
                        before_status.as_deref().unwrap_or_default()
                    ),
                    ImmutableTrigger::Creation => format!(
                        "body changed on a document locked from creation (trigger=creation; \
                         status {:?} does not exempt it)",
                        current_status
                            .as_ref()
                            .map(|status| status.as_str())
                            .unwrap_or_default()
                    ),
                };
                let message = match mode {
                    BodyImmutableMode::Frozen => {
                        format!("{locked_because}; mode=frozen forbids any body edit")
                    }
                    BodyImmutableMode::AppendOnly => {
                        format!(
                            "{locked_because}; mode=append_only requires the previous \
                             body to remain a prefix of the new body \
                             (before={} lines, after={} lines)",
                            before_lines.as_deref().copied().unwrap_or_default(),
                            after_lines.as_deref().copied().unwrap_or_default()
                        )
                    }
                };
                match commit {
                    Some(commit) => format!("{message} {}", step_of(Some(commit))),
                    None => message,
                }
            }
            Self::Cycle {
                relation,
                member,
                region,
                via,
            } => {
                format!(
                    "\"{member}\" is caught in the '{relation}' cycle at \"{region}\": \
                     {member} → {via}"
                )
            }
            Self::UnresolvedReference {
                relation,
                raw_target,
                location,
                cause,
                history,
                ..
            } => {
                let history = match history.as_deref() {
                    Some(crate::model::TargetRecord::Recorded { id }) => {
                        format!("; history records it as {id:?}")
                    }
                    Some(crate::model::TargetRecord::Unrecorded) => {
                        "; history records no document it would name".to_string()
                    }
                    None => String::new(),
                };
                format!(
                    "reference to {raw_target:?} at {location} ({relation}) does not resolve: \
                     {cause}{history}"
                )
            }
            Self::SupersededReference {
                relation,
                target,
                location,
                current,
                ..
            } => format!(
                "reference to {target:?} at {location} ({relation}) names a retired document \
                 another supersedes; cite {} instead",
                quoted(current).join(" or ")
            ),
            Self::UnfinishedSupersession { status, successors } => format!(
                "superseded by {}, yet at the same status, {status:?}; give this document a terminal one, as \
                 `nodex retarget <this> <successor> --supersede` does, or drop the field that says \
                 it was replaced",
                quoted(successors).join(" and ")
            ),
        }
    }
}

fn quoted(ids: &[String]) -> Vec<String> {
    ids.iter().map(|id| format!("{id:?}")).collect()
}

/// Where in history a flow finding's step was taken, as the message says it:
/// a commit by its abbreviated id, or the uncommitted change. A later commit
/// that restores the record is one more step and clears no earlier one.
fn step_of(commit: Option<&str>) -> String {
    match commit {
        Some(commit) => format!(
            "at commit {} (a later commit does not clear this: on a branch not merged yet, \
             rewrite that commit without the change)",
            commit.get(..12).unwrap_or(commit)
        ),
        None => "in the uncommitted change".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `render_message` quotes values with `{:?}`, so the wrapper's `Debug`
    /// is what decides whether a private decision reaches a human. Pinned
    /// at the impl rather than at each renderer: re-deriving `Debug` is the
    /// one edit that puts `Evidence("bogus")` back into every message at
    /// once, and no per-variant assertion would name that cause.
    #[test]
    fn evidence_renders_as_the_value_it_wraps() {
        assert_eq!(format!("{:?}", Evidence("bogus")), format!("{:?}", "bogus"));
        assert_eq!(format!("{:?}", Evidence(7u32)), format!("{:?}", 7u32));

        let message = ViolationDetails::FieldEnum {
            field: "kind".to_string(),
            found: Evidence("bogus".to_string()),
            allowed: vec!["generic".to_string()],
        }
        .render_message();
        assert_eq!(
            message,
            "field \"kind\" has value \"bogus\"; expected one of [\"generic\"]"
        );
    }

    /// One of every variant, for the assertions below to run over, complete
    /// because the published schema enumerates the variants.
    fn one_of_every_variant() -> Vec<ViolationDetails> {
        use crate::config::{BodyImmutableMode, FieldType, ImmutableTrigger};
        vec![
            ViolationDetails::ParseFailure {
                path: "docs/a.md".to_string(),
                reason: Evidence("mapping expected".to_string()),
                content_digest: "abc123".to_string(),
            },
            ViolationDetails::FieldParse {
                field: "status".to_string(),
                expected: "string".to_string(),
                found: Evidence("tagged value".to_string()),
            },
            ViolationDetails::RequiredField {
                field: "owner".to_string(),
            },
            ViolationDetails::ForbiddenField {
                field: "covers".to_string(),
                kind: Evidence("learning".to_string()),
            },
            ViolationDetails::ExplicitField {
                field: "id".to_string(),
            },
            ViolationDetails::FieldType {
                field: "created".to_string(),
                expected: FieldType::Date,
                found: Evidence(ValueKind::Integer),
                invalid_date: Evidence(Some("2026-13-01".to_string())),
            },
            ViolationDetails::FieldEnum {
                field: "kind".to_string(),
                found: Evidence("bogus".to_string()),
                allowed: vec!["generic".to_string()],
            },
            ViolationDetails::UnknownField {
                field: "stray".to_string(),
            },
            ViolationDetails::CrossField {
                when: "status=archived".to_string(),
                require: "superseded_by".to_string(),
            },
            ViolationDetails::Orphan {
                supersedes: Evidence(vec!["adr-1".to_string()]),
                unparsed: Evidence(vec![]),
            },
            ViolationDetails::RemovedCitation {
                line: Evidence(3),
                cites: "docs/a.md".to_string(),
                document: "a".to_string(),
                moved_to: Some("docs/b.md".to_string()),
            },
            ViolationDetails::FutureDate {
                field: "reviewed".to_string(),
                date: Evidence("2062-01-01".to_string()),
            },
            ViolationDetails::StaleReview {
                days: Evidence(400),
                threshold_days: 90,
            },
            ViolationDetails::GitDrift {
                total_commits: Evidence(12),
                threshold: 5,
                reviewed: "2026-01-01".to_string(),
                hottest: Some(Evidence(DriftHotspot {
                    id: "src/a.rs".to_string(),
                    commits: 9,
                })),
            },
            ViolationDetails::GitDriftUnmeasurable {
                targets: vec!["src/gone.rs".to_string()],
                reviewed: "2026-01-01".to_string(),
            },
            ViolationDetails::GitDriftHistoryIncomplete {
                reason: Evidence("the clone is shallow".to_string()),
                documents: Evidence(3),
            },
            ViolationDetails::FilenamePattern {
                filename: Evidence("Bad Name.md".to_string()),
                pattern: "^[a-z-]+\\.md$".to_string(),
            },
            ViolationDetails::SequentialNumbering {
                glob: "docs/adr/*.md".to_string(),
                pattern: "^\\d{4}-".to_string(),
                previous: 3,
                current: 7,
            },
            ViolationDetails::UniqueNumbering {
                number: 4,
                members: vec!["adr-4".to_string(), "adr-4b".to_string()],
                paths: Evidence(vec!["docs/4.md".to_string(), "docs/4b.md".to_string()]),
            },
            ViolationDetails::External {
                message: Evidence("no Decision section".to_string()),
                line: Evidence(Some(12)),
                data: serde_json::Map::new(),
            },
            ViolationDetails::StatusTransition {
                from: "active".to_string(),
                to: "proposed".to_string(),
                declared: vec!["superseded".to_string()],
                commit: Some("abc1234".to_string()),
            },
            ViolationDetails::StatusEntry {
                status: "active".to_string(),
                initial: "proposed".to_string(),
                commit: None,
                from_kind: Some("guide".to_string()),
            },
            ViolationDetails::FrontmatterFieldImmutable {
                commit: None,
                field: "owner".to_string(),
                trigger: ImmutableTrigger::Terminal,
                before_status: Some("archived".to_string()),
                current_status: None,
            },
            ViolationDetails::StatusImmutable {
                commit: None,
                trigger: ImmutableTrigger::Terminal,
                from: "archived".to_string(),
                to: "active".to_string(),
            },
            ViolationDetails::BodyImmutable {
                commit: None,
                trigger: ImmutableTrigger::Terminal,
                mode: BodyImmutableMode::AppendOnly,
                before_status: Some("archived".to_string()),
                current_status: Some(Evidence("archived".to_string())),
                before_lines: Some(Evidence(10)),
                after_lines: Some(Evidence(4)),
            },
            ViolationDetails::Cycle {
                relation: "implements".to_string(),
                member: "b".to_string(),
                region: Evidence("a".to_string()),
                via: Evidence("c".to_string()),
            },
            ViolationDetails::UnresolvedReference {
                relation: "references".to_string(),
                raw_target: "nope.md".to_string(),
                location: Evidence("L1".to_string()),
                cause: crate::UnresolvedCause::Missing,
                sources: Evidence(Vec::new()),
                source_protection: Evidence(crate::model::ReferenceProtection::Unknown),
                history: Some(Evidence(crate::model::TargetRecord::Recorded {
                    id: "gone".to_string(),
                })),
            },
            ViolationDetails::SupersededReference {
                relation: "references".to_string(),
                target: "adr-1".to_string(),
                location: Evidence("L1".to_string()),
                current: Evidence(vec!["adr-2".to_string()]),
                sources: Evidence(Vec::new()),
            },
            ViolationDetails::UnfinishedSupersession {
                status: Evidence("active".to_string()),
                successors: Evidence(vec!["adr-2".to_string()]),
            },
        ]
    }

    /// A message whose literal spans source lines reads correctly only while
    /// every continuation keeps its backslash — drop one and the source
    /// indentation becomes a run of spaces in the middle of the sentence a
    /// human is handed. Nothing about that fails to compile, and the values
    /// the message carries still arrive, so the assertion is on the rendered
    /// text. Every arm is checked rather than the one this was written for:
    /// the arms are separate literals maintained by hand, and pinning one
    /// leaves the others exactly as unguarded as they were.
    #[test]
    fn every_message_reads_as_one_line_of_prose() {
        let samples = one_of_every_variant();
        let schema = serde_json::to_value(schemars::schema_for!(ViolationDetails)).unwrap();
        let declared: std::collections::BTreeSet<&str> = schema["oneOf"]
            .as_array()
            .expect("a tagged enum is a oneOf")
            .iter()
            .map(|branch| branch["properties"]["type"]["const"].as_str().unwrap())
            .collect();
        let sampled: Vec<serde_json::Value> = samples
            .iter()
            .map(|details| serde_json::to_value(details).unwrap()["type"].clone())
            .collect();
        assert_eq!(
            sampled
                .iter()
                .map(|tag| tag.as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>(),
            declared,
            "every variant has a sample"
        );

        for details in samples {
            let message = details.render_message();
            assert!(
                !message.contains('\n'),
                "{details:?} renders across lines: {message:?}"
            );
            assert!(
                !message.contains("  "),
                "{details:?} renders a run of spaces: {message:?}"
            );
            assert!(
                !message.trim().is_empty(),
                "{details:?} renders no prose at all"
            );
        }
    }

    /// The one arm whose exact wording is pinned, because it is the one whose
    /// two evidence values a reader follows from finding to finding.
    #[test]
    fn a_cycle_names_its_region_and_one_edge_out_of_the_member() {
        let message = ViolationDetails::Cycle {
            relation: "implements".to_string(),
            member: "b".to_string(),
            region: Evidence("a".to_string()),
            via: Evidence("c".to_string()),
        }
        .render_message();
        assert_eq!(
            message,
            "\"b\" is caught in the 'implements' cycle at \"a\": b → c"
        );
    }
}
