//! Lifecycle state transitions for documents.
//!
//! Each transition rewrites a small number of frontmatter scalar fields
//! through [`crate::parser::editor::FrontmatterEditor`] — never a full
//! YAML round-trip — so the user's key order, comments, blank lines,
//! and quoting style survive intact. A status change produces a
//! one-line diff.

use jiff::civil::Date;
use std::path::Path;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::model::{Edge, Graph, ResolvedTarget};
use crate::parser::editor::{FrontmatterEditor, Scalar};
use crate::parser::frontmatter::split_frontmatter;
use crate::path_guard;

/// The status `supersede` writes. Superseding carries a structural
/// payload — a successor id plus a supersession-DAG safety check — so it
/// has a dedicated action rather than going through the generic setter.
pub const SUPERSEDED: &str = "superseded";

/// A lifecycle action. Variants carry the data their action needs
/// in-line so callers cannot supply the wrong combination of fields:
/// `supersede` structurally requires a successor; `set` carries the
/// target status; `review` carries nothing. Every reachable status
/// other than `superseded` is written through `set`, whose target is
/// validated against the project's vocabulary at the write seam — so the
/// status vocabulary lives in `nodex.toml`, never in this enum.
#[derive(Debug, Clone)]
pub enum Action {
    Supersede { successor: String },
    SetStatus { status: String },
    Review,
}

impl Action {
    /// Target status written to the document, or `None` for review.
    pub fn target_status(&self) -> Option<&str> {
        match self {
            Self::Supersede { .. } => Some(SUPERSEDED),
            Self::SetStatus { status } => Some(status),
            Self::Review => None,
        }
    }

    /// Short name for logging / JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Supersede { .. } => "supersede",
            Self::SetStatus { .. } => "set",
            Self::Review => "review",
        }
    }
}

/// Pre-flight safety check for [`Action::Supersede`].
///
/// Refuses the transition when:
/// 1. `new_id` does not exist in the graph — surfaces as
///    [`Error::MissingNode`] (`NOT_FOUND`).
/// 2. Materialising the resulting `new_id SUPERSEDES old_id` edge
///    would close a cycle in the existing supersession chain —
///    surfaces as [`Error::Cycle`] (`CYCLE_DETECTED`).
///
/// This is the seam where lifecycle guarantees that a write never
/// produces a graph the next `build` would reject — the same
/// "no silent broken graph" discipline that anchors `rename`'s
/// id-stability fix. Run this before calling [`transition`] with an
/// `Action::Supersede` payload; callers handling other actions can
/// skip it. The check is pure (no mutation, no I/O) so it costs only
/// a single DAG scan over the existing supersedes edges.
pub fn check_supersede_safe(graph: &Graph, old_id: &str, new_id: &str) -> Result<()> {
    graph.require_node(new_id)?;
    let mut edges: Vec<Edge> = graph.edges().to_vec();
    edges.push(Edge {
        references: Vec::new(),
        source: new_id.to_string(),
        target: ResolvedTarget::resolved(old_id),
        relation: "supersedes".to_string(),
        location: "lifecycle:supersede".to_string(),
    });
    crate::builder::validator::validate_supersedes_dag(&edges)
}

/// Apply a lifecycle transition to a document file. Returns whether the
/// file changed: one that already says what the action would write is left as
/// it stands. Symlinks are refused (writing through one could escape
/// the project root); the scanner still follows them on read.
///
/// The write is gated on the project built with it overlaid: the baseline
/// locks ([`crate::mutate::BaselineProbe::refusals`]) and every
/// Error-severity rule ([`crate::mutate::introduced`]). For
/// [`Action::Supersede`] callers must still run [`check_supersede_safe`]
/// beforehand: against the graph the caller holds, it refuses a successor
/// that graph does not hold (`NOT_FOUND`) and a supersession cycle
/// (`CYCLE_DETECTED`) before this function builds anything.
pub fn transition(
    root: &Path,
    rel_path: &Path,
    action: Action,
    config: &Config,
    before: &Graph,
    probe: &crate::mutate::BaselineProbe,
    today: Date,
) -> Result<bool> {
    let action_name = action.name();
    let plan = prepare_transition(root, rel_path, action, config, before, probe, today)?;
    if !plan.changes_its_file() {
        return Ok(false);
    }

    // Symmetric immutability guard, asked of the rules rather than of a
    // hand-picked field list: the terminal guard above already blocks
    // `set`/`supersede` on a terminal doc, but `review` is exempt from it and
    // writes `reviewed` — which a rule may freeze once a doc is terminal.
    // Asking the rules over the proposed document means lifecycle never writes
    // a field its own `check` then flags, and never has to declare in advance
    // which fields its action touches. With an inert probe the rules are inert
    // and so is this guard.
    let proposal = [(
        rel_path.to_path_buf(),
        crate::builder::scanner::Proposed::Content(plan.content.clone()),
    )];
    if let Some(refusal) = probe
        .refusals(root, config, &proposal, today)?
        .refusing(rel_path)
    {
        return Err(refusal.error(format!("lifecycle {action_name}")));
    }

    // The whole registry, over the project this transition produces. The
    // guards above each answer for one family the action was built around;
    // a status change reaches every rule that reads a status.
    let introduced = crate::mutate::introduced(
        root,
        config,
        before,
        &crate::mutate::Restated::default(),
        &proposal,
        crate::mutate::ProposalDiff::Configured,
        probe,
        today,
    )?;
    if let Some(refusal) = introduced.refusal(format!("lifecycle {action_name}")) {
        return Err(refusal);
    }

    crate::mutate::write_plan(root, &plan)?;
    Ok(true)
}

/// Prepare a lifecycle change without writing or judging an incomplete batch.
pub fn prepare_transition(
    root: &Path,
    rel_path: &Path,
    action: Action,
    config: &Config,
    before: &Graph,
    probe: &crate::mutate::BaselineProbe,
    today: Date,
) -> Result<crate::mutate::Planned> {
    let abs_path = root.join(rel_path);

    if path_guard::is_symlink(&abs_path) {
        return Err(Error::SymlinkTarget(rel_path.to_path_buf()));
    }

    let standing = std::fs::read_to_string(&abs_path).map_err(|source| Error::Io {
        path: abs_path.clone(),
        source,
    })?;
    let revision = crate::hash::sha256_hex(&standing);
    crate::mutate::ensure_source_revision(root, before, rel_path, &revision)?;
    let content = crate::parser::frontmatter::canonicalize(&standing);

    let (yaml_opt, body) = split_frontmatter(&content).map_err(|source| Error::Parse {
        path: abs_path.clone(),
        source,
    })?;
    let Some(yaml_str) = yaml_opt else {
        return Err(Error::FrontmatterAbsent(abs_path));
    };

    // Whole-document parse failures refuse — there is no frontmatter to edit
    // — but a *field*-level parse issue does not: the editor rewrites the
    // fields the action names and leaves every other line exactly as it found
    // it, so a malformed `created:` is still malformed afterwards and `check`
    // still flags it. Refusing here would refuse a transition over a violation
    // the document already carried, which the general gate below is written
    // to allow.
    crate::parser::frontmatter::parse_frontmatter(rel_path, &content).map_err(|e| match e {
        Error::Parse { source, .. } => Error::Parse {
            path: abs_path.clone(),
            source,
        },
        other => other,
    })?;

    let mut editor = FrontmatterEditor::parse(yaml_str, &abs_path)?;

    // What this document *is*, read the way the graph reads it.
    //
    // The editor is a line reader: it answers with the text on the line, so
    // `status: ~` reads as `"~"` where the parser reads YAML null and the
    // graph fills the status its kind starts at. Every guard below asks about the
    // document the project holds, not about its spelling, so every guard
    // reads it from here — one parse, the same one `check` performs — while
    // the editor stays what it is good at, which is writing.
    let parse_config = crate::parser::ParseConfig::new(config);
    let node = crate::parser::parse_document(rel_path, &content, &parse_config)?.node;
    // The id anchors error messages on the *node* the user operated on
    // rather than its on-disk path.
    let node_id = node.id.clone();
    let current_status = node.status.as_str().to_string();

    if config.is_terminal(&current_status) && !matches!(action, Action::Review) {
        let to = action
            .target_status()
            .expect("non-Review action always has a target status");
        return Err(Error::Transition {
            node_id,
            because: format!("{current_status:?} is terminal, and no command leaves one"),
            from: current_status,
            to: to.to_string(),
        });
    }

    // Refuse — before writing — any action whose target status this
    // document's kind does not allow, so the tool never produces a doc
    // its own `check` would reject (the self-consistency invariant),
    // while a project only needs to allow the statuses for the actions
    // it actually uses. The kind comes from the document itself
    // (frontmatter, else path inference), matching how the builder
    // classifies it.
    // A status the operator named is an argument the vocabulary refuses; the
    // one `supersede` writes is the config's to allow.
    if let Some(target) = action.target_status() {
        let allowed = config.allowed_statuses_for(node.kind.as_str());
        if !allowed.iter().any(|s| s == target) {
            let kind = node.kind.as_str();
            return Err(match action {
                Action::SetStatus { .. } => Error::InvalidArgument(format!(
                    "lifecycle set --status {target:?} names a status kind {kind:?} does not \
                     allow ({allowed:?}); pick one of them, or add {target:?} to \
                     statuses.allowed (or the kind's status enum)"
                )),
                _ => Error::Config(format!(
                    "lifecycle {} writes status {target:?}, but kind {kind:?} does not allow it; \
                     add {target:?} to statuses.allowed (or the kind's status enum) to enable \
                     this action",
                    action.name(),
                )),
            });
        }
    }

    // And any move the project's declared lifecycle does not name, judged as
    // the step this write would commit. The gate below reaches the same
    // finding; refusing here answers it with the transition refused rather
    // than a rule's prose, the code a caller dispatches on.
    if let Some(target) = action.target_status()
        && let Some(from) = probe.undeclared_move(
            config,
            &node_id,
            rel_path,
            node.kind.as_str(),
            &current_status,
            target,
        )
    {
        return Err(Error::Transition {
            node_id,
            from,
            to: target.to_string(),
            because: format!(
                "[[statuses.flow]] of kind {:?} declares no such move",
                node.kind.as_str()
            ),
        });
    }

    let today_field = today.to_string();
    // `updated` is bookkeeping a status move adds on its own, not what was
    // asked for, so a kind that forbids the field moves without it.
    let stamps_updated = !config
        .forbidden_for(node.kind.as_str())
        .iter()
        .any(|f| f == "updated");

    match action {
        Action::Supersede { successor } => {
            editor.set("status", SUPERSEDED);
            editor.set("superseded_by", &successor);
            if stamps_updated {
                editor.set("updated", &today_field);
            }
        }
        // A status the document already states is no move, and nothing of it
        // was updated.
        Action::SetStatus { status }
            if editor.scalar("status") == Scalar::Value(status.as_str().into()) => {}
        Action::SetStatus { status } => {
            editor.set("status", &status);
            if stamps_updated {
                editor.set("updated", &today_field);
            }
        }
        Action::Review => {
            // Monotonicity guard: refuse a review that would push the
            // `reviewed` date backward. A future-dated value already
            // on disk (`reviewed: 2030-01-01` from a clock-skew commit
            // or an intentional approved-through marker) carries real
            // information; silently replacing it with today would
            // erase that. Surface as `Error::Transition` with a
            // descriptive `from → to` so the operator sees exactly
            // what the existing value was.
            if let Scalar::Value(existing) = editor.scalar("reviewed")
                && let Ok(existing_date) = crate::calendar::parse_day(&existing)
                && existing_date > today
            {
                return Err(Error::Transition {
                    node_id,
                    from: existing.to_string(),
                    to: today_field,
                    because: "`reviewed` is later than today, and a review does not move it back"
                        .into(),
                });
            }
            editor.set("reviewed", &today_field);
        }
    }

    let rendered = editor.render();
    if rendered == yaml_str {
        let content = standing.clone();
        return Ok(crate::mutate::Planned::verbatim(
            rel_path.to_path_buf(),
            content,
            &standing,
        ));
    }
    let new_content = format!("---\n{rendered}---\n{body}");
    Ok(crate::mutate::Planned::replacing(
        rel_path.to_path_buf(),
        new_content,
        &standing,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transition_rejects_a_revision_changed_after_graphing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let path = Path::new("docs/a.md");
        let original = "---\nid: original\ntitle: A\nkind: generic\nstatus: active\n---\nBody\n";
        std::fs::write(root.join(path), original).unwrap();
        let config = Config::default();
        let before = crate::builder::build_with_overlay(root, &config, &[]).unwrap();
        let probe = crate::mutate::BaselineBinding::resolve(root, &config)
            .unwrap()
            .snapshot(|_, _| unreachable!(), || Ok(None))
            .unwrap();
        let changed = original.replace("id: original", "id: replacement");
        std::fs::write(root.join(path), &changed).unwrap();
        let result = transition(
            root,
            path,
            Action::Review,
            &config,
            &before.graph,
            &probe,
            jiff::civil::date(2026, 9, 30),
        );
        assert!(matches!(result, Err(Error::WriteConflict(_))), "{result:?}");
        assert_eq!(std::fs::read_to_string(root.join(path)).unwrap(), changed);
    }
}
