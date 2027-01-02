//! A file outside the graph still naming a document the project let go.
//!
//! A document's own references are edges, which `unresolved_reference` judges
//! wherever they break. Code and instructions are no edges and have no
//! frontmatter to be judged by, so the one question asked of them is whether a
//! name they use stopped meaning anything: a document the baseline held is
//! gone, or stands at another path. Which names those are is the diff's to
//! say, so the rule judges a change and not the project as it stands;
//! `nodex history` lists what still cites every document ever removed.

use super::detail::Evidence;
use super::{Rule, RuleContext, RuleRun, Severity, SubjectUnit, Violation, ViolationDetails};
use crate::diff::Touched;

pub struct RemovedCitationRule;

impl RemovedCitationRule {
    pub(crate) const ID: &'static str = "removed_citation";
}

impl Rule for RemovedCitationRule {
    fn id(&self) -> &str {
        Self::ID
    }

    fn severity(&self) -> Severity {
        Severity::Warning
    }

    fn description(&self) -> &str {
        "Files `[citations]` names do not cite a document the change removes, or the path of \
         one it moves"
    }

    fn subject_unit(&self) -> SubjectUnit {
        SubjectUnit::Files
    }

    fn diff_aware(&self) -> bool {
        true
    }

    fn reads_citations(&self) -> bool {
        true
    }

    fn is_applicable(&self, ctx: &RuleContext<'_>) -> bool {
        ctx.broken_citations.is_some()
    }

    fn skip_reason(&self, ctx: &RuleContext<'_>) -> String {
        super::lock_skip_reason(ctx.config)
    }

    /// The diff is what broke every citation reported.
    fn touched_by(&self, _: &RuleContext<'_>, _: &Touched, _: &Violation) -> bool {
        true
    }

    fn check(&self, ctx: &RuleContext<'_>) -> RuleRun {
        let violations = ctx
            .broken_citations
            .into_iter()
            .flatten()
            .map(|broken| {
                Violation::new(
                    self.id(),
                    self.severity(),
                    None,
                    Some(broken.citation.path.clone()),
                    ViolationDetails::RemovedCitation {
                        line: Evidence(broken.citation.line),
                        cites: broken.citation.cites.clone(),
                        document: broken.document.clone(),
                        moved_to: broken.moved_to.clone(),
                    },
                )
            })
            .collect();
        let read = (ctx.graph.citations()).map_or(0, |citations| citations.files.len());
        RuleRun::new(read, violations)
    }
}
