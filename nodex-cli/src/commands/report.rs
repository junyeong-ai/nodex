use anyhow::{Context, Result};
use jiff::civil::Date;
use std::path::Path;

use nodex_core::command_result::ReportResult;

use crate::format::emit_read_with;

pub fn run(root: &Path, pretty: bool, today: Date) -> Result<()> {
    let config = nodex_core::load_project(root)?;

    let result = nodex_core::builder::build(root, &config, false).context("graph build failed")?;

    let output_dir = root.join(&config.output.dir);

    let md = nodex_core::output::markdown::render_markdown(
        &result.graph,
        &config,
        &result.warnings,
        today,
    );
    nodex_core::output::write(root, &output_dir.join(nodex_core::output::REPORT_FILE), &md)
        .context("failed to write Markdown report")?;

    emit_read_with(
        ReportResult {
            generated: vec![nodex_core::output::REPORT_FILE.into()],
            // Forward-slashed like every other path nodex emits: the JSON
            // contract's path language is the same on every platform, and a
            // consumer joining this against a document path must not have to
            // reconcile two separators.
            output_dir: nodex_core::path_guard::forward_string(&output_dir),
        },
        result.warnings,
        &config,
        pretty,
    );

    Ok(())
}
