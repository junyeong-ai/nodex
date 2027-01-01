use anyhow::{Context, Result};
use clap::Args;
use jiff::civil::Date;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nodex_core::command_result::{MigrateResult, MigrationChange};
use nodex_core::error::Error as CoreError;
use nodex_core::parser::Completion;
use nodex_core::parser::frontmatter;
use nodex_core::parser::identity;

use crate::format::emit_batch_write;

/// Args for `nodex migrate`.
#[derive(Args)]
pub struct MigrateArgs {
    /// Migrate only these documents, relative to the project root. Without
    /// one, every document in scope that has no frontmatter
    #[arg(value_name = "PATH")]
    pub paths: Vec<String>,
    /// Actually write files (default: dry-run).
    #[arg(long)]
    pub apply: bool,
    #[command(flatten)]
    pub baseline: super::baseline::BaselineArg,
}

/// `FileSkipped` note for a bare markdown file that is (or resolves
/// through) a symlink. One source for the plan-phase pre-check and the
/// apply-phase `SkipReason::Symlink` arm, so the two phases can never
/// word the same skip differently.
fn symlink_skip_note(rel_path: &Path) -> String {
    format!(
        "{} is bare markdown but is or resolves through a symlink; it was not migrated \
         (writing through a symlink could escape the project root) — add frontmatter to \
         the link target manually",
        nodex_core::path_guard::forward_string(rel_path)
    )
}

/// `FileSkipped` note for an opened-but-unclosed frontmatter fence. One
/// source for the two plan-phase sites that detect it.
fn unclosed_fence_skip_note(rel_path: &Path) -> String {
    format!(
        "{} has an opened but unclosed frontmatter fence; not migrated — close the fence first",
        nodex_core::path_guard::forward_string(rel_path)
    )
}

/// One planned migration: a bare file plus the frontmatter that
/// would be injected. Built up-front so we can detect id collisions
/// across the entire batch before any write occurs — atomic refuse,
/// never partial success.
struct PlannedMigration {
    rel_path: PathBuf,
    id: String,
    kind: String,
    rendered: String,
}

/// What the apply phase decided for the bytes it just read — the file
/// is re-classified from those exact bytes, so frontmatter that
/// appeared between plan and apply is detected and skipped rather than
/// buried under a second injected block.
enum ApplyDecision {
    /// Still bare: the document composed from the planned frontmatter
    /// and the body just read.
    Inject(String),
    /// No longer a migration target; the reason rides the warnings array.
    Skip(&'static str),
}

/// Re-classify bareness from `raw` (the bytes the mutation seam just
/// read) and compose the injected document. Canonicalizes (BOM strip +
/// CRLF→LF) before splitting — the same pre-pass the build parser runs
/// — so a BOM / CRLF file is never misread as bare.
fn classify_for_injection(raw: &str, rendered: &str) -> ApplyDecision {
    let content = frontmatter::canonicalize(raw);
    match frontmatter::split_frontmatter(&content) {
        Ok((None, body)) => ApplyDecision::Inject(format!("---\n{rendered}\n---\n{body}")),
        Ok((Some(_), _)) => ApplyDecision::Skip(
            "already has frontmatter (it appeared between plan and apply); not migrated — \
             the existing block wins",
        ),
        Err(_) => ApplyDecision::Skip(
            "has an opened but unclosed frontmatter fence; not migrated — close the fence first",
        ),
    }
}

/// Effective id of a file in scope this run does not write. Held as a
/// separate index so a planned id can be checked against every id already
/// taken without rebuilding the graph (which would itself fail with
/// `DUPLICATE_ID` if the collision already existed).
struct ExistingId {
    rel_path: PathBuf,
    id: String,
}

pub fn run(
    root: &Path,
    args: MigrateArgs,
    pretty: bool,
    today: Date,
) -> Result<std::process::ExitCode> {
    let apply = args.apply;
    let mut config = nodex_core::load_project(root)?;
    args.baseline.apply_to(&mut config);
    // The version pin gates the actual write. A dry-run (the default)
    // only plans, so it carries the advisory like any read; `--apply`
    // is refused on an incompatible binary.
    let mut warnings = Vec::new();
    if apply {
        nodex_core::ensure_binary_compatible(&config)?;
    } else {
        warnings.extend(nodex_core::binary_compat_warning(&config));
    }

    let scan =
        nodex_core::builder::scanner::scan_scope(root, &config).context("scope scan failed")?;
    let mut named = BTreeSet::new();
    for path in &args.paths {
        let path = PathBuf::from(nodex_core::path_guard::normalize_for_lookup(path, root)?);
        if !scan.admits(&path)? {
            return Err(CoreError::InvalidArgument(format!(
                "{:?} is no document in scope, so there is nothing to migrate there; \
                 `nodex classify <path>` says how the scope reads it",
                nodex_core::path_guard::forward_string(&path)
            ))
            .into());
        }
        named.insert(path);
    }
    if named.is_empty() {
        // What was read bounds the plan, so both ways of reading nothing are
        // stated. A scan that selected no file at all makes an empty plan
        // indistinguishable from a project with no bare document left, and a
        // document behind a boundary the walk did not cross is one this run
        // will not migrate however complete the plan looks.
        warnings.extend(nodex_core::builder::scanner::coverage_warning(
            &scan, "migrate",
        ));
        warnings.extend(nodex_core::builder::scanner::boundary_warning(
            &scan.unfollowed_in_scope,
            "migrate",
        ));
    }
    let paths = scan.paths;

    // ─── Phase 1 — plan ────────────────────────────────────────────
    //
    // Walk every in-scope file, classify bare vs. has-frontmatter,
    // and record the effective id (explicit if pinned, inferred from
    // path otherwise). A file this run was not asked about still holds an
    // id, and nothing else about it is this run's to report. No file is
    // written in this phase.
    let mut planned: Vec<PlannedMigration> = Vec::new();
    let mut existing: Vec<ExistingId> = Vec::new();
    let completion = Completion::new(&config);

    for rel_path in &paths {
        let asked = named.is_empty() || named.contains(rel_path);
        let mut skip = |note: String| {
            if asked {
                warnings.push(nodex_core::Warning::new(
                    nodex_core::WarningCode::FileSkipped,
                    note,
                ));
            }
        };
        let abs_path = root.join(rel_path);
        // Writer-skips / reader-follows: never write through a symlink —
        // the file itself, or a symlinked ancestor directory the scan
        // legitimately followed — since the target may escape the
        // project root. Surface the skip only when the file is bare,
        // i.e. it would have been a migration target, so the operator
        // can add frontmatter manually. Paths that already carry
        // frontmatter, or that can't be read (dangling), are not
        // migration targets and stay silent; a read failure must never
        // abort the batch.
        if nodex_core::path_guard::is_symlink(&abs_path)
            || nodex_core::path_guard::reject_outside_root(root, &abs_path).is_err()
        {
            if let Ok(raw) = std::fs::read_to_string(&abs_path) {
                let content = frontmatter::canonicalize(&raw);
                match frontmatter::split_frontmatter(&content) {
                    Ok((None, _)) => skip(symlink_skip_note(rel_path)),
                    Ok((Some(_), _)) => {}
                    Err(_) => skip(unclosed_fence_skip_note(rel_path)),
                }
            }
            continue;
        }
        // A read error on a regular in-scope file skips that file with a
        // warning instead of aborting the batch — the same degradation
        // the build's read stage applies, so one unreadable file cannot
        // strand an otherwise-valid migration.
        let raw = match std::fs::read_to_string(&abs_path) {
            Ok(raw) => raw,
            Err(e) => {
                skip(format!(
                    "could not read in-scope file {}: {e}; skipped",
                    nodex_core::path_guard::forward_string(rel_path)
                ));
                continue;
            }
        };
        // Canonicalize (BOM strip + CRLF→LF) before splitting — the same
        // pre-pass the build parser runs — so a CRLF / BOM file authored
        // outside nodex is detected as already having frontmatter rather
        // than misread as bare and given a duplicate injected block. An
        // opened-but-unclosed fence is neither bare nor parseable —
        // injecting frontmatter would bury the malformed block in the
        // body, so the file is skipped with a per-file warning (it also
        // surfaces as a `parse_failure` violation in `check`).
        let content = frontmatter::canonicalize(&raw);
        let (yaml_opt, body) = match frontmatter::split_frontmatter(&content) {
            Ok(split) => split,
            Err(_) => {
                skip(unclosed_fence_skip_note(rel_path));
                continue;
            }
        };

        match yaml_opt {
            Some(_) => {
                // Has frontmatter — never written by migrate. Record the id
                // the build gives it so a bare file in the same batch can be
                // checked against it; one that does not parse holds none.
                if let Ok((mut node, _)) = frontmatter::parse_frontmatter(rel_path, &content) {
                    completion.resolve_identity(&mut node, rel_path);
                    existing.push(ExistingId {
                        rel_path: rel_path.clone(),
                        id: node.id,
                    });
                }
            }
            None => {
                // Bare — candidate for injection. Render now so the
                // planning output matches what would be written.
                let kind = identity::infer_kind(rel_path, &config.identity);
                let inferred_id = identity::infer_id(rel_path, &kind, &config.identity);
                if !asked {
                    existing.push(ExistingId {
                        rel_path: rel_path.clone(),
                        id: inferred_id,
                    });
                    continue;
                }
                let title = frontmatter::extract_h1(body, rel_path);
                let rendered = nodex_core::scaffold::render_default_frontmatter(
                    &inferred_id,
                    &title,
                    kind.as_str(),
                    &[],
                    &config,
                    today,
                );
                planned.push(PlannedMigration {
                    rel_path: rel_path.clone(),
                    id: inferred_id,
                    kind: kind.to_string(),
                    rendered,
                });
            }
        }
    }

    // ─── Phase 2 — collision validation ────────────────────────────
    //
    // Two failure modes to reject *before* writing:
    //   (a) two planned bare files would receive the same id;
    //   (b) a planned id matches the effective id of a file that is
    //       already in scope (would surface as `DUPLICATE_ID` on the
    //       next build).
    //
    // Either case is reported as a `DuplicateId` error with the
    // colliding paths in the message, and no file is touched — the
    // self-consistency invariant says nodex must never write a
    // graph state its own `check` would reject.
    let mut by_id: BTreeMap<&str, Vec<&Path>> = BTreeMap::new();
    for p in &planned {
        by_id.entry(p.id.as_str()).or_default().push(&p.rel_path);
    }
    for (id, paths) in &by_id {
        if paths.len() > 1 {
            return Err(CoreError::DuplicateId {
                id: (*id).to_string(),
                first: paths[0].to_path_buf(),
                second: paths[1].to_path_buf(),
            }
            .into());
        }
    }

    let existing_by_id: BTreeMap<&str, &Path> = existing
        .iter()
        .map(|e| (e.id.as_str(), e.rel_path.as_path()))
        .collect();
    for p in &planned {
        if let Some(existing_path) = existing_by_id.get(p.id.as_str()) {
            return Err(CoreError::DuplicateId {
                id: p.id.clone(),
                first: existing_path.to_path_buf(),
                second: p.rel_path.clone(),
            }
            .into());
        }
    }

    // ─── Phase 3 — apply ───────────────────────────────────────────
    //
    // Every write routes through the one core mutation seam: the transform
    // re-classifies bareness from the bytes the seam just read (closing the
    // plan/apply window — frontmatter that appeared in between is skipped,
    // never buried under a second injected block), and the seam owns the
    // symlink/containment backstop and the read. A read error on one planned
    // file becomes a skip warning, never a batch abort. A dry-run reports the
    // plan without touching the seam.
    //
    // The immutability lock is asked once for the whole batch, after every
    // injection is planned: an injected block changes every field in it, so
    // whether that is refused depends on what the project looks like with all
    // of them landed. Under `--apply`, `changes` lists only files actually
    // written; every skip rides the warnings array.
    let probe = super::git_checkout::write_baseline(root, &config)?;
    let mut changes = Vec::with_capacity(planned.len());
    let mut pending: Vec<(nodex_core::Planned, String, String)> = Vec::new();
    for p in planned {
        if !apply {
            changes.push(MigrationChange {
                path: nodex_core::path_guard::forward_string(&p.rel_path),
                id: p.id,
                kind: p.kind,
            });
            continue;
        }
        let mut skip_note: Option<&'static str> = None;
        let outcome = nodex_core::mutate::plan_file(
            root,
            &p.rel_path,
            |raw| match classify_for_injection(raw, &p.rendered) {
                ApplyDecision::Inject(content) => Ok(Some(content)),
                ApplyDecision::Skip(reason) => {
                    skip_note = Some(reason);
                    Ok(None)
                }
            },
            || symlink_skip_note(&p.rel_path),
        )?;
        match outcome {
            nodex_core::PlanOutcome::Planned(plan) => pending.push((plan, p.id, p.kind)),
            nodex_core::PlanOutcome::Skipped(warning) => warnings.push(nodex_core::Warning::new(
                nodex_core::WarningCode::FileSkipped,
                warning,
            )),
            nodex_core::PlanOutcome::Unchanged => {
                if let Some(reason) = skip_note {
                    warnings.push(nodex_core::Warning::new(
                        nodex_core::WarningCode::FileSkipped,
                        format!(
                            "{} {reason}",
                            nodex_core::path_guard::forward_string(&p.rel_path)
                        ),
                    ));
                }
            }
        }
    }

    let injected: BTreeMap<std::path::PathBuf, (String, String)> = pending
        .iter()
        .map(|(plan, id, kind)| (plan.rel_path.clone(), (id.clone(), kind.clone())))
        .collect();
    let narrowing = nodex_core::narrow(
        &probe,
        root,
        &config,
        &[],
        pending.into_iter().map(|(plan, ..)| plan).collect(),
        today,
    )?;
    // What a lock kept back is only true of a file the write then reached; a
    // file that fails to land was not migrated at all, and saying both would
    // be two accounts of one file.
    let mut kept: BTreeMap<std::path::PathBuf, String> = BTreeMap::new();
    for held in narrowing.held {
        let shown = nodex_core::path_guard::forward_string(&held.rel_path);
        match held.kept {
            nodex_core::Kept::Whole(lock) => warnings.push(nodex_core::Warning::new(
                nodex_core::WarningCode::FileSkipped,
                format!("{shown} is locked ({lock}); it was not migrated"),
            )),
            nodex_core::Kept::Parts(parts) => {
                kept.insert(held.rel_path, nodex_core::named_parts(&parts));
            }
        }
    }
    // The project the batch produces is asked of every rule before anything
    // lands, as every other write is. nodex's own rules find nothing an
    // injection introduces, since it writes only what each document already
    // inferred, so what refuses here reads the bytes rather than the graph:
    // an external rule.
    if !narrowing.writable.is_empty() {
        let before = nodex_core::builder::build_with_overlay(root, &config, &[])
            .context("graph build failed")?;
        let proposal: Vec<_> = narrowing
            .writable
            .iter()
            .map(nodex_core::Planned::proposed)
            .collect();
        let introduced = nodex_core::introduced(
            root,
            &config,
            &before.graph,
            None,
            &proposal,
            nodex_core::ProposalDiff::Configured,
            &probe,
            today,
        )
        .context("the project this migration would produce could not be checked")?;
        if let Some(refusal) = introduced.refusal("migrate --apply") {
            return Err(refusal.into());
        }
    }
    let mut failures = Vec::new();
    for plan in &narrowing.writable {
        let shown = nodex_core::path_guard::forward_string(&plan.rel_path);
        let (id, kind) = &injected[&plan.rel_path];
        // One unwritable file is one skipped migration, for the reason every
        // other skip here is one: an abort leaves the files already written on
        // disk with the envelope reporting none of them.
        match nodex_core::mutate::write_plan(root, plan) {
            Ok(()) => {
                if let Some(parts) = kept.get(&plan.rel_path) {
                    warnings.push(nodex_core::Warning::new(
                        nodex_core::WarningCode::FileSkipped,
                        format!("{shown} was migrated without {parts}, which is locked"),
                    ));
                }
                changes.push(MigrationChange {
                    path: shown,
                    id: id.clone(),
                    kind: kind.clone(),
                });
            }
            Err(e) => {
                failures.push(nodex_core::FileWriteFailure::of(&plan.rel_path, &e));
                warnings.push(nodex_core::Warning::new(
                    nodex_core::WarningCode::FileSkipped,
                    format!(
                        "{shown} could not be written ({}); it was not migrated",
                        nodex_core::error::chain(&e)
                    ),
                ));
            }
        }
    }

    let total = changes.len();
    let data = MigrateResult {
        completion: nodex_core::WriteCompletion::of(
            apply,
            warnings
                .iter()
                .any(|warning| warning.code == nodex_core::WarningCode::FileSkipped),
        ),
        failures,
        changes,
        total,
        applied: apply,
    };
    Ok(emit_batch_write(
        &data,
        &data.failures,
        warnings,
        &probe,
        pretty,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_injects_into_a_still_bare_file() {
        let rendered = "id: \"doc\"\ntitle: \"Doc\"";
        match classify_for_injection("# Doc\nBody.\n", rendered) {
            ApplyDecision::Inject(content) => {
                assert_eq!(
                    content,
                    "---\nid: \"doc\"\ntitle: \"Doc\"\n---\n# Doc\nBody.\n"
                );
            }
            ApplyDecision::Skip(reason) => panic!("bare file must inject, skipped: {reason}"),
        }
    }

    #[test]
    fn classify_skips_when_frontmatter_appeared_between_plan_and_apply() {
        // The plan/apply window: a file that was bare at plan time but
        // carries frontmatter by apply time must be skipped, never
        // given a second injected block on top of the existing one.
        let rendered = "id: \"doc\"\ntitle: \"Doc\"";
        let raced = "---\nid: someone-else\n---\n# Doc\n";
        match classify_for_injection(raced, rendered) {
            ApplyDecision::Skip(reason) => assert!(reason.contains("already has frontmatter")),
            ApplyDecision::Inject(content) => {
                panic!("must not double-inject; would have written:\n{content}")
            }
        }
    }

    #[test]
    fn classify_skips_a_fence_that_appeared_between_plan_and_apply() {
        let rendered = "id: \"doc\"";
        match classify_for_injection("---\nid: broken\n# never closed\n", rendered) {
            ApplyDecision::Skip(reason) => assert!(reason.contains("unclosed")),
            ApplyDecision::Inject(_) => panic!("an unclosed fence is not a bare file"),
        }
    }

    #[test]
    fn classify_treats_bom_crlf_frontmatter_as_present() {
        // Canonicalization runs before the split, so a BOM/CRLF file
        // authored outside nodex is never misread as bare.
        let raced = "\u{FEFF}---\r\nid: x\r\n---\r\nBody.\r\n";
        match classify_for_injection(raced, "id: \"doc\"") {
            ApplyDecision::Skip(reason) => assert!(reason.contains("already has frontmatter")),
            ApplyDecision::Inject(_) => panic!("BOM/CRLF frontmatter must be detected"),
        }
    }
}
