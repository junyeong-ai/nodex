//! Typed advisory warnings — the non-fatal counterpart to
//! [`crate::error::Error`].
//!
//! Every warning the build or a CLI command surfaces carries a stable
//! [`WarningCode`] an agent branches on, plus the rendered human detail
//! in `message`. This mirrors the `error.code` discipline on the failure
//! plane: a consumer matches the closed `code` vocabulary instead of
//! regex-ing prose. Optional typed `details` carries actionable evidence;
//! `message` supplies the readable context. The published
//! `code` set is exported by `nodex export diagnostics`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The closed category of an advisory [`Warning`]. Adding a warning means
/// adding a variant here, so the vocabulary a consumer codegens stays
/// exhaustive.
///
/// Each variant's doc states the rule the code stands for, never one
/// emitter's instance, because a code outlives the situation it was minted
/// for: several of these acquired a second and third emitter whose remedy
/// differs from the first, and a description written from the original read
/// as a claim the code no longer makes. Adding an emission site therefore
/// means reading the variant's doc against *every* site (`grep` for the
/// variant) and widening it to the rule they share — or, where they share
/// too little, saying so, as [`Self::BaselineInert`] does. The published
/// glosses in the skill are copies of these, so a description that drifts
/// here drifts everywhere a consumer reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    /// What was read and what the project governs did not line up: a
    /// declaration that selected nothing (a `scope.include` or `identity`
    /// glob matching no file, a `scope.exclude` that kept nothing out), a
    /// document no `identity` rule names, a part
    /// of the tree the walk never read (an undescended directory symlink, an
    /// empty scan), a document that did not parse and so is in no query's
    /// answer, or a path handed to `check --content` that the scope does
    /// not admit — where a clean verdict certifies nothing at all.
    ///
    /// Stated as the relation rather than as a list of causes, because each
    /// is the same gap seen from one side or the other. Which side — and so
    /// whether the config or the argument is what to correct — is the
    /// message's to say.
    ScopeCoverage,
    /// A cache — the build's parse cache, or the drift history `check`
    /// keeps — could not be read as one, or could not be persisted; the
    /// next run redoes that work from scratch (correct, just slower).
    ///
    /// A cache discarded because it does not describe this project says
    /// nothing — a foreign schema version, a parse surface the config has
    /// since changed, a history kept by another binary. Each is the expected
    /// invalidation after an edit or an upgrade rather than a fault, and
    /// costs a cold rebuild rather than an answer.
    Cache,
    /// A write landed carrying Error-severity findings it introduced, which
    /// the seam reports rather than refuses: a `scaffold` written from config
    /// defaults alone, whose findings on its own new document are the
    /// placeholders left to fill in. `nodex check` goes on reporting them
    /// until the document is completed; one message per finding, in the
    /// words `CONTENT_VIOLATIONS` would refuse with.
    ViolationsIntroduced,
    /// A write left a document under a different id than it had: references
    /// naming the old id no longer resolve to it, and the immutability
    /// baseline, which pairs records by id, holds nothing under the new one.
    /// `rename` of a document with no frontmatter to anchor its path-derived
    /// id in; the message names both ids and how to keep the old one.
    IdChanged,
    /// `rename` took a document to where its path gives it another kind: what
    /// the config declares for the old one, locks, flow and schema, holds it no
    /// longer. The message names both kinds and how to keep the old one.
    KindChanged,
    /// The running binary falls outside the project's pinned
    /// `meta.nodex_version` range.
    BinaryCompat,
    /// The violations on screen are not the set the invocation describes,
    /// and they come apart in either direction: `--severity` shows a single
    /// severity of everything that was judged, while a `--since` ref that
    /// does not carry the project judged the whole project instead of the
    /// slice asked for.
    ///
    /// The verdict is never what moved. `has_errors` and the exit code are
    /// drawn from every violation the rules judged, so a display filter can
    /// narrow the list without narrowing the answer — which is the whole
    /// reason a filter is safe to offer on a gate.
    GateSuppression,
    /// A git ref was leaned on and had nothing at the point it was asked
    /// about, in one of three shapes: a configured immutability baseline that
    /// could not engage at all (the root is not a git work tree, the ref does
    /// not carry the project), so no lock was enforced; a document the
    /// baseline holds no node for, so the locks are inert for that document
    /// while engaged over the rest; or, on the comparison plane (`diff` /
    /// `impact`, where no immutability baseline is in play), a path the ref
    /// does not record, so one side of the comparison is missing it.
    ///
    /// The name is the sharpest of the three rather than the whole. What they
    /// share is that a report is narrower than it reads, and only the message
    /// can say where the narrowing happened.
    BaselineInert,
    /// The similarity target carries no positively-weighted signal.
    RankingUnscored,
    /// An edit did not land the way the command meant it to, in one of two
    /// shapes that read very differently.
    ///
    /// Either something stood between the command and the edit — a symlink,
    /// an immutability lock, an unclosed fence, an unreadable path, a
    /// mid-flight change, no acceptable rewrite — and what it would have
    /// changed stands as it was. A `retarget` says which reference kept its
    /// target; a `migrate` says which file went unwritten. Or the write landed
    /// and took a reference somewhere the command could not follow it:
    /// `rename` moving a document out from under a relative reference it
    /// could not repoint.
    ///
    /// The second splits by what the reference names afterwards. A *different
    /// valid document* is the one to read closely: the command succeeded and
    /// the graph it produced is valid, so nothing downstream has anything to
    /// say and this warning is the only place it is said. *Nothing* surfaces
    /// on the next build as an unresolved edge that `query issues` counts —
    /// never as a `check` error, because a project whose
    /// `[[detection.unresolved_policy]]` calls that cause an error is one
    /// whose write gate refuses the move outright, and then there is no
    /// warning to read. So the warning says the command gave up on a
    /// reference the project tolerates losing, a build before anything else
    /// mentions it.
    FileSkipped,
    /// A mutation preserved a reference that was not its to move: by the
    /// retarget or rename policy declared for it, because it records what was
    /// so when it was written, or because its document would come to name
    /// itself.
    ///
    /// Its own code rather than a [`Self::FileSkipped`] whose message happens
    /// to ask for nothing: a consumer branches on the vocabulary, so "I could
    /// not do this" and "I was never going to do this here" cannot share one.
    /// Nothing downstream asks for a repair either — the reference goes on
    /// naming a document that still exists, or one its policy row tolerates —
    /// so the command is the only place the choice is known.
    ReferenceKept,
    /// History the step rules needed could not be read, so the records it
    /// would have answered for are counted rather than judged (`unjudged`).
    /// Either a shallow clone's cut hides it, which fetching the history
    /// behind it restores, or a commit's tree is one the build refuses under
    /// today's config — two documents whose ids resolve the same way while a
    /// merge holds both, say — which nothing short of rewriting that commit
    /// could make readable, and a run today is not the place to demand that.
    HistoryUnread,
    /// A listing asked a question by a detection threshold the project does
    /// not declare, so it measured nothing and its empty answer says nothing
    /// about the documents: `query stale` without `detection.stale_days`.
    /// Raised where the question is asked rather than on every run, because
    /// a project that omits a threshold has opted out of what it measures.
    ThresholdUndeclared,
    /// A write created a document that references history recorded to a
    /// removed one now bind to: unresolved before it, with
    /// `history: recorded`, and resolved to the new document after it.
    ///
    /// Its own code because nothing else reports it. The graph the write
    /// leaves is valid and every reference resolves, so no rule has a finding
    /// to make, and a `history` policy row that classified those references
    /// no longer sees them.
    HistoryRebound,
    /// A write replaced the whole of a file already at its path, or under
    /// `--dry-run` would: `scaffold --force`.
    FileReplaced,
    /// The change asked about does not start where the ref naming it says:
    /// git could not establish where the two lines parted, so the ref as it
    /// stands took its place, or named several such commits, or the later ref
    /// holds nothing the earlier one does not.
    ChangeStart,
    /// Errors stand in the project that a `--since` report does not answer
    /// for, and that `has_errors` and the exit code therefore leave out.
    OutsideRange,
    /// `nodex.toml` differs between the two commits compared. Both are read
    /// under the later one, so what the config's own change did shows in
    /// neither.
    ConfigChanged,
    /// Something the question names was not found where it was looked for: a
    /// path nothing stands at, a tag or a field value no document holds, an
    /// id no revision read carries. An empty answer beside it is as likely a
    /// slip of the question.
    UnmatchedTerm,
}

impl WarningCode {
    /// Every code, in declaration order — the published vocabulary
    /// `export diagnostics` emits. Keep it complete: the exhaustive
    /// `match` in `all_is_exhaustive` forces a new variant into the *match
    /// arms*, and the length assert beside it is the actual completeness
    /// guard for this slice — bump it with every variant.
    pub const ALL: &'static [WarningCode] = &[
        Self::ScopeCoverage,
        Self::Cache,
        Self::ViolationsIntroduced,
        Self::IdChanged,
        Self::KindChanged,
        Self::BinaryCompat,
        Self::GateSuppression,
        Self::BaselineInert,
        Self::RankingUnscored,
        Self::FileSkipped,
        Self::ReferenceKept,
        Self::HistoryUnread,
        Self::ThresholdUndeclared,
        Self::HistoryRebound,
        Self::FileReplaced,
        Self::ChangeStart,
        Self::OutsideRange,
        Self::ConfigChanged,
        Self::UnmatchedTerm,
    ];
}

/// A non-fatal advisory: a stable [`WarningCode`] plus its rendered
/// detail. Lives at the envelope level (`{ ok, data, warnings }`), never
/// inside `data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Warning {
    pub code: WarningCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<WarningDetails>,
}

/// Structured evidence needed to act on an advisory without reading prose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WarningDetails {
    RankingUnscored {
        count: usize,
        reason: RankingExclusion,
    },
    /// The documents an answer leaves out because they did not parse.
    UnparsedDocuments { paths: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum RankingExclusion {
    TargetWithoutSignals,
}

impl Warning {
    /// Construct a warning from its category and rendered detail.
    pub fn new(code: WarningCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: WarningDetails) -> Self {
        self.details = Some(details);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_is_exhaustive() {
        // The exhaustive match forces a newly added variant into the match
        // arms (a compile error otherwise) — but it cannot force it into
        // `ALL`, which the loop only ever walks. The two asserts below are
        // the real `ALL`-completeness guard: the unique count rejects a
        // duplicate entry masking a missing one, and the length pins the
        // total — bump it with every variant.
        for code in WarningCode::ALL {
            match code {
                WarningCode::ScopeCoverage
                | WarningCode::Cache
                | WarningCode::ViolationsIntroduced
                | WarningCode::IdChanged
                | WarningCode::KindChanged
                | WarningCode::BinaryCompat
                | WarningCode::GateSuppression
                | WarningCode::BaselineInert
                | WarningCode::RankingUnscored
                | WarningCode::FileSkipped
                | WarningCode::ReferenceKept
                | WarningCode::HistoryUnread
                | WarningCode::ThresholdUndeclared
                | WarningCode::HistoryRebound
                | WarningCode::FileReplaced
                | WarningCode::ChangeStart
                | WarningCode::OutsideRange
                | WarningCode::ConfigChanged
                | WarningCode::UnmatchedTerm => {}
            }
        }
        for (i, a) in WarningCode::ALL.iter().enumerate() {
            for b in &WarningCode::ALL[i + 1..] {
                assert_ne!(a, b, "WarningCode::ALL has a duplicate entry");
            }
        }
        assert_eq!(WarningCode::ALL.len(), 19);
    }

    #[test]
    fn code_serializes_snake_case() {
        let w = Warning::new(WarningCode::GateSuppression, "hid 1");
        let v = serde_json::to_value(&w).unwrap();
        assert_eq!(v["code"], "gate_suppression");
        assert_eq!(v["message"], "hid 1");
    }
}
