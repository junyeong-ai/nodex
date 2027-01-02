use anyhow::{Context, Result};
use clap::Args;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::civil::Date;
use nodex_core::Config;
use nodex_core::builder::scanner::Proposed;
use nodex_core::command_result::{IdStability, RenameResult};
use nodex_core::error::Error as CoreError;
use nodex_core::parser::Completion;
use nodex_core::parser::editor::FrontmatterEditor;
use nodex_core::parser::frontmatter::{
    Notation, canonicalize, parse_frontmatter, split_frontmatter,
};

use crate::format::emit_batch_write;

/// Args for `nodex rename`.
#[derive(Args)]
pub struct RenameArgs {
    /// Source path (relative to root).
    pub old: String,
    /// Target path (relative to root).
    pub new: String,
    /// Print the plan as JSON without moving or rewriting any file
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub baseline: super::baseline::BaselineArg,
}

pub fn run(
    root: &Path,
    args: RenameArgs,
    pretty: bool,
    today: Date,
) -> Result<std::process::ExitCode> {
    let mut config = nodex_core::load_project(root)?;
    args.baseline.apply_to(&mut config);
    // The version pin gates writing, not previewing: a dry run carries the
    // advisory like any read.
    let mut warnings = Vec::new();
    if args.dry_run {
        warnings.extend(nodex_core::binary_compat_warning(&config));
    } else {
        nodex_core::ensure_binary_compatible(&config)?;
    }

    // The one canonical normalization every user-supplied document path
    // gets (symmetric with `check --content` and `scaffold`): fold `\`
    // to `/`, refuse traversal / absolute forms, collapse `.` segments.
    // Everything downstream — id inference, the destination probe,
    // reference rewriting, the move itself — keys on these strings, so
    // the probe verdict, the moved artifact, and the next scan can
    // never disagree about which document was named.
    let old_norm = nodex_core::path_guard::normalize_doc_path(root, &args.old)?;
    let new_norm = nodex_core::path_guard::normalize_doc_path(root, &args.new)?;
    let old_path = old_norm.as_str();
    let new_path = new_norm.as_str();

    let old_rel = Path::new(old_path);
    let new_rel = Path::new(new_path);
    let old_abs = root.join(old_path);
    let new_abs = root.join(new_path);

    // `reject_traversal` above is the lexical half of the guard; this
    // is the filesystem half, applied to BOTH ends of the move
    // (symmetric guards): a lexically clean path can still escape root
    // through a symlinked ancestor directory. An escaping *source*
    // would pull an out-of-root file into the project (exfiltration
    // via `fs::rename`); an escaping *destination* would push a
    // project file out. Checked before any directory creation or the
    // move itself, so a refused rename leaves no trace — not even an
    // empty directory chain.
    nodex_core::path_guard::reject_outside_root(root, &old_abs)?;
    nodex_core::path_guard::reject_outside_root(root, &new_abs)?;

    if !old_abs.exists() {
        return Err(CoreError::MissingSource {
            from: old_norm,
            at_destination: new_abs.is_file().then_some(new_norm),
        }
        .into());
    }
    // rename moves a single file. A directory source would slide a
    // whole tree past every per-document guarantee — the destination
    // gate, id anchoring, and reference rewriting all reason about one
    // file — silently dangling every reference into the tree. Refuse
    // loudly; `symlink_metadata` so a symlinked directory can't dodge
    // the guard while a file symlink (moved as the link itself, the
    // documented behavior) still passes.
    let old_meta = std::fs::symlink_metadata(&old_abs).map_err(|source| CoreError::Io {
        path: old_abs.clone(),
        source,
    })?;
    if old_meta.is_dir() {
        return Err(CoreError::InvalidArgument(format!(
            "rename moves a single file; {old_path:?} is a directory — move the files in it \
             one at a time, so that what names each is rewritten"
        ))
        .into());
    }
    // `symlink_metadata`, like the source above: the question is whether the
    // destination name is taken, and `exists` answers whether it *resolves*.
    // A symlink pointing at nothing is an entry someone made, and the move
    // below is a raw `fs::rename` — it would replace the link without a word.
    if std::fs::symlink_metadata(&new_abs).is_ok() {
        return Err(CoreError::Exists(new_abs).into());
    }

    // The scope as it really is *before* the move, scanned while the
    // file still lives at `old_path`. It decides whether the source is
    // a graph document at all, and later lets `rewrite_references`
    // resolve each link's pre-rewrite binding so it rewrites exactly
    // the links the build bound to `old_path` — leaving a link bound to
    // a different file (e.g. a bare sibling shadowing the renamed
    // `.md`) untouched.
    let pre_move_scan = nodex_core::builder::scanner::scan_scope(root, &config)
        .context("pre-move scope scan failed")?;
    let pre_move_scope: BTreeSet<String> = pre_move_scan
        .paths
        .iter()
        .map(|p| nodex_core::path_guard::forward_string(p))
        .collect();

    // A followed link gives one document several names, and the graph carries
    // one. Moving it by a name the graph does not carry reads as an untracked
    // source — a plain move, no reference rewriting — so the real file leaves
    // and every reference to the name in use dangles.
    if let Some((_, named)) = pre_move_scan
        .aliases
        .iter()
        .find(|(unused, _)| unused == Path::new(old_path))
    {
        return Err(CoreError::InvalidArgument(format!(
            "source {old_path:?} names the document the graph carries as {:?}; use that path so \
             its references can be rewritten",
            nodex_core::path_guard::forward_string(named)
        ))
        .into());
    }

    // A source outside scope has no node, so there is no destination gate and
    // no id to anchor: those protect a *tracked* document, which a spot the
    // scan would not admit would silently drop from the graph. What names the
    // file by its path — a `covers`, a link to an image — follows it either way.
    let old_forward = nodex_core::path_guard::forward_str(old_path);
    let source_tracked = pre_move_scope.contains(&old_forward);

    // The document as the move will leave it, decided before anything is
    // written. Every pre-move question is asked of *these* bytes: they are
    // what the destination will hold, and an anchored id is a difference the
    // scope probe and the lock gate below both have to see.
    let moved = source_tracked
        .then(|| plan_moved_document(root, &old_abs, old_rel, new_rel, &config))
        .transpose()?;

    let mut skipped: Vec<String> = Vec::new();

    // What the destination will hold, for a source the graph carries and one
    // it does not alike: every rename proposes the same project — this file's
    // content at the new path, and nothing at the old one. A path outside the
    // graph today can land inside it (a draft moved into `docs/`), so the gate
    // below has to be asked either way.
    let destination = match &moved {
        Some(moved) => match &moved.destination {
            Proposed::Content(content) => Proposed::Content(content.clone()),
            // Only a moved symlink resolves to nothing, and for a document the
            // graph carries that ends the rename: the move would put it out of
            // the project's reach entirely.
            Proposed::Opaque | Proposed::Absent => {
                return Err(CoreError::InvalidArgument(format!(
                    "rename destination {new_path:?} would not be graphed — it is a symlink, and \
                     moving the link leaves its target unreachable from there (a relative target \
                     resolves against the new parent) — move the document the link points at, or \
                     repoint the link first"
                ))
                .into());
            }
        },
        None => untracked_destination(
            root,
            &config,
            &old_abs,
            old_path,
            new_rel,
            new_path,
            &mut skipped,
        )?,
    };

    // The scope as the move leaves it, modelled through the same scope
    // authority the build uses: the moved document's bytes are overlaid at
    // the destination, and the source path is absent. Nothing has been
    // written, so this is also the world every gate below is asked about.
    let move_overlay: Vec<(std::path::PathBuf, Proposed)> = vec![
        (new_rel.to_path_buf(), destination.clone()),
        (old_rel.to_path_buf(), Proposed::Absent),
    ];
    let destination = match destination {
        Proposed::Content(content) => Some(content),
        Proposed::Opaque | Proposed::Absent => None,
    };
    let post_move_scan =
        nodex_core::builder::scanner::scan_scope_with_overlay(root, &config, &move_overlay)
            .context("destination scope probe failed")?;

    if moved.is_some() && !post_move_scan.paths.iter().any(|p| p == new_rel) {
        return Err(CoreError::InvalidArgument(format!(
            "rename destination {new_path:?} would not be graphed — {}",
            unadmitted_cause(&post_move_scan, new_rel)
        ))
        .into());
    }

    // The project as it stands — what every gate below compares against, and
    // the graph the baseline is asked to pair its records with by id.
    let before = nodex_core::builder::build_with_overlay(root, &config, &[])
        .context("graph build failed")?;

    // Immutability lock probe: the baseline snapshot a `check` against
    // `immutable_baseline` would diff against, resolved once for the
    // command. Outside a git work tree (or with no baseline) those rules
    // are inert for `check`, so the probe is inert too — the mutation
    // seam consults it per file, and the advisory rides the envelope
    // whether or not this rename had references to rewrite.
    //
    // Resolved before anything is written. A rename is a move plus a
    // reference rewrite, and the move is the half that cannot be undone:
    // a baseline that refuses the run must refuse it while the tree is
    // still untouched, not between the two halves.
    let probe = super::git_checkout::write_baseline(root, &config)?;

    // The move itself is a mutation the rules judge, and this is the only side
    // of it where a refusal can be honoured.
    //
    // A move writes no bytes, so nothing about it is expressible as a rewrite —
    // and a gate that only sees rewrites cannot see it at all. What it does
    // change is the document's *path*, and every field config derives from a
    // path moves with it: `kind` through `identity.kind_rules`, `title` through
    // the stem. A `frontmatter_immutable` lock on either of those fires at
    // check time on a terminal document that crossed a rule boundary, so the
    // seam has to refuse the move for the same reason it refuses a rewrite.
    // The project the move produces. Asked for by the lock gates below —
    // of every move, not only of a document the graph carries, because a
    // source outside the graph still lands somewhere and the path it lands
    // on may hold a record the baseline froze — and asked again by the
    // rebase, which reads every reference of the moved document against
    // where it will stand. That it is graphable at all is a question of
    // its own, not a side effect of asking about locks, which a project
    // with no baseline never asks.
    let proposed = nodex_core::builder::build_documents_with_overlay(root, &config, &move_overlay)
        .context("the project this move would produce does not build")?;

    {
        let refusals = probe.refusals(root, &config, &move_overlay, today)?;
        // Two refusals with different causes and different remedies, so they
        // are reported apart. A rule the moved document would carry is about
        // the state the move leaves it in; a destroyed record is about the
        // record ceasing to exist, which no field change describes.
        if let Some((path, lock)) = refusals.destroyed() {
            let record = nodex_core::path_guard::forward_string(path);
            return Err(CoreError::Locked {
                subject: format!("rename of {old_path:?} to {new_path:?}"),
                reason: format!(
                    "it would leave the baseline record at {record:?} with nothing carrying its \
                     id, and it is frozen ({lock}). A record travels under its id: give the \
                     document an explicit `id:` if this one is derived from its path, or move it \
                     where it stays readable"
                ),
            }
            .into());
        }
        // A frozen record the project no longer holds anywhere is invisible to
        // every rule — `check` reads its replacement as a removal plus an
        // addition and consumes neither — so the baseline is asked directly,
        // exactly as `scaffold` asks before writing to such a path. Landing a
        // document on it replaces frozen history whatever the bytes came
        // from, and the remedy is the same: supersede the record.
        //
        // Asked by id, of the project the move produces — the same graph
        // `scaffold` asks. A record travels under its id, so one that merely
        // *moved* has left its path free; and a move that carries the record
        // back onto its own path loses nothing, which the project as it
        // stands cannot say because the record is missing from it either way.
        if let Some(lock) = probe.frozen_record_lost(new_rel, &proposed.graph, &config) {
            return Err(nodex_core::Refusal::replacing_frozen(
                format!("rename of {old_path:?} to {new_path:?}"),
                &lock,
            )
            .into());
        }
        if let Some(refusal) = refusals
            .refusing(new_rel)
            .or_else(|| refusals.refusing(old_rel))
        {
            return Err(refusal
                .error(format!("rename of {old_path:?} to {new_path:?}"))
                .into());
        }
    }

    let id_change = moved.as_ref().and_then(RewrittenDocument::id_change);
    let mut offered_before = nodex_core::builder::resolver::Bindings::of_build(&before);
    if let Some(change) = id_change {
        offered_before = offered_before.with_id_at(&old_forward, change.to);
    }
    let offered_after = nodex_core::builder::resolver::Bindings::of_build(&proposed);
    // History is read only for a project that keeps some references as written.
    let mut policies = config.detection.unresolved_policy.iter();
    let history = policies
        .any(|row| row.rename == nodex_core::RepointPolicy::Keep)
        .then(|| probe.history(root, &config))
        .transpose()?;
    let kept_references = history.map(|history| {
        nodex_core::query::issues::KeptReferences::new(
            &config,
            history,
            nodex_core::builder::scanner::ProjectFiles::proposed(root, &move_overlay),
            &offered_after,
        )
    });

    // Every reference the move invalidates, planned while the tree is still
    // untouched. Which of them can be repointed is knowable here — a lock, a
    // symlink, an unsplittable fence each refuse a rewrite for reasons the
    // move does not change — so the project this rename really produces is
    // knowable too, and the gate below can still refuse it.
    let mut kept: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut respelled: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let unparsed: BTreeSet<&str> = (before.graph.parse_failures().iter())
        .map(|failure| failure.path.as_str())
        .collect();
    let post_move_scope: BTreeSet<String> = post_move_scan
        .paths
        .iter()
        .map(|p| nodex_core::path_guard::forward_string(p))
        .collect();
    // A document of the graph on either side of the move is read for its own
    // references, and so is any file the project parses as one.
    let carries_references = source_tracked
        || post_move_scope.contains(&nodex_core::path_guard::forward_string(new_rel))
        || (config.parser.extensions.iter()).any(|extension| old_path.ends_with(extension));
    let plans = plan_all_references(
        root,
        &config,
        old_rel,
        new_rel,
        destination.as_deref().filter(|_| carries_references),
        &post_move_scope,
        nodex_core::builder::resolver::Worlds {
            before: &offered_before,
            after: &offered_after,
        },
        |path| {
            let source = before.graph.node_by_path(path)?;
            Some((source, kept_references.as_ref()?))
        },
        &unparsed,
        &mut kept,
        &mut respelled,
        &mut skipped,
    )?;

    // One lock gate for the whole rename: a rename that repoints N referrers
    // is one atomic edit, and asking per file would judge each against a
    // project the other rewrites had not landed in yet. The move is part of
    // the proposal, so each rewrite is judged in the project it lands in.
    let kinds: BTreeMap<std::path::PathBuf, PlanKind> = plans
        .iter()
        .map(|(plan, kind)| (plan.rel_path.clone(), *kind))
        .collect();
    let narrowing = nodex_core::narrow(
        &probe,
        root,
        &config,
        &move_overlay,
        plans.into_iter().map(|(plan, _)| plan).collect(),
        today,
    )
    .context("the immutability locks could not be evaluated")?;
    let held_back: BTreeSet<std::path::PathBuf> =
        (narrowing.held.iter().map(|held| held.rel_path.clone())).collect();
    let mut locked: Vec<String> = Vec::new();
    for held in narrowing.held {
        let shown = nodex_core::path_guard::forward_string(&held.rel_path);
        locked.push(match &held.kept {
            nodex_core::Kept::Whole(lock) => format!("{shown} ({lock})"),
            nodex_core::Kept::Parts(parts) => {
                format!("{} of {shown}", nodex_core::named_parts(parts))
            }
        });
        let inbound = matches!(kinds[&held.rel_path], PlanKind::Inbound);
        skipped.push(match held.kept {
            // The moved document is composed rather than edited, so a lock
            // costs it the whole rebase — there is no part of it to keep back.
            nodex_core::Kept::Whole(lock) if !inbound => format!(
                "{shown} carries references that need rebasing but is locked ({lock}); it was \
                 not rewritten, so each still reads from where the file stood"
            ),
            nodex_core::Kept::Whole(lock) => format!(
                "{shown} references the renamed file but is locked ({lock}); it was not \
                 rewritten, so it still names the old path"
            ),
            nodex_core::Kept::Parts(parts) => format!(
                "{shown} was rewritten, except in {}, which is locked, so the reference there \
                 still names the old path",
                nodex_core::named_parts(&parts)
            ),
        });
    }
    let mut writable = narrowing.writable;

    // No lock holds a file that is no document, so what cites the moved one by
    // its path is repointed beside the narrowed batch.
    let repointed = match source_tracked {
        true => nodex_core::citations::repoint(root, &before.graph, old_path, new_path)?,
        false => Vec::new(),
    };
    let cited_anew: BTreeSet<String> = repointed.iter().map(|r| r.citing.clone()).collect();

    // The project this rename really produces — the move, plus exactly the
    // rewrites that will land. A reference the seam could not repoint is in
    // it as the stale reference it will be, so the gate answers for the
    // rename as performed rather than as intended.
    writable.extend(repointed.into_iter().map(|repointed| repointed.plan));
    let mut final_proposal = move_overlay.clone();
    for plan in &writable {
        overlay_with(&mut final_proposal, plan);
    }
    respelled.retain(|path, _| !held_back.contains(Path::new(path)));
    if let Some(own) = respelled.remove(new_path) {
        respelled.insert(old_forward.clone(), own);
    }
    let introduced = nodex_core::introduced(
        root,
        &config,
        &before.graph,
        &nodex_core::Restated {
            id: id_change,
            references: respelled,
        },
        &final_proposal,
        nodex_core::ProposalDiff::Configured,
        &probe,
        today,
    )
    .context("the project this rename would produce could not be checked")?;
    if let Some(refusal) = introduced.refusal(format!("rename of {old_path:?} to {new_path:?}")) {
        let mut refusal = anyhow::Error::from(refusal);
        if !locked.is_empty() {
            refusal = refusal.context(format!(
                "a lock kept the rename from rewriting {}",
                locked.join(", ")
            ));
        }
        if let Some(change) = id_change {
            refusal = refusal.context(format!(
                "{old_path} has no frontmatter, so the move takes its id from {:?} to {:?}; \
                 `nodex migrate --apply <path>` first writes the block that keeps it",
                change.from, change.to
            ));
        }
        return Err(refusal);
    }

    let destination_plan = writable.iter().find(|plan| plan.rel_path == new_rel);
    // A document a lock held back has said so already.
    let mut left_in_documents = nodex_core::citations::left_in_documents(
        &before.graph,
        old_path,
        (before.graph.citations().into_iter())
            .flat_map(|citations| &citations.documents)
            .filter_map(|path| {
                let stands = if path == old_rel { new_rel } else { path };
                if held_back.contains(stands) {
                    return None;
                }
                let text = match writable.iter().find(|plan| plan.rel_path == stands) {
                    Some(plan) => plan.content.clone(),
                    None if stands == new_rel => destination.clone()?,
                    None => std::fs::read_to_string(root.join(path)).ok()?,
                };
                Some((nodex_core::path_guard::forward_string(stands), text))
            }),
    )?;
    // What a document writes beside the references it keeps is of the same day.
    left_in_documents.retain(|citation| {
        let source = before.graph.node_by_path(Path::new(&citation.path));
        let keeps = source
            .zip(kept_references.as_ref())
            .is_some_and(|(source, kept)| kept.keeps_mention(source, old_path));
        if keeps && !kept.contains_key(&citation.path) {
            kept.insert(citation.path.clone(), vec![citation.cites.clone()]);
        }
        !kept.contains_key(&citation.path)
    });
    skipped.extend(
        (post_move_scan.dangling_in_scope.iter())
            .filter(|link| !pre_move_scan.dangling_in_scope.contains(link))
            .map(|link| {
                format!(
                    "{} is a link to {old_path}, which the move takes away: link it to {new_path}",
                    nodex_core::path_guard::forward_string(link)
                )
            }),
    );
    if let Some(after) = destination_plan
        .map(|plan| plan.content.as_str())
        .or(destination.as_deref())
    {
        let before_move = match &moved {
            Some(moved) => moved.original.as_str(),
            None => destination.as_deref().unwrap_or(after),
        };
        skipped.extend(nodex_core::citations::lost_to_a_move(
            &before.graph,
            (&old_forward, before_move),
            (&nodex_core::path_guard::forward_string(new_rel), after),
        )?);
    }
    let mut stability = moved.as_ref().map_or(IdStability::Unchanged, |document| {
        document.stability.clone()
    });
    let mut updated_files = Vec::new();
    let mut failures = Vec::new();
    if args.dry_run {
        updated_files.extend(
            destination_plan
                .into_iter()
                .chain(writable.iter().filter(|plan| plan.rel_path != new_rel))
                .map(|plan| nodex_core::path_guard::forward_string(&plan.rel_path)),
        );
    } else {
        // The text the source holds, where the move carries that text and not a
        // link to it.
        let original = match &moved {
            Some(document) => Some(document.original.as_str()),
            None => destination.as_deref(),
        }
        .filter(|_| !nodex_core::path_guard::is_symlink(&old_abs));
        let replacement = destination_plan
            .map(nodex_core::Planned::written)
            .or(moved.as_ref().and_then(|document| document.anchor.clone()))
            .zip(original)
            .map(|(content, original)| {
                nodex_core::path_guard::stage_in_root(root, &new_abs, &content)
                    .map(|staged| (staged, original))
            })
            .transpose()?;
        let mut staged = Vec::new();
        for plan in &writable {
            if plan.rel_path != new_rel {
                staged.push((
                    plan,
                    nodex_core::mutate::stage_plan(root, plan).with_context(|| {
                        format!(
                            "the reference in {} could not be staged, so nothing was written",
                            nodex_core::path_guard::forward_string(&plan.rel_path)
                        )
                    })?,
                ));
            }
        }
        let destination_failure = commit_move(&old_abs, &new_abs, original, replacement)
            .with_context(|| format!("could not move {old_path:?} to {new_path:?}"))?;
        if let Some(error) = destination_failure {
            if let IdStability::Anchored { id } = stability {
                stability = IdStability::AnchorFailed { id };
            }
            failures.push(nodex_core::FileWriteFailure::of(new_rel, &error));
            skipped.push(format!(
                "{new_path} was moved but its prepared content could not be committed ({}); \
                 no reference rewrites were committed — inspect the destination and replan",
                nodex_core::error::chain(&error)
            ));
        } else {
            if destination_plan.is_some() {
                updated_files.push(nodex_core::path_guard::forward_string(new_rel));
            }
            for (plan, staged) in staged {
                let shown = nodex_core::path_guard::forward_string(&plan.rel_path);
                match staged.commit() {
                    Ok(()) => updated_files.push(shown),
                    Err(e) => {
                        failures.push(nodex_core::FileWriteFailure::of(&plan.rel_path, &e));
                        skipped.push(format!(
                            "{shown} could not be rewritten ({}); its reference to the renamed file is \
                             stale — repoint it manually",
                            nodex_core::error::chain(&e)
                        ));
                    }
                }
            }
        }
    }

    // The build this move was planned against carries everything it could not
    // read: a corpus the scope globs never reached, a boundary the walk did not
    // cross, a cache it could not load. A reference behind any of them is one
    // this rename did not repoint, and `total_updated: 0` over a corpus that
    // was never read is what a correct no-op rename looks like.
    warnings.extend(before.warnings.iter().cloned());
    if let IdStability::Changed { from, to } = &stability {
        warnings.push(nodex_core::Warning::new(
            nodex_core::WarningCode::IdChanged,
            format!(
                "{old_path} has no frontmatter, so its id follows its path and goes from {from:?} \
                 to {to:?}: a reference naming {from:?} no longer resolves to it, and the \
                 immutability baseline, which pairs records by id, holds nothing for {to:?}. To \
                 keep {from:?}, give the document a frontmatter block with `id: {from}`; run \
                 before a rename, `nodex migrate --apply <path>` writes that block and the rename \
                 then anchors the id"
            ),
        ));
    }
    if let Some((from, to)) = moved.as_ref().and_then(|moved| moved.kind_change.as_ref()) {
        let (from, to) = (from.as_str(), to.as_str());
        let let_go = config.held_only_as(from, to);
        if !let_go.is_empty() {
            warnings.push(nodex_core::Warning::new(
                nodex_core::WarningCode::KindChanged,
                format!(
                    "{old_path} takes its kind from its path, and the move takes it from \
                     {from:?} to {to:?}, out of reach of {}. To keep {from:?}, write `kind: \
                     {from}` in its frontmatter",
                    let_go.join(", ")
                ),
            ));
        }
    }
    if let Some(document) = before.graph.node_by_path(old_rel) {
        let id_changed = matches!(stability, IdStability::Changed { .. });
        skipped.extend(nodex_core::citations::left_standing(
            before
                .graph
                .citations_of(&document.id)
                .into_iter()
                .flatten()
                // What documents write is read again as the move leaves it.
                .filter(|citation| {
                    before
                        .graph
                        .node_by_path(Path::new(&citation.path))
                        .is_none()
                })
                .filter(|citation| match citation.by_path() {
                    true => !cited_anew.contains(&citation.path),
                    false => id_changed,
                })
                .chain(&left_in_documents),
        ));
    }
    let completion = nodex_core::WriteCompletion::of(!args.dry_run, !skipped.is_empty());
    warnings.extend(kept.iter().map(|(path, references)| {
        let spelled: BTreeSet<&String> = references.iter().collect();
        nodex_core::Warning::new(
            nodex_core::WarningCode::ReferenceKept,
            format!(
                "{path} keeps {} as written, by the rename = \"keep\" of the \
                 detection.unresolved_policy row that claims it",
                spelled
                    .iter()
                    .map(|spelled| format!("{spelled:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    }));
    warnings.extend(
        skipped
            .into_iter()
            .map(|w| nodex_core::Warning::new(nodex_core::WarningCode::FileSkipped, w)),
    );

    let data = RenameResult {
        completion,
        failures,
        old_path: nodex_core::path_guard::forward_str(old_path),
        new_path: nodex_core::path_guard::forward_str(new_path),
        total_updated: updated_files.len(),
        references_updated: updated_files,
        id_stability: stability,
    };

    Ok(emit_batch_write(
        &data,
        &data.failures,
        warnings,
        &probe,
        pretty,
    ))
}

/// Move unchanged source bytes before committing a prepared destination rewrite.
/// A destination failure is returned as a partial move, never an unchanged tree.
fn commit_move(
    old: &Path,
    new: &Path,
    original: Option<&str>,
    replacement: Option<(nodex_core::path_guard::Staged, &str)>,
) -> nodex_core::Result<Option<CoreError>> {
    if let Some(parent) = new.parent() {
        std::fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if let Some(original) = original {
        let current = std::fs::read_to_string(old).map_err(|source| CoreError::Io {
            path: old.to_path_buf(),
            source,
        })?;
        if current != original {
            return Err(CoreError::WriteConflict(old.to_path_buf()));
        }
    }
    std::fs::rename(old, new).map_err(|source| CoreError::Io {
        path: new.to_path_buf(),
        source,
    })?;
    Ok(replacement.and_then(|(staged, expected)| {
        staged
            .expect_content(expected)
            .and_then(nodex_core::path_guard::Staged::commit)
            .err()
    }))
}

/// Fold one planned rewrite into a proposal, replacing rather than joining
/// what the proposal already says about that path.
///
/// The moved document is in every proposal at its destination, and its own
/// rebased bytes are a *later* statement about the same path — a proposal
/// carrying both says two things about one file, and whichever the overlay
/// reads first silently wins.
fn overlay_with(proposal: &mut Vec<(std::path::PathBuf, Proposed)>, plan: &nodex_core::Planned) {
    match proposal.iter_mut().find(|(path, _)| *path == plan.rel_path) {
        Some(entry) => entry.1 = Proposed::Content(plan.content.clone()),
        None => proposal.push(plan.proposed()),
    }
}

/// Why the post-move scan does not admit `new_rel` — the cause the operator
/// can act on, picked from what the probe itself recorded.
fn unadmitted_cause(
    scan: &nodex_core::builder::scanner::ScopeScan,
    new_rel: &Path,
) -> std::borrow::Cow<'static, str> {
    if let Some((_, named)) = scan.aliases.iter().find(|(unused, _)| unused == new_rel) {
        return format!(
            "the same document is named {:?} there, and the graph carries one name per document; \
             move to that path",
            nodex_core::path_guard::forward_string(named)
        )
        .into();
    }
    if let Some(link) = scan
        .unfollowed
        .iter()
        .find(|link| new_rel.starts_with(link))
    {
        return format!(
            "it is below {:?}, a directory symlink the scan does not descend; set \
             scope.follow_symlinks or move to the directory the link points at",
            nodex_core::path_guard::forward_string(link)
        )
        .into();
    }
    "it is outside scope.include / inside scope.exclude; adjust the path or the scope config in \
     nodex.toml"
        .into()
}

/// What a move leaves at the destination for a source the graph does not carry.
///
/// Such a source can still land somewhere the graph reaches, and the document
/// that arrives there is one the rules govern. So the same proposal is formed
/// as for a tracked source.
fn untracked_destination(
    root: &Path,
    config: &Config,
    old_abs: &Path,
    old_path: &str,
    new_rel: &Path,
    new_path: &str,
    skipped: &mut Vec<String>,
) -> Result<Proposed> {
    let proposed = if nodex_core::path_guard::is_symlink(old_abs) {
        destination_through_link(root, old_abs, new_rel)
    } else if std::fs::metadata(old_abs).is_ok_and(|meta| meta.is_file()) {
        // `metadata` before the read, and never the read alone: an entry that
        // is not a regular file has no document in it, and opening a FIFO
        // blocks until a writer appears — which would hang the command with
        // no envelope at all, on a move the guards above have already
        // cleared. The scanner admits documents by the same predicate.
        std::fs::read_to_string(old_abs).map_or(Proposed::Opaque, Proposed::Content)
    } else {
        Proposed::Opaque
    };
    if matches!(proposed, Proposed::Content(_)) {
        return Ok(proposed);
    }
    // Nothing the rules can be asked about will stand at the destination.
    // Where the graph reaches it, that is itself the answer: the scan admits
    // the path, the build finds bytes it cannot read, and the next `check`
    // reds a `parse_failure` the move introduced. Refuse it here, where
    // refusing still costs nothing.
    if lands_in_scope(root, config, new_rel)? {
        return Err(CoreError::InvalidArgument(format!(
            "rename source {old_path:?} holds no document the rules can read (it is not text, or \
             it is a symlink whose target {new_path:?} cannot reach), and {new_path:?} lies \
             inside the graph's scope, where the next build would report it as a parse failure"
        ))
        .into());
    }
    if matches!(proposed, Proposed::Absent) {
        skipped.push(format!(
            "{old_path} is a symlink whose target {new_path} cannot reach, so nothing can be read \
             through it once it is moved — repoint the link"
        ));
    }
    Ok(proposed)
}

/// Whether the scan would admit a document at `new_rel`.
///
/// Asked with an empty document overlaid, because admission is a question
/// about the path alone.
fn lands_in_scope(root: &Path, config: &Config, new_rel: &Path) -> Result<bool> {
    let scan = nodex_core::builder::scanner::scan_scope_with_overlay(
        root,
        config,
        &[(new_rel.to_path_buf(), Proposed::Content(String::new()))],
    )
    .context("destination scope probe failed")?;
    Ok(scan.paths.iter().any(|p| p == new_rel))
}

/// Which of a rename's two rewrite shapes a plan is, so a refusal reads in
/// the caller's own words rather than a generic one.
#[derive(Clone, Copy)]
enum PlanKind {
    /// A file that references the renamed document — an edit to a document
    /// that stands, so a lock can cost it a part and leave the rest.
    Inbound,
    /// The renamed document itself, composed at its destination
    /// ([`nodex_core::Planned::composed`]): a lock costs it the whole rebase.
    Rewritten,
}

/// Plan the repoint of every reference the move invalidates — inbound links
/// from every other in-scope file, and the moved file's own self- and
/// directory-sensitive references, which `destination` holds where it has
/// any to read. Detection and rewriting are delegated to
/// `reference_rewrite`, which reuses the build-time resolver's candidate
/// ladder (so it rewrites exactly the links the graph treats as edges) and is
/// code-fence aware (a link inside a code sample is never mutated).
///
/// Nothing is written and nothing has moved: every input is knowable while the
/// tree is still untouched — the referrers from the two scans, the moved
/// document's post-move bytes from the proposal, and each refusal to rewrite
/// (a symlink, an unsplittable fence) from the file itself. So the caller can
/// still refuse the whole rename over what these plans do and do not cover.
/// The one failure that cannot be planned is a write that the filesystem
/// rejects, which it answers only when written to.
///
/// A file that would be read through but never written through, or that does not
/// parse, appends its warning to `skipped` — never an abort, since the rest of
/// the batch is unaffected and the caller judges the whole.
#[allow(clippy::too_many_arguments)]
fn plan_all_references<'a>(
    root: &Path,
    config: &Config,
    old_rel: &Path,
    new_rel: &Path,
    destination: Option<&str>,
    post_move_scope: &BTreeSet<String>,
    worlds: nodex_core::builder::resolver::Worlds<'_>,
    keeping: impl Fn(
        &Path,
    ) -> Option<(
        &'a nodex_core::model::Node,
        &'a nodex_core::query::issues::KeptReferences<'a>,
    )>,
    unparsed: &BTreeSet<&str>,
    kept: &mut BTreeMap<String, Vec<String>>,
    respelled: &mut BTreeMap<String, Vec<(String, String)>>,
    skipped: &mut Vec<String>,
) -> Result<Vec<(nodex_core::Planned, PlanKind)>> {
    let files = nodex_core::builder::scanner::ProjectFiles::working_tree(root);
    let new_rel_forward = nodex_core::path_guard::forward_string(new_rel);
    let mut plans: Vec<(nodex_core::Planned, PlanKind)> = Vec::new();

    // The moved file itself is handled separately.
    let inbound = post_move_scope.iter().filter(|p| **p != new_rel_forward);

    for rel in inbound {
        let rel_path = Path::new(rel);
        let source_dir = rel_path.parent().unwrap_or_else(|| Path::new(""));
        // A referencing file that does not parse is a per-file skip: no gate
        // can judge what a rewrite of it would do, and it already reds `check`
        // as a `parse_failure`.
        let mut unread: Option<String> = None;
        let mut rebound: Vec<nodex_core::reference_rewrite::Rebound> = Vec::new();
        let mut refused: Vec<String> = Vec::new();
        let rewriting = match keeping(rel_path) {
            Some((source, kept)) => {
                nodex_core::reference_rewrite::Rewriting::KeepingReferrer { source, kept }
            }
            None => nodex_core::reference_rewrite::Rewriting::Referrer(source_dir),
        };
        let rewrite = |content: &str| match nodex_core::reference_rewrite::rewrite_for_move(
            content,
            rewriting,
            files,
            old_rel,
            new_rel,
            worlds,
            &config.parser,
        ) {
            Ok(change) if change.content.is_some() && unparsed.contains(rel.as_str()) => {
                unread = Some(format!(
                    "{rel} references the renamed file but does not parse, so it was not \
                     rewritten (it already fails `check` as a parse_failure) — fix it, then \
                     repoint the reference manually"
                ));
                Ok(None)
            }
            Ok(change) => {
                if !change.respelled.is_empty() {
                    respelled.insert(rel.clone(), change.respelled);
                }
                rebound = change.rebound;
                refused = change.refused;
                if !change.kept.is_empty() {
                    kept.insert(rel.clone(), change.kept);
                }
                Ok(change.content)
            }
            Err(_) => {
                unread = Some(format!(
                    "{rel} may reference the renamed file but its frontmatter fence does \
                         not parse, so it was not rewritten (it already fails `check` as a \
                         parse_failure) — fix the fence, then repoint the reference manually"
                ));
                Ok(None)
            }
        };
        // The reader-follows / writer-skips symlink discipline and the read
        // live in the one core seam. The referrers are untouched by the move,
        // so what it reads now is what the rewrite would have read after.
        match nodex_core::mutate::plan_file(root, rel_path, rewrite, || {
            format!(
                "{} references the renamed file but is or resolves through a symlink; it was \
                 not rewritten (writing through a symlink could escape the project root) — \
                 update it manually",
                nodex_core::path_guard::forward_string(rel_path)
            )
        })? {
            nodex_core::PlanOutcome::Planned(plan) => plans.push((plan, PlanKind::Inbound)),
            nodex_core::PlanOutcome::Skipped(warning) => {
                let scoped = |file: &Path| {
                    post_move_scope.contains(&nodex_core::path_guard::forward_string(file))
                };
                if !nodex_core::builder::scanner::is_written_with_its_file(root, rel_path, scoped) {
                    skipped.push(warning);
                }
            }
            nodex_core::PlanOutcome::Unchanged => {
                if let Some(warning) = unread {
                    skipped.push(warning);
                }
            }
        }
        // A reference the rewrite could not repoint stays spelled as it
        // was, and the rename takes the rung it stood on out from under
        // it: the next candidate can be a different document. The graph
        // that leaves is valid, so this is the only place it is said.
        for one in rebound {
            skipped.push(format!(
                "{rel} reference \"{}\" named {} before the rename and names {} after it; it \
                 could not be repointed, so the rename moved what it binds — spell it so it \
                 names what you mean",
                one.reference,
                named(&one.was),
                one.now
            ));
        }
        // And one the rename declined to repoint at all. It named the moved
        // file and names nothing now, and that the rename gave up on it is
        // knowable only here.
        for reference in refused {
            skipped.push(format!(
                "{rel} reference \"{reference}\" was not repointed: no rewrite of it the rename \
                 could accept was available, so it was left as it is — it names nothing now; \
                 repoint it manually"
            ));
        }
    }

    // ─── moved file's own references ───────────────────────────────
    //
    // The moved document is rewritten by the same rule as every other file
    // and in one pass: its references were written from the old directory
    // and must go on naming what they named, spelled from the new one.
    // Asked as two passes over one buffer — repoint the self-references,
    // then rebase the rest — the second read the first's output as the text
    // the author had written, and every claim it made about a self-reference
    // was about a spelling that had never been in the document.
    //
    // The bytes are the proposal's, not the disk's: the destination does not
    // exist yet, and what will be there is what the move carries — an anchored
    // id included, and for a moved symlink whatever it resolves to from the
    // new parent.
    let Some(destination) = destination else {
        return Ok(plans);
    };
    let rebased = match nodex_core::reference_rewrite::rewrite_for_move(
        destination,
        nodex_core::reference_rewrite::Rewriting::Moved,
        files,
        old_rel,
        new_rel,
        worlds,
        &config.parser,
    ) {
        Ok(rewritten) => {
            respelled.insert(new_rel_forward.clone(), rewritten.respelled);
            // A reference the rebase could not re-render is left spelled as
            // it was, and a relative one means whatever it means from where
            // it sits — so the move can leave it naming a different
            // document. The graph that results is valid and `check` has
            // nothing to say about it, which is why the move says it here.
            for one in rewritten.rebound {
                skipped.push(format!(
                    "{new_rel_forward} reference \"{}\" named {} where the file stood and names \
                     {} where it now stands; it could not be re-rendered, so the move \
                     repointed it — spell it relative to the new directory, or root-relative",
                    one.reference,
                    named(&one.was),
                    one.now
                ));
            }
            for reference in rewritten.refused {
                skipped.push(format!(
                    "{new_rel_forward} reference \"{reference}\" was not rebased: no rewrite of \
                     it the move could accept was available, so it was left as it is — it names \
                     nothing from the new directory; repoint it manually"
                ));
            }
            rewritten.content
        }
        Err(_) => {
            skipped.push(format!(
                "{new_rel_forward} may carry references that need rebasing but its frontmatter \
                 fence does not parse, so it was not rewritten — fix the fence, then rebase its \
                 references manually"
            ));
            None
        }
    };
    if let Some(content) = rebased {
        // The write discipline the core seam applies to a path on disk, asked
        // of the entry the move carries: `fs::rename` moves a symlink as the
        // link itself, so writing at the destination would write through it.
        // The move still happens — only the rebasing is refused.
        if nodex_core::path_guard::is_symlink(&root.join(old_rel)) {
            skipped.push(format!(
                "{new_rel_forward} carries references that need rebasing but is or resolves \
                 through a symlink; it was not rewritten (writing through a symlink could escape \
                 the project root) — update it manually"
            ));
        } else {
            plans.push((
                nodex_core::Planned::composed(new_rel.to_path_buf(), content, destination),
                PlanKind::Rewritten,
            ));
        }
    }

    Ok(plans)
}

/// What a reference named, as a sentence about it says it.
fn named(was: &Option<nodex_core::reference_rewrite::Referent>) -> String {
    was.as_ref()
        .map_or_else(|| "nothing".to_string(), ToString::to_string)
}

/// The document as it will exist once the move lands, and what the move did
/// to its id.
struct RewrittenDocument {
    original: String,
    /// What the destination will hold. For a plain file that is the source's
    /// own bytes, anchored when the id had to be pinned. `rename` moves a file
    /// symlink as the link itself, so for one of those it is whatever the link
    /// resolves to *from the destination* — a relative target that changes
    /// directory depth lands elsewhere, and often nowhere.
    destination: nodex_core::builder::scanner::Proposed,
    /// The source's rewritten bytes, when the id had to be anchored into them.
    anchor: Option<String>,
    stability: IdStability,
    /// The kinds the old path and the new one give a document that writes none,
    /// where they differ.
    kind_change: Option<(nodex_core::Kind, nodex_core::Kind)>,
}

impl RewrittenDocument {
    /// The id the move changes on this document. `None` where a moved symlink
    /// reaches other bytes from the destination: what stands there is another
    /// document, and nothing said of this one is said of it.
    fn id_change(&self) -> Option<nodex_core::IdChange<'_>> {
        match (&self.stability, &self.destination) {
            (IdStability::Changed { from, to }, Proposed::Content(content))
                if *content == self.original =>
            {
                Some(nodex_core::IdChange { from, to })
            }
            _ => None,
        }
    }
}

/// What the moved symlink will resolve to from its destination.
///
/// The bytes the graph reads at the source come from following the link, and
/// following it from somewhere else is a different question with a different
/// answer. Judging the source's bytes lets every pre-move gate approve a
/// document the move does not produce — including the destruction guard, which
/// then sees a record that will not exist.
///
/// Only ever asked about a source the scan admitted, and `walk_dir` admits by
/// `is_file()` — so the link resolves to a regular file *today*, and what is
/// being decided is only whether it still will from the destination. Loosening
/// that admission rule would put this function on paths it has never been
/// measured against.
fn destination_through_link(root: &Path, old_abs: &Path, new_rel: &Path) -> Proposed {
    let Ok(target) = std::fs::read_link(old_abs) else {
        return Proposed::Absent;
    };
    let resolved = if target.is_absolute() {
        target
    } else {
        let Some(parent) = root.join(new_rel).parent().map(Path::to_path_buf) else {
            return Proposed::Absent;
        };
        let Some((parent, existing)) = destination_parent(&parent) else {
            return Proposed::Absent;
        };
        match walk_target(&parent, &existing, &target) {
            // A directory the move stands in, made by it or there already.
            Some(resolved) if parent.starts_with(&resolved) => return Proposed::Opaque,
            Some(resolved) => resolved,
            // Nothing the kernel could traverse either, so the destination
            // holds nothing.
            None => return Proposed::Absent,
        }
    };
    // The move takes the source away, so a read that goes through it reports
    // bytes the link is about to stop reaching. It reads fine right now, which
    // is exactly the trap.
    if reads_through_source(&resolved, old_abs) {
        return Proposed::Absent;
    }
    // The scanner admits a document by `is_file()`, so anything else holds
    // none — and `metadata` answers that without opening, which matters
    // because opening a FIFO blocks until a writer appears and would hang the
    // command with no envelope at all.
    match std::fs::metadata(&resolved) {
        Err(_) => Proposed::Absent,
        Ok(meta) if !meta.is_file() => Proposed::Opaque,
        Ok(_) => std::fs::read_to_string(resolved).map_or(Proposed::Opaque, Proposed::Content),
    }
}

/// Whether reading `resolved` goes through `source`, the entry the move is
/// about to remove.
///
/// Both are followed all the way down. Landing *on* the source is only the
/// simplest way to depend on it: the target may reach a link that reaches
/// another that reaches the source, and every hop in that chain stops working
/// when the source does. Following to the end catches the whole chain in one
/// comparison, and it settles spelling too — a case- or normalisation-
/// insensitive filesystem hands back its own spelling for both sides, which
/// comparing the written path cannot do.
///
/// Ending at the same file is not the test — two links may reach one document
/// independently, and neither stops working when the other goes. What matters
/// is whether the source is one of the hops.
fn reads_through_source(resolved: &Path, source: &Path) -> bool {
    let Some(source_entry) = entry_id(source) else {
        return false;
    };
    let mut hop = resolved.to_path_buf();
    // Longer than any chain the kernel will follow before it answers ELOOP.
    for _ in 0..40 {
        match entry_id(&hop) {
            Some(id) if id == source_entry => return true,
            Some(_) => {}
            None => return false,
        }
        let Ok(next) = std::fs::read_link(&hop) else {
            // Not a link: the chain ends here, and it never met the source.
            return false;
        };
        hop = if next.is_absolute() {
            next
        } else {
            let Some(parent) = hop.parent().and_then(|p| std::fs::canonicalize(p).ok()) else {
                return false;
            };
            parent.join(next)
        };
    }
    false
}

/// Identity of the directory entry at `path`, or `None` when nothing is there.
///
/// `symlink_metadata` so a link is identified as itself rather than as what it
/// points at — the question is which entry the move removes. On Unix that is
/// the (device, inode) pair, which settles spelling for free: a case- or
/// normalisation-insensitive filesystem gives one identity to the spellings
/// that name one entry, where comparing the written path cannot. Elsewhere the
/// canonical parent plus the written name is the closest stable answer, so on
/// such a filesystem the guard is spelling-exact.
///
/// An inode is a directory entry only while one name refers to it. Where a
/// platform allows a hard link to a symlink, two names share an inode and
/// outlive each other, so the name has to tell them apart — and the written
/// path is all there is to do it with, since stable Rust does not expose the
/// name as the filesystem stores it. That reintroduces the spelling blindness
/// on the aliasing filesystems this pair exists to handle, so it is asked for
/// only where the inode alone cannot answer. Resolving it cannot fail where it
/// is asked: `symlink_metadata` has already answered for `path`, so its parent
/// exists and canonicalizes, and every caller passes an absolute path, so
/// `parent` and `file_name` are both present.
#[cfg(unix)]
fn entry_id(path: &Path) -> Option<(u64, u64, Option<std::path::PathBuf>)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    let named = (meta.nlink() > 1)
        .then(|| {
            let parent = std::fs::canonicalize(path.parent()?).ok()?;
            Some(parent.join(path.file_name()?))
        })
        .flatten();
    Some((meta.dev(), meta.ino(), named))
}

#[cfg(not(unix))]
fn entry_id(path: &Path) -> Option<std::path::PathBuf> {
    let parent = std::fs::canonicalize(path.parent()?).ok()?;
    Some(parent.join(path.file_name()?))
}

/// The destination's parent directory as the kernel will see it before
/// `fs::create_dir_all` has made it, paired with the canonical ancestor that
/// already exists.
///
/// The existing part is canonicalised, so a symlinked ancestor resolves exactly
/// as the post-move scanner will. The rest is appended verbatim: those are the
/// segments `create_dir_all` is about to make, and it makes real directories.
/// (It will instead fail outright if one of them is occupied by a file or a
/// dangling link, and `rename` dies there without moving anything.)
fn destination_parent(parent: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = parent.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&probe) {
            let composed = missing
                .iter()
                .rev()
                .fold(real.clone(), |acc, seg| acc.join(seg));
            return Some((composed, real));
        }
        missing.push(probe.file_name()?.to_os_string());
        if !probe.pop() {
            return None;
        }
    }
}

/// Follow `target`'s components from the destination the way the kernel will,
/// or `None` where the kernel would find nothing to follow.
///
/// `..` means the parent of whatever precedes it *resolves to*, not of how it
/// is spelled, so it is taken after canonicalising — a target may traverse a
/// symlinked directory of its own, and folding the spelling would climb out of
/// the wrong place. It also has to be a directory: `x/..` is `ENOTDIR` for the
/// kernel when `x` is a file, while `canonicalize` answers happily and `pop`
/// would step into that file's parent.
///
/// The one place spelling *is* the kernel's answer is the chain
/// `create_dir_all` is about to create — from the canonical `existing` prefix
/// down to `dest_parent`. Those segments cannot exist yet, so `canonicalize`
/// could only fail on them, and they will be real directories by the time
/// anything reads through. A target may leave that chain and re-enter it by
/// name, so membership is a question about where `at` currently is, not a count
/// of how many `..` have been seen.
///
/// Everywhere else a path that does not resolve is the answer, not a reason to
/// fall back to spelling: continuing lexically names whatever unrelated file
/// happens to sit where the spelling points.
fn walk_target(dest_parent: &Path, existing: &Path, target: &Path) -> Option<std::path::PathBuf> {
    let mut at = dest_parent.to_path_buf();
    for part in target.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let to_be_created =
                    at != existing && at.starts_with(existing) && dest_parent.starts_with(&at);
                if !to_be_created {
                    let real = std::fs::canonicalize(&at).ok()?;
                    if !real.is_dir() {
                        return None;
                    }
                    at = real;
                }
                at.pop();
            }
            other => at.push(other),
        }
    }
    Some(at)
}

/// Read the doc at `old_abs`, compare its effective id against the id
/// it *would* infer at `new_rel`, and — if a path-derived id would
/// change — pin the previous id into the frontmatter the moved document
/// carries, so the move doesn't silently break every cross-document
/// `related:` / `supersedes:` / `implements:` reference in the rest of
/// the graph. This is the single seam where rename guarantees that the
/// file-system primitive (`fs::rename`) doesn't produce a broken semantic
/// graph.
///
/// Deciding is separate from writing because the lock gate judges the
/// document the move produces, not the one it started from: an anchored id
/// is the difference between a record that survives the move and one the
/// baseline sees destroyed.
fn plan_moved_document(
    root: &Path,
    old_abs: &Path,
    old_rel: &Path,
    new_rel: &Path,
    config: &Config,
) -> Result<RewrittenDocument> {
    let raw = std::fs::read_to_string(old_abs).map_err(|source| CoreError::Io {
        path: old_abs.to_path_buf(),
        source,
    })?;
    // The move carries the link, not the bytes it currently reaches, so the
    // destination is resolved from the destination. The source's bytes still
    // decide the id, because that is the document the graph holds today.
    let via_link = nodex_core::path_guard::is_symlink(old_abs);
    let destination = |content: String| {
        if via_link {
            destination_through_link(root, old_abs, new_rel)
        } else {
            Proposed::Content(content)
        }
    };
    // Route through the same canonicalisation (BOM strip, CRLF/CR → LF)
    // every parser entry uses, so frontmatter delimited with Windows
    // line endings splits identically here and in the build — otherwise
    // a CRLF document with an explicit `id:` would be mis-read as bare
    // and its id silently left un-anchored.
    // An unsplittable fence refuses the rename outright: the anchoring
    // decision depends on frontmatter this file does not parseably
    // declare, and a path move on top of a malformed document would
    // compound the breakage. Fix the fence (it is a `parse_failure`
    // violation in `check`), then rename.
    let canonical = canonicalize(&raw).into_owned();
    let (yaml_opt, body) = split_frontmatter(&canonical).map_err(|source| CoreError::Parse {
        path: old_abs.to_path_buf(),
        source,
    })?;

    let keep = |raw: String, stability, kind_change| RewrittenDocument {
        original: raw.clone(),
        destination: destination(raw),
        anchor: None,
        stability,
        kind_change,
    };
    // The identity the build reads, never the text of a line: `id: ~` declares
    // no id. A document that does not parse has none to keep, and the write
    // gate refuses the parse failure its move would land.
    let Ok((authored, _)) = parse_frontmatter(old_abs, &canonical) else {
        return Ok(keep(raw, IdStability::Unchanged, None));
    };
    let completion = Completion::new(config);
    let (inferred_old_id, old_kind) = completion.identity_at(&authored, old_rel);
    let (inferred_new_id, new_kind) = completion.identity_at(&authored, new_rel);
    let kind_change = (old_kind != new_kind).then_some((old_kind, new_kind));
    // A value the build cannot use reads as absent there, and anchoring over
    // it would overwrite what the author wrote.
    let refuse_unusable = |field: &str| match authored
        .parse_issues
        .iter()
        .find(|issue| issue.field == field)
    {
        Some(issue) => Err(CoreError::Parse {
            path: old_abs.to_path_buf(),
            source: nodex_core::ParseError::InvalidField {
                field: issue.field.clone(),
                expected: issue.expected.clone(),
            },
        }),
        None => Ok(()),
    };
    refuse_unusable("id")?;
    if !authored.id.is_empty() {
        return Ok(keep(raw, IdStability::AlreadyAnchored, kind_change));
    }
    refuse_unusable("kind")?;

    if inferred_old_id == inferred_new_id {
        return Ok(keep(raw, IdStability::Unchanged, kind_change));
    }
    // A path operation invents no frontmatter block, so a bare document's id
    // moves with it and the caller is told what to repoint.
    let Some(yaml) = yaml_opt else {
        return Ok(keep(
            raw,
            IdStability::Changed {
                from: inferred_old_id,
                to: inferred_new_id,
            },
            kind_change,
        ));
    };

    // Anchoring replaces the moved document, and the write seam refuses a symlink
    // target — replacing the link is never what a document mutation means. So
    // the id cannot be pinned here, and moving the link would silently change
    // the document's id. Refuse, naming the document's real home.
    if via_link {
        return Err(CoreError::InvalidArgument(format!(
            "rename cannot anchor an id into {}: it is a symlink, and the document lives at its \
             target. Moving the link would change the document's inferred id from \
             {inferred_old_id:?} to {inferred_new_id:?} with no way to pin it — rename the \
             target instead, or give the document an explicit `id:`",
            old_abs.display()
        ))
        .into());
    }

    let mut editor = FrontmatterEditor::parse(yaml, old_abs)?;
    editor.set("id", &inferred_old_id);
    let new_frontmatter = editor.render();
    let anchored = Notation::of(&raw).write(&format!("---\n{new_frontmatter}---\n{body}"));
    Ok(RewrittenDocument {
        original: raw.clone(),
        destination: Proposed::Content(anchored.clone()),
        anchor: Some(anchored),
        stability: IdStability::Anchored {
            id: inferred_old_id,
        },
        kind_change,
    })
}

#[cfg(test)]
mod commit_tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_failed_move_does_not_commit_prepared_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = root.join("a.md");
        let new = root.join("b.md");
        fs::write(&old, "original").unwrap();
        let staged = nodex_core::path_guard::stage_in_root(root, &new, "prepared").unwrap();
        fs::create_dir(&new).unwrap();
        let error =
            commit_move(&old, &new, Some("original"), Some((staged, "original"))).unwrap_err();
        assert_eq!(error.code(), "IO_ERROR");
        assert_eq!(fs::read_to_string(old).unwrap(), "original");
        assert!(new.is_dir());
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    }

    #[test]
    fn a_destination_commit_failure_preserves_the_completed_move() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = root.join("a.md");
        let directory = root.join("destination");
        let new = directory.join("b.md");
        fs::write(&old, "original").unwrap();
        let staged = nodex_core::path_guard::stage_in_root(root, &new, "prepared").unwrap();
        let temporary_files: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(temporary_files.len(), 1);
        fs::remove_file(&temporary_files[0]).unwrap();
        let failure = commit_move(&old, &new, Some("original"), Some((staged, "original")))
            .unwrap()
            .unwrap();
        assert_eq!(failure.code(), "IO_ERROR");
        assert!(!old.exists());
        assert_eq!(fs::read_to_string(&new).unwrap(), "original");
        assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
    }

    #[test]
    fn a_changed_source_is_not_moved_or_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = root.join("a.md");
        let new = root.join("b.md");
        fs::write(&old, "original").unwrap();
        let staged = nodex_core::path_guard::stage_in_root(root, &new, "prepared").unwrap();
        fs::write(&old, "edited").unwrap();
        let error =
            commit_move(&old, &new, Some("original"), Some((staged, "original"))).unwrap_err();
        assert_eq!(error.code(), "WRITE_CONFLICT");
        assert_eq!(fs::read_to_string(old).unwrap(), "edited");
        assert!(!new.exists());
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }
}

// Every test here drives the symlink resolver against the kernel, which is a
// unix question; on other platforms the module has no tests and its imports
// would read as unused.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nodex_core::builder::scanner::Proposed;
    use std::fs;

    /// The contract of [`destination_through_link`] is agreement with the
    /// kernel, so that is what is asserted — against the kernel itself rather
    /// than against a model of it.
    ///
    /// Each case asks before its move, makes the move and takes it back, so
    /// one tree serves them all. The truth is read exactly as the pipeline
    /// downstream reads it: `walk_dir` admits a document by `is_file()`, and
    /// the build's read phase takes the bytes.
    ///
    /// Generated rather than enumerated because the failures this function has
    /// had were all shapes nobody thought to write down: a `..` crossing a
    /// regular file, a target re-entering a directory the move is about to
    /// create.
    #[test]
    fn the_resolver_answers_what_the_kernel_answers() {
        const SOURCES: &[&str] = &["docs/x", "docs", "other/x", "deep/a/b"];
        const DESTINATIONS: &[&str] = &[
            "docs/dest.md",
            "docs/y/dest.md",
            "docs/y/z/dest.md",
            "docs/sym/dest.md",
            "deep/a/b/dest.md",
            "dest.md",
        ];
        const TARGETS: &[&str] = &[
            "../store/f.md",
            "../../store/f.md",
            "store/f.md",
            "./../store/f.md",
            "../store/",
            "../sym/../store/f.md",
            "../q/../store/f.md",
            "../afile/../store/f.md",
            "../y/../store/f.md",
            "../dangly/../store/f.md",
            "../chain",
            "../adir",
            "../afile",
            "..",
            "q/../store/f.md",
            "sym/../../store/f.md",
        ];

        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        furnish(root);
        let mut checked = 0usize;
        for source in SOURCES {
            for target in TARGETS {
                for destination in DESTINATIONS {
                    let link = root.join(source).join("a.md");
                    std::os::unix::fs::symlink(target, &link).unwrap();
                    let verdict = destination_through_link(root, &link, Path::new(destination));

                    let landed = root.join(destination);
                    let moved = landed
                        .parent()
                        .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
                        && fs::rename(&link, &landed).is_ok();
                    let truth = match fs::metadata(&landed) {
                        Err(_) => Proposed::Absent,
                        Ok(meta) if !meta.is_file() => Proposed::Opaque,
                        Ok(_) => Proposed::Content(fs::read_to_string(&landed).unwrap()),
                    };
                    fs::remove_file(if moved { &landed } else { &link }).unwrap();
                    // The one directory a destination makes: a target may cross it.
                    let _ = fs::remove_dir_all(root.join("docs/y"));
                    if !moved {
                        continue;
                    }

                    assert_eq!(
                        format!("{verdict:?}"),
                        format!("{truth:?}"),
                        "source {source}, destination {destination}, target {target}"
                    );
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, SOURCES.len() * TARGETS.len() * DESTINATIONS.len());
    }

    /// What every case is resolved against: directories to climb through, a
    /// regular file where a `..` might try to, symlinks that resolve and one
    /// that does not, and a chain.
    #[cfg(unix)]
    fn furnish(root: &Path) {
        use std::os::unix::fs::symlink;
        for dir in [
            "store",
            "q/store",
            "adir",
            "docs/store",
            "docs/q",
            "docs/x",
            "other/store",
            "other/x",
            "deep/a/b/store",
            "real",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (path, body) in [
            ("store/f.md", "F-root"),
            ("docs/store/f.md", "F-docs"),
            ("other/store/f.md", "F-other"),
            ("deep/a/b/store/f.md", "F-deep"),
            ("q/store/f.md", "F-q"),
            ("docs/afile", "not-a-directory"),
            ("real/f.md", "F-real"),
        ] {
            fs::write(root.join(path), body).unwrap();
        }
        for (target, link) in [
            ("../real", "docs/sym"),
            ("nowhere-at-all", "docs/dangly"),
            ("../store/f.md", "docs/link2"),
            ("link2", "docs/chain"),
        ] {
            symlink(target, root.join(link)).unwrap();
        }
    }

    #[cfg(unix)]
    use tempfile::TempDir;
}
