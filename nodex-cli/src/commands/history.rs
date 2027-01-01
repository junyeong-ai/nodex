use anyhow::Result;
use clap::Args;
use std::path::Path;

use nodex_core::error::{Error, Lookup};

use crate::format::{emit_read_with, print};

use super::git_checkout::ensure_repository;

#[derive(Args)]
pub struct HistoryArgs {
    /// Node identifier. Without it and `--path`, every document a commit or the
    /// working tree removed whose id is gone is listed, without its body. Only
    /// paths today's `[scope]` admits are looked at, under today's ids
    #[arg(value_name = "ID", group = "document")]
    pub id: Option<String>,
    /// Project-relative file path (mutually exclusive with `<id>`)
    #[arg(long, value_name = "FILE", group = "document")]
    pub path: Option<String>,
    /// Print the document's text alone, not JSON: the first item's, where the
    /// id or path was several documents'
    #[arg(long, requires = "document")]
    pub body: bool,
}

/// `nodex history` — the documents history recorded that the project no longer
/// holds: under an id, at a path, or every removed one whose id is gone.
pub fn run(root: &Path, args: HistoryArgs, pretty: bool) -> Result<()> {
    let config = nodex_core::load_project(root)?;
    let repository = ensure_repository(root, "nodex history")?;
    let path = args
        .path
        .map(|path| nodex_core::path_guard::normalize_for_lookup(&path, root))
        .transpose()?;
    let subject = match (args.id.as_deref(), path.as_deref()) {
        (Some(id), None) => Some(nodex_core::HistorySubject::Id(id)),
        (None, Some(path)) => Some(nodex_core::HistorySubject::Path(path)),
        (None, None) => None,
        (Some(_), Some(_)) => unreachable!("clap refuses <id> beside --path"),
    };
    let outcome = nodex_core::find_history(root, &config, &repository, subject)?;
    if !args.body {
        emit_read_with(outcome.report, outcome.warnings, &config, pretty);
        return Ok(());
    }
    let report = outcome.report;
    let first = report.items.into_iter().next();
    let body = first
        .and_then(|item| item.body)
        .ok_or_else(|| Error::NeverRemoved {
            asked: match path {
                Some(path) => Lookup::Path(path.into()),
                None => Lookup::Id(args.id.unwrap_or_default()),
            },
            unparsed: report.unparsed,
        })?;
    print(body.as_bytes());
    Ok(())
}
