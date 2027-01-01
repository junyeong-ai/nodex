use nodex_core::{Config, Warning};
use serde::Serialize;

pub use crate::envelope::{ErrorEnvelope, print, print_json};

/// Emit a read-only command's payload, appending the binary-compat
/// advisory (if the running binary falls outside `meta.nodex_version`)
/// to the envelope warnings. The single seam where read output merges
/// this cross-cutting advisory, so no query handler has to remember it.
pub fn emit_read<T: Serialize>(data: T, config: &Config, pretty: bool) {
    emit_read_with(data, vec![], config, pretty);
}

/// [`emit_read`] for commands that already carry domain warnings (e.g.
/// `build` surfacing skipped rules); the advisory is merged in.
pub fn emit_read_with<T: Serialize>(
    data: T,
    mut warnings: Vec<Warning>,
    config: &Config,
    pretty: bool,
) {
    if let Some(advisory) = nodex_core::binary_compat_warning(config) {
        warnings.push(advisory);
    }
    print_json(&Envelope::with_warnings(data, warnings), pretty);
}

/// Emit a mutating command's payload, appending everything about the run's
/// immutability baseline a caller must see: a configured baseline that could
/// not engage, and the baseline build's own warnings — a document that failed
/// to parse there has no baseline node, so no lock guards it. The single
/// seam where write output merges these, so no mutation handler has to
/// remember them: a run whose configured locks were never enforced is
/// precisely the failure a caller cannot see from the result alone.
///
/// The read-side twin is [`emit_read_with`], which merges the
/// binary-compat advisory — a condition a mutating command has already
/// *failed* on (`load_project_for_mutation`), so each seam carries
/// exactly the advisory its plane can produce.
pub fn emit_write<T: Serialize>(
    data: T,
    mut warnings: Vec<Warning>,
    probe: &nodex_core::BaselineProbe,
    pretty: bool,
) {
    warnings.extend(probe.advisories().iter().cloned());
    print_json(&Envelope::with_warnings(data, warnings), pretty);
}

/// [`emit_write`] for a command that writes several documents: exits 2 when
/// any write failed, with the result still on stdout. The handler returns this
/// code to `main`; a batch emitted through [`emit_write`] would list its
/// `failures` and exit 0.
pub fn emit_batch_write<T: Serialize>(
    data: &T,
    failures: &[nodex_core::FileWriteFailure],
    warnings: Vec<Warning>,
    probe: &nodex_core::BaselineProbe,
    pretty: bool,
) -> std::process::ExitCode {
    emit_write(data, warnings, probe, pretty);
    if failures.is_empty() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(2)
    }
}

/// Standard JSON envelope for all CLI output.
#[derive(Serialize)]
pub struct Envelope<T: Serialize> {
    pub ok: bool,
    pub data: T,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Warning>,
}

impl<T: Serialize> Envelope<T> {
    pub fn success(data: T) -> Self {
        Self {
            ok: true,
            data,
            warnings: vec![],
        }
    }

    pub fn with_warnings(data: T, warnings: Vec<Warning>) -> Self {
        Self {
            ok: true,
            data,
            warnings,
        }
    }
}

impl ErrorEnvelope {
    pub fn from_error(err: &anyhow::Error) -> Self {
        Self::new(classify_error(err), format!("{err:#}"))
    }

    /// Convert a clap parse error into the JSON envelope. Covers
    /// unknown arguments, unknown subcommands, invalid values, missing
    /// required arguments — every parse-time mismatch. Informational
    /// exits (`--help`, `--version`) are NOT routed here; they remain
    /// human-readable per CLI convention.
    pub fn from_clap_error(err: &clap::Error) -> Self {
        Self::new("INVALID_ARGUMENT", err.render().to_string())
    }
}

fn classify_error(err: &anyhow::Error) -> String {
    err.chain()
        .find_map(|cause| {
            cause
                .downcast_ref::<nodex_core::error::Error>()
                .map(|e| e.code())
        })
        .unwrap_or("INTERNAL_ERROR")
        .to_string()
}
