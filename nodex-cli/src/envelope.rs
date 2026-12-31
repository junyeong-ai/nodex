//! The one JSON envelope encoder shared by every bin target in this
//! crate: the `nodex` binary consumes it through `format`, and the
//! `contract-gate` binary includes the same file via `#[path]` — one
//! stable error-envelope contract, one encoder.

use serde::Serialize;
use serde_json::ser::{Formatter, Serializer};
use std::io::{self, Write};

/// Standard error envelope: `{"ok": false, "error": {code, message}}`.
#[derive(Serialize)]
pub struct ErrorEnvelope {
    pub ok: bool,
    pub error: ErrorDetail,
}

#[derive(Serialize)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
}

impl ErrorEnvelope {
    /// The minimal constructor every classifier funnels into: the
    /// caller supplies the machine-dispatch `code` and the human
    /// `message`; the envelope shape itself is owned here.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: ErrorDetail {
                code: code.into(),
                message: message.into(),
            },
        }
    }
}

/// JSON with each element of a list the answer or its envelope holds on a line
/// of its own and everything inside the element on that line, so that `head`,
/// `tail` and `rg` cut an answer by its items.
#[derive(Default)]
struct ItemPerLine {
    /// How many arrays and objects are open.
    depth: usize,
    /// Whether the array being closed holds an element.
    filled: bool,
}

impl ItemPerLine {
    /// The envelope, its `data` and a list of that.
    const LISTS: usize = 3;

    fn lists(&self) -> bool {
        self.depth <= Self::LISTS
    }
}

impl Formatter for ItemPerLine {
    fn begin_array<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.depth += 1;
        self.filled = false;
        writer.write_all(b"[")
    }

    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        writer.write_all(match (first, self.lists()) {
            (true, true) => b"\n",
            (true, false) => b"",
            (false, true) => b",\n",
            (false, false) => b",",
        })
    }

    fn end_array_value<W: ?Sized + Write>(&mut self, _writer: &mut W) -> io::Result<()> {
        self.filled = true;
        Ok(())
    }

    fn end_array<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        if self.filled && self.lists() {
            writer.write_all(b"\n")?;
        }
        self.depth -= 1;
        writer.write_all(b"]")
    }

    fn begin_object<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.depth += 1;
        writer.write_all(b"{")
    }

    fn end_object<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.depth -= 1;
        writer.write_all(b"}")
    }
}

/// Print a serializable value as JSON to stdout, an item to a line, or
/// indented throughout where `pretty`.
pub fn print_json<T: Serialize>(value: &T, pretty: bool) {
    // Serialization only fails on non-serializable types (e.g., maps with non-string keys).
    // All our types use String keys, so this is safe.
    let mut json = Vec::new();
    if pretty {
        value.serialize(&mut Serializer::pretty(&mut json))
    } else {
        value.serialize(&mut Serializer::with_formatter(
            &mut json,
            ItemPerLine::default(),
        ))
    }
    .expect("all nodex types are JSON-serializable");
    json.push(b'\n');
    print(&json);
}

/// Write a whole answer to stdout.
///
/// Stdout is the answer's only channel, so a write that fails ends the
/// process with exit 2 whatever the command was about to exit with: a
/// `nodex check | head` under `pipefail` must not read as a check that passed.
/// A reader that closed the pipe asked for no more output, so that exit is
/// silent; any other failure — a full disk behind a redirect — is named on
/// stderr, the one channel left.
pub fn print(answer: &[u8]) {
    let written = {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(answer).and_then(|()| stdout.flush())
    };
    if let Err(err) = written {
        if err.kind() != std::io::ErrorKind::BrokenPipe {
            let _ = writeln!(
                std::io::stderr(),
                "cannot write the answer to stdout: {err}"
            );
        }
        std::process::exit(2);
    }
}
