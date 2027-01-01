use anyhow::Result;
use clap::Args;
use std::path::Path;

use crate::format::{Envelope, print_json};

use super::git_checkout::{Checkout, ResolvedRef, Sides, ensure_repository};

/// Args for `nodex diff`.
#[derive(Args)]
pub struct DiffArgs {
    /// The "before" git ref (commit, branch, tag).
    pub before: String,
    /// The "after" git ref.
    pub after: String,
}

pub fn run(root: &Path, args: DiffArgs, pretty: bool) -> Result<()> {
    let repository = ensure_repository(root, "nodex diff")?;
    let before = ResolvedRef::resolve(&repository, &args.before)?;
    let after = ResolvedRef::resolve(&repository, &args.after)?;
    let checkout = Checkout::acquire(&repository)?;
    let sides = Sides::read(root, &repository, &checkout, &before, &after)?;
    let diff = nodex_core::diff::compute_diff(&sides.before.graph, &sides.after.graph);
    print_json(&Envelope::with_warnings(diff, sides.warnings), pretty);
    Ok(())
}
