use anyhow::Result;
use clap::Subcommand;
use std::path::Path;

use std::collections::BTreeSet;

use nodex_core::export::{CommandManifestEntry, CommandsManifest, FlagEntry, PositionalEntry};

use crate::format::{Envelope, emit_read, print_json};

#[derive(Subcommand)]
pub enum ExportCommand {
    /// Emit the project's frontmatter JSON Schema (draft 2020-12)
    Schema,
    /// Emit closed-enum manifest (kinds, statuses, per-field enums)
    Enums,
    /// Emit the active-rules manifest (built-in + config-driven rules). A
    /// policy row at `info` is no rule: `query issues` counts what it claims
    Rules,
    /// Emit the JSON Schema of every CLI envelope shape (for codegen)
    EnvelopeSchema,
    /// Emit the resolved document-locating surface (scope, output, parser, identity, initial status)
    Config,
    /// Emit the authoritative CLI invocation grammar (leaf paths, positionals, flags with their defaults and values, payload-schema keys)
    Commands,
    /// Emit the error-code, warning-code and exit-code vocabularies (closed sets, for codegen)
    Diagnostics,
}

pub fn run(root: &Path, cmd: ExportCommand, pretty: bool) -> Result<()> {
    // `envelope-schema`, `commands`, and `diagnostics` are pure
    // introspection — none consults `nodex.toml` (the envelope, the CLI
    // grammar, and the error/exit-code vocabulary are the same in every
    // project), so they skip the `load_project` round-trip the
    // config-derived manifests need.
    match cmd {
        ExportCommand::EnvelopeSchema => {
            let manifest = nodex_core::export::export_envelope_schema();
            print_json(&Envelope::success(manifest), pretty);
        }
        ExportCommand::Commands => {
            print_json(&Envelope::success(commands_manifest()), pretty);
        }
        ExportCommand::Diagnostics => {
            // Pure introspection — the error/exit-code vocabulary is the
            // same in every project, so no `load_project` round-trip.
            print_json(
                &Envelope::success(nodex_core::export::export_diagnostics()),
                pretty,
            );
        }
        ExportCommand::Schema => {
            let config = nodex_core::load_project(root)?;
            emit_read(nodex_core::export::export_schema(&config), &config, pretty);
        }
        ExportCommand::Enums => {
            let config = nodex_core::load_project(root)?;
            emit_read(nodex_core::export::export_enums(&config), &config, pretty);
        }
        ExportCommand::Rules => {
            let config = nodex_core::load_project(root)?;
            emit_read(nodex_core::export::export_rules(&config), &config, pretty);
        }
        ExportCommand::Config => {
            let config = nodex_core::load_project(root)?;
            emit_read(nodex_core::export::export_config(&config), &config, pretty);
        }
    }
    Ok(())
}

/// Build the commands manifest from the same clap tree the binary
/// parses (`Cli::command()`), so the published grammar can never drift
/// from the real surface — the bijection test in `main.rs` consumes
/// exactly this manifest.
pub(crate) fn commands_manifest() -> CommandsManifest {
    use clap::CommandFactory;
    let mut cli = crate::Cli::command();
    // Building propagates each global flag down to the leaves that accept it,
    // so a leaf's own arguments are what an invocation of it may spell.
    cli.build();
    let global: Vec<&clap::Arg> = cli
        .get_arguments()
        .filter(|arg| arg.is_global_set())
        .collect();
    let global_ids: BTreeSet<&str> = global.iter().map(|arg| arg.get_id().as_str()).collect();
    let mut commands = Vec::new();
    let mut path = Vec::new();
    collect_leaves(&cli, &global_ids, &mut path, &mut commands);
    CommandsManifest {
        version: env!("CARGO_PKG_VERSION").to_string(),
        global_flags: global.into_iter().map(flag_entry).collect(),
        commands,
    }
}

/// Walk every leaf subcommand (depth-first, clap declaration order). A
/// leaf has no further subcommands; clap's auto-generated `help` is
/// not a contract leaf.
fn collect_leaves(
    cmd: &clap::Command,
    global_ids: &BTreeSet<&str>,
    path: &mut Vec<String>,
    out: &mut Vec<CommandManifestEntry>,
) {
    for sub in cmd.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        path.push(sub.get_name().to_string());
        if sub.get_subcommands().next().is_none() {
            out.push(leaf_entry(sub, global_ids, path));
        } else {
            collect_leaves(sub, global_ids, path, out);
        }
        path.pop();
    }
}

fn leaf_entry(
    leaf: &clap::Command,
    global_ids: &BTreeSet<&str>,
    path: &[String],
) -> CommandManifestEntry {
    let schema = path.join(".");
    let positionals = leaf
        .get_positionals()
        .map(|arg| PositionalEntry {
            name: arg.get_id().to_string(),
            required: arg.is_required_set(),
            repeatable: matches!(arg.get_action(), clap::ArgAction::Append),
        })
        .collect();
    let flags = leaf
        .get_arguments()
        .filter(|arg| {
            !arg.is_positional()
                && !global_ids.contains(arg.get_id().as_str())
                && !matches!(
                    arg.get_action(),
                    clap::ArgAction::Help | clap::ArgAction::HelpShort | clap::ArgAction::HelpLong
                )
        })
        .map(flag_entry)
        .collect();
    let one_of = leaf
        .get_groups()
        .filter(|group| group.is_required_set() && !(*group).clone().is_multiple())
        .map(|group| {
            group
                .get_args()
                .filter_map(|id| leaf.get_arguments().find(|arg| arg.get_id() == id))
                .map(|arg| match arg.get_long() {
                    Some(long) => format!("--{long}"),
                    None => arg.get_id().to_string(),
                })
                .collect()
        })
        .collect();
    CommandManifestEntry {
        path: path.to_vec(),
        schema,
        positionals,
        flags,
        one_of,
    }
}

fn flag_entry(arg: &clap::Arg) -> FlagEntry {
    let takes_value = arg.get_action().takes_values();
    let default = (arg.get_default_values().first())
        .filter(|_| takes_value)
        .map(|value| value.to_string_lossy().into_owned());
    let values = match takes_value {
        true => (arg.get_possible_values().iter())
            .map(|value| value.get_name().to_string())
            .collect(),
        false => Vec::new(),
    };
    FlagEntry {
        long: arg.get_long().map(str::to_string),
        short: arg.get_short().map(String::from),
        takes_value,
        repeatable: matches!(
            arg.get_action(),
            clap::ArgAction::Append | clap::ArgAction::Count
        ),
        required: arg.is_required_set(),
        default,
        values,
    }
}
