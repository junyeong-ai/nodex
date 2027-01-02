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

/// `FileSkipped` note for a file left as it stands, and `why`.
fn not_migrated_note(rel_path: &Path, why: &dyn std::fmt::Display) -> String {
    format!(
        "{} was not migrated: {why}",
        nodex_core::path_guard::forward_string(rel_path)
    )
}

const HAS_FRONTMATTER: &str = "it has frontmatter already";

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

/// What was decided for the bytes the mutation seam read — the file is
/// re-classified from those exact bytes, so frontmatter that appeared since
/// the scan is detected and skipped rather than buried under a second
/// injected block.
enum Injection {
    /// Still bare: the document composed from the planned frontmatter
    /// and the body just read.
    Inject(String),
    /// No longer a migration target; the reason rides the warnings array.
    Skip(String),
}

/// Re-classify bareness from `raw` (the bytes the mutation seam just
/// read) and compose the injected document. Canonicalizes (BOM strip +
/// CRLF→LF) before splitting — the same pre-pass the build parser runs
/// — so a BOM / CRLF file is never misread as bare.
fn classify_for_injection(raw: &str, rendered: &str) -> Injection {
    let content = frontmatter::canonicalize(raw);
    match frontmatter::split_frontmatter(&content) {
        Ok((None, body)) => Injection::Inject(format!("---\n{rendered}\n---\n{body}")),
        Ok((Some(_), _)) => Injection::Skip(
            "was not migrated: frontmatter appeared in it while this ran, and the existing block \
             wins"
                .to_string(),
        ),
        Err(error) => Injection::Skip(format!("was not migrated: {error}")),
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
        warnings.extend(scan.unread_warnings("migrate"));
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
                    // A document at the other end of the link is migrated there.
                    Ok((None, _))
                        if !named.contains(rel_path)
                            && nodex_core::builder::scanner::file_of_link(root, rel_path)
                                .is_some_and(|file| paths.contains(&file)) => {}
                    Ok((None, _)) => skip(symlink_skip_note(rel_path)),
                    Ok((Some(_), _)) if named.contains(rel_path) => {
                        skip(not_migrated_note(rel_path, &HAS_FRONTMATTER));
                    }
                    Ok((Some(_), _)) => {}
                    Err(error) => skip(not_migrated_note(rel_path, &error)),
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
        // than misread as bare and given a duplicate injected block. A
        // block the split refuses is neither bare nor parseable —
        // injecting frontmatter would bury it in the body, so the file is
        // skipped with a per-file warning (it also surfaces as a
        // `parse_failure` violation in `check`).
        let content = frontmatter::canonicalize(&raw);
        let (yaml_opt, body) = match frontmatter::split_frontmatter(&content) {
            Ok(split) => split,
            Err(error) => {
                skip(not_migrated_note(rel_path, &error));
                continue;
            }
        };

        match yaml_opt {
            Some(_) => {
                // Has frontmatter — never written by migrate. Record the id
                // the build gives it so a bare file in the same batch can be
                // checked against it.
                match frontmatter::parse_frontmatter(rel_path, &content) {
                    Ok((mut node, _)) => {
                        completion.resolve_identity(&mut node, rel_path);
                        existing.push(ExistingId {
                            rel_path: rel_path.clone(),
                            id: node.id,
                        });
                        if named.contains(rel_path) {
                            skip(not_migrated_note(rel_path, &HAS_FRONTMATTER));
                        }
                    }
                    Err(error) => skip(not_migrated_note(
                        rel_path,
                        &nodex_core::error::chain(&error),
                    )),
                }
            }
            None => {
                // Bare — candidate for injection.
                let kind = identity::infer_kind(rel_path, &config.identity);
                let inferred_id = identity::infer_id(rel_path, &kind, &config.identity);
                if !asked {
                    existing.push(ExistingId {
                        rel_path: rel_path.clone(),
                        id: inferred_id,
                    });
                    continue;
                }
                let rendered = nodex_core::scaffold::frontmatter_of_bare(
                    rel_path,
                    body,
                    &inferred_id,
                    &config,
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
            return Err(nodex_core::builder::duplicate_id(root, id, paths[0], paths[1]).into());
        }
    }

    let existing_by_id: BTreeMap<&str, &Path> = existing
        .iter()
        .map(|e| (e.id.as_str(), e.rel_path.as_path()))
        .collect();
    for p in &planned {
        if let Some(existing_path) = existing_by_id.get(p.id.as_str()) {
            let duplicate =
                nodex_core::builder::duplicate_id(root, &p.id, existing_path, &p.rel_path);
            return Err(duplicate.into());
        }
    }

    // ─── Phase 3 — gate, then write ────────────────────────────────
    //
    // A dry-run answers for what `--apply` would do, so both run every gate
    // and only the write is withheld.
    //
    // Every write routes through the one core mutation seam: the transform
    // re-classifies bareness from the bytes the seam just read (frontmatter
    // that appeared since the scan is skipped, never buried under a second
    // injected block), and the seam owns the symlink/containment backstop and
    // the read. A read error on one planned file becomes a skip warning, never
    // a batch abort.
    //
    // `changes` lists only files that land; every skip rides the warnings
    // array.
    let probe = super::git_checkout::write_baseline(root, &config)?;
    let mut changes = Vec::with_capacity(planned.len());
    let mut pending: Vec<(nodex_core::Planned, String, String)> = Vec::new();
    for p in planned {
        let mut skip_note: Option<String> = None;
        let outcome = nodex_core::mutate::plan_file(
            root,
            &p.rel_path,
            |raw| match classify_for_injection(raw, &p.rendered) {
                Injection::Inject(content) => Ok(Some(content)),
                Injection::Skip(reason) => {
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

    // The project the batch produces is asked of every rule before anything
    // lands, as every other write is. nodex's own rules, a lock among them,
    // find nothing an injection introduces, since it writes only what each
    // document already inferred, so what refuses here reads the bytes rather
    // than the graph: an external rule.
    if !pending.is_empty() {
        let before = nodex_core::builder::build_with_overlay(root, &config, &[])
            .context("graph build failed")?;
        let proposal: Vec<_> = pending.iter().map(|(plan, ..)| plan.proposed()).collect();
        let introduced = nodex_core::introduced(
            root,
            &config,
            &before.graph,
            &nodex_core::Restated::default(),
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
    for (plan, id, kind) in pending {
        let shown = nodex_core::path_guard::forward_string(&plan.rel_path);
        // One unwritable file is one skipped migration, for the reason every
        // other skip here is one: an abort leaves the files already written on
        // disk with the envelope reporting none of them.
        let landed = match apply {
            true => nodex_core::mutate::write_plan(root, &plan),
            false => Ok(()),
        };
        match landed {
            Ok(()) => {
                changes.push(MigrationChange {
                    path: shown,
                    id,
                    kind,
                    frontmatter: frontmatter::split_frontmatter(&plan.content)
                        .ok()
                        .and_then(|(block, _)| block)
                        .unwrap_or_default()
                        .to_string(),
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
            Injection::Inject(content) => {
                assert_eq!(
                    content,
                    "---\nid: \"doc\"\ntitle: \"Doc\"\n---\n# Doc\nBody.\n"
                );
            }
            Injection::Skip(reason) => panic!("bare file must inject, skipped: {reason}"),
        }
    }

    #[test]
    fn classify_skips_when_frontmatter_appeared_since_the_scan() {
        // A file that was bare when it was scanned but carries frontmatter
        // when it is read must be skipped, never given a second injected
        // block on top of the existing one.
        let rendered = "id: \"doc\"\ntitle: \"Doc\"";
        let raced = "---\nid: someone-else\n---\n# Doc\n";
        match classify_for_injection(raced, rendered) {
            Injection::Skip(reason) => assert!(reason.contains("frontmatter appeared")),
            Injection::Inject(content) => {
                panic!("must not double-inject; would have written:\n{content}")
            }
        }
    }

    #[test]
    fn classify_skips_a_fence_that_appeared_since_the_scan() {
        let rendered = "id: \"doc\"";
        match classify_for_injection("---\nid: broken\n# never closed\n", rendered) {
            Injection::Skip(reason) => assert!(reason.contains("missing closing delimiter")),
            Injection::Inject(_) => panic!("an unclosed fence is not a bare file"),
        }
    }

    #[test]
    fn classify_treats_bom_crlf_frontmatter_as_present() {
        // Canonicalization runs before the split, so a BOM/CRLF file
        // authored outside nodex is never misread as bare.
        let raced = "\u{FEFF}---\r\nid: x\r\n---\r\nBody.\r\n";
        match classify_for_injection(raced, "id: \"doc\"") {
            Injection::Skip(reason) => assert!(reason.contains("frontmatter appeared")),
            Injection::Inject(_) => panic!("BOM/CRLF frontmatter must be detected"),
        }
    }
}
