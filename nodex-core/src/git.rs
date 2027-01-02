//! The repository a project is tracked in — resolved from the project's
//! own location, bound explicitly, and the one seam every `git`
//! invocation is built through.
//!
//! Two levels, and neither lets anything but the project's location
//! decide what git measures. [`command`] builds an invocation the
//! ambient environment cannot redirect, for a directory that need not
//! hold a repository yet — a fixture's `git init`, and the private
//! probes this module resolves a binding from.
//! [`Repository`] is that binding: which git directory, which
//! work tree, and *where inside that work tree the project sits*. The
//! prefix is what makes a project that is not the repository's top level
//! measure itself rather than the repository: every path handed to git
//! goes through [`Repository::tracked_path`], and every checkout of a
//! past ref is graphed from [`Repository::locate`].
//!
//! On top of the binding, the immutability guards read a document's
//! baseline as a graph, [`History`] indexes a revision range by the paths
//! its commits changed so the drift measurement (`rules::git_drift`) can ask
//! about every document without asking git about every document, and the
//! CLI checks past trees out through [`Repository::checkout_command`] into
//! directories kept under [`Repository::common_dir`], removing what
//! [`Repository::converted_files`] names when a run is done
//! (`commands/git_checkout.rs`).

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Variables that reinterpret the path arguments this seam passes. An
/// inherited `GIT_ICASE_PATHSPECS` makes the drift probe count commits
/// on a case-variant of the path it was asked about, and each of the
/// four is rejected outright by the `--literal-pathspecs` every
/// invocation here pins ("global 'literal' pathspec setting is
/// incompatible with all other global pathspec settings"), which would
/// turn a measurement into a failure.
const PATHSPEC_SEMANTICS: [&str; 4] = [
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// Every variable cleared before a `git` process starts: the repository
/// git would otherwise select for itself, plus the pathspec group above.
///
/// The repository-identity group is `git rev-parse --local-env-vars` —
/// git's own answer, and the same set git clears before running a
/// command in a different repository. It is read from the installed
/// binary rather than frozen here, so the seam tracks the git it is
/// driving instead of the git that was current when this was written.
///
/// The variables that *bound discovery* (`GIT_CEILING_DIRECTORIES`,
/// `GIT_DISCOVERY_ACROSS_FILESYSTEM`) are deliberately left alone. They
/// cannot point an invocation at a different repository — they only
/// decide whether the one above the project is found at all, an outcome
/// this crate reports rather than papers over. Clearing them would
/// override a deliberate operator setting and lose a work tree that
/// legitimately straddles a mount boundary.
///
/// Probed once per process, caching only success — a failed probe leaves
/// the cell empty so a later call retries instead of treating one
/// transient spawn failure as "no git for the rest of this process".
fn overriding_variables() -> io::Result<&'static [String]> {
    static VARS: OnceLock<Vec<String>> = OnceLock::new();
    if let Some(vars) = VARS.get() {
        return Ok(vars);
    }
    let output = bare().args(["rev-parse", "--local-env-vars"]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git rev-parse --local-env-vars failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let local: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if local.is_empty() {
        return Err(io::Error::other(
            "git rev-parse --local-env-vars listed nothing, so no repository scope can be \
             established",
        ));
    }
    Ok(VARS.get_or_init(|| {
        local
            .into_iter()
            .chain(PATHSPEC_SEMANTICS.iter().map(|v| (*v).to_owned()))
            .collect()
    }))
}

/// A bare `git`, carrying whatever environment this process inherited.
/// The only legitimate caller is [`overriding_variables`], whose
/// question — "which variables does this git treat as repository-local?"
/// — needs no repository and must be answerable before any scope exists.
#[expect(
    clippy::disallowed_methods,
    reason = "the one place the git binary is named; every other invocation is built from here"
)]
fn bare() -> Command {
    Command::new("git")
}

/// A `git` invocation with the environment neutralised, pathspec
/// interpretation pinned, and `cwd` as its working directory.
fn scoped(cleared: &'static [String], cwd: &Path) -> Command {
    let mut git = bare();
    for var in cleared {
        git.env_remove(var);
    }
    // Paths this seam passes are filesystem paths, never patterns: the
    // graph and the resolver produce them, and a document or code path
    // may legitimately contain `*`, `?` or `[`.
    git.arg("--literal-pathspecs");
    git.current_dir(cwd);
    git
}

/// A `git` invocation started in `dir` that the ambient environment
/// cannot redirect.
///
/// A working directory only decides where git *starts* looking for a
/// repository: git skips that search outright when `GIT_DIR` is set, and
/// consults `GIT_INDEX_FILE` / `GIT_OBJECT_DIRECTORY` / `GIT_COMMON_DIR`
/// whether or not it is. Server-side hooks export `GIT_DIR` plus an
/// absolute `GIT_OBJECT_DIRECTORY`, `git submodule foreach` exports
/// `GIT_DIR`, and every shell-based git subcommand sourcing
/// `git-sh-setup` exports it too — so an inherited environment silently
/// points an invocation at a repository other than the one being
/// analysed, and each consequence is a wrong answer wearing the shape of
/// a right one. Every variable that can redirect an invocation — the set
/// git itself reports as repository-local, plus the ones that reinterpret
/// a path argument — is cleared, so `dir` is the only thing that decides
/// which repository answers.
///
/// This is the level *below* [`Repository`]: an invocation for a
/// directory that need not hold a repository yet, which outside this
/// module means a fixture's `git init`. Anything that reads or writes
/// repository state goes through the resolved binding instead, which
/// additionally pins the git directory, the work tree, and the project's
/// prefix within it.
///
/// `Err` when git cannot be invoked at all: no scope can be
/// established, so callers take the git-unavailable path they already
/// have rather than run an unscoped command.
pub fn command(dir: &Path) -> io::Result<Command> {
    Ok(scoped(overriding_variables()?, dir))
}

/// One `rev-parse` answer, or `None` when the question does not apply to
/// `dir` (it holds no repository, or holds a bare one).
///
/// The whole of stdout, minus the single newline that terminates it, is
/// the answer. That is the only unambiguous reading: git does not quote
/// or escape the paths `rev-parse` reports and offers no NUL-delimited
/// mode, so an invocation carrying several answers cannot be split back
/// into them — a path component may itself contain a newline, which is
/// legal on POSIX filesystems. One question per invocation is what makes
/// the answer exact.
///
/// The bytes become a path without passing through a `String`: the
/// repository's own location is the operating system's to spell, and a
/// lossy decode would hand git a path that does not exist while looking
/// like one that does.
fn answer(cleared: &'static [String], dir: &Path, question: &str) -> io::Result<Option<PathBuf>> {
    let output = scoped(cleared, dir)
        .args(["rev-parse", question])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(answered_path(output.stdout)?))
}

/// What git's finding no repository at `root` means while `dir` holds one.
/// Git exits the same for one it refuses, for an owner it does not trust most
/// often, as in a CI container, and for one the operator bounds discovery away
/// from. Asked without those bounds it opens the second, and the project is
/// under none.
fn refused(cleared: &'static [String], root: &Path, dir: &Path) -> io::Result<Option<Repository>> {
    let output = scoped(cleared, root)
        .env_remove("GIT_CEILING_DIRECTORIES")
        .env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1")
        .args(["rev-parse", "--absolute-git-dir"])
        .output()?;
    if output.status.success() {
        return Ok(None);
    }
    Err(io::Error::other(format!(
        "git does not open the repository at {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

/// The one path a single-answer `rev-parse` wrote: its stdout less the
/// newline that terminates it, byte-exact.
fn answered_path(mut bytes: Vec<u8>) -> io::Result<PathBuf> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    // Windows forbids control characters in a path component, so a
    // carriage return there is a line terminator and never data; on a
    // POSIX filesystem it can be part of the name and must survive.
    #[cfg(windows)]
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    os_path(bytes)
}

/// A path from git's stdout, byte-exact.
#[cfg(unix)]
fn os_path(bytes: Vec<u8>) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Windows paths are Unicode and git spells them UTF-8, so a decode
/// failure is a real anomaly rather than a legal name this seam should
/// carry.
#[cfg(not(unix))]
fn os_path(bytes: Vec<u8>) -> io::Result<PathBuf> {
    String::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|e| io::Error::other(format!("git reported a path that is not UTF-8: {e}")))
}

/// A project-relative path as git spells one — forward-slashed, and the
/// document's own bytes.
///
/// The graph keeps a document's path exactly as the filesystem gave it, and
/// the crate's display form folds `\` to `/` for a stable JSON contract. On
/// unix a `\` is an ordinary byte in a name rather than a separator, so
/// folding it here would measure a path no ref records.
#[cfg(unix)]
fn git_path(rel_path: &Path) -> std::ffi::OsString {
    rel_path.as_os_str().to_owned()
}

/// Windows spells separators `\`, so they do have to fold — and every path
/// reaching this seam is UTF-8 there ([`os_path`] refuses anything else),
/// which makes the folded string exact.
#[cfg(not(unix))]
fn git_path(rel_path: &Path) -> std::ffi::OsString {
    std::ffi::OsString::from(crate::path_guard::forward_string(rel_path))
}

/// What a git ref holds for one project — the states a baseline can be
/// in before any document is looked up. A ref that names a commit carries
/// the commit it named, so every later question is asked of that commit
/// rather than of a name that may have moved since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefState {
    /// No ref in the repository names a commit, so no baseline could
    /// name a snapshot either — an ordinary state for a project set up
    /// before its first commit, and not the operator's mistake. An object
    /// no ref reaches is deliberately not counted: a baseline names refs,
    /// so a commit that has lost its last ref is as unnameable as one that
    /// never existed, and counting it would make the verdict depend on
    /// reflog expiry.
    Unborn,
    /// The ref names no commit in a repository that has some: a typo, or
    /// a ref that was never fetched. Nothing can be read from it.
    Unresolvable,
    /// The ref is a commit, but the project's own directory is not a
    /// directory in it — absent, or recorded there as a file or a
    /// submodule. There is no snapshot to compare against.
    WithoutProject(String),
    /// The ref is a commit whose tree carries the project's directory, so
    /// a per-document lookup that finds nothing means that document is
    /// new.
    CarriesProject(String),
}

/// Why the ref `git_ref` is [`RefState::Unresolvable`], and what to do. Git's
/// null id is no ref a fetch could bring: a push event gives it for the commit
/// before the push where the push created the branch or tag.
pub fn unresolvable(git_ref: &str) -> &'static str {
    let null_id = matches!(git_ref.len(), 40 | 64) && git_ref.bytes().all(|b| b == b'0');
    if null_id {
        "a push that creates a branch gives this for the commit before it, and there is none; \
         name the commit the branch forked from, which `git merge-base origin/main HEAD` prints \
         where it forked from main"
    } else {
        "git resolves no such ref; fetch it (`fetch-depth: 0` in CI, or `git fetch origin <id>` \
         for a commit a force push replaced), or correct its name"
    }
}

/// The repository a project is tracked in, together with where the
/// project sits inside it.
///
/// Resolved from the project root ([`discover`]) by the commands and
/// rule passes that measure git, and then the binding is explicit: every
/// invocation names the git directory and the work tree, so nothing
/// about the environment or the state of the filesystem between two
/// invocations can move the target. The `prefix` is the project's own
/// path inside the work tree — empty when the project *is* the
/// repository's top level, `docs-site/` when it is a subdirectory of a
/// larger repository. Both are ordinary: a `nodex.toml` in a monorepo
/// subdirectory is as valid as one at the root, and the two must measure
/// the same way.
///
/// Git-facing paths go through [`tracked_path`](Self::tracked_path) and
/// a materialised checkout through [`locate`](Self::locate). The
/// caller's own `root` stays the filesystem authority — writes are
/// contained against it by `path_guard`, never against the work tree
/// discovered here.
///
/// [`discover`]: Self::discover
#[derive(Debug, Clone)]
pub struct Repository {
    git_dir: PathBuf,
    work_tree: PathBuf,
    prefix: PathBuf,
    cleared: &'static [String],
}

impl Repository {
    /// Resolve the repository containing `root`, or `Ok(None)` when
    /// `root` is not inside a git work tree (including a bare
    /// repository, which has none). `Err` when git cannot be invoked, when it
    /// refuses the repository that is there, or when what it reports does not
    /// describe `root` — so callers can
    /// distinguish "this project has no git history to measure" from
    /// "this environment cannot answer for it", and a binding that exists
    /// is a binding that was checked.
    ///
    /// Three questions, three invocations, because git reports paths
    /// unquoted and offers no NUL-delimited mode: only a single-answer
    /// invocation can be read back exactly, since a path component may
    /// itself contain a newline. Consistency
    /// across the three is then established rather than assumed: the git
    /// directory and work tree must exist, and the work tree's own
    /// `prefix` must lead back to `root`. A layout that shifts under a
    /// concurrent `git init` mid-resolution therefore fails loudly
    /// instead of binding to a repository that is not the project's.
    pub fn discover(root: &Path) -> io::Result<Option<Self>> {
        let holds_one = |dir: &&Path| {
            let entry = dir.join(".git");
            entry.is_file() || entry.join("HEAD").is_file()
        };
        let real = root.canonicalize()?;
        let holder = || real.ancestors().find(holds_one);
        let cleared = match overriding_variables() {
            Ok(cleared) => cleared,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return match holder() {
                    Some(dir) => Err(io::Error::new(
                        error.kind(),
                        format!(
                            "{} holds a repository and git is not installed",
                            dir.display()
                        ),
                    )),
                    None => Ok(None),
                };
            }
            Err(error) => return Err(error),
        };
        let Some(git_dir) = answer(cleared, root, "--absolute-git-dir")? else {
            return match holder() {
                Some(dir) => refused(cleared, root, dir),
                None => Ok(None),
            };
        };
        let Some(work_tree) = answer(cleared, root, "--show-toplevel")? else {
            return Ok(None);
        };
        let Some(prefix) = answer(cleared, root, "--show-prefix")? else {
            return Ok(None);
        };
        let repository = Self {
            git_dir,
            work_tree,
            // Empty at the top level of the work tree, `docs-site/` below
            // it. Reassembled from its components so the trailing
            // separator git includes is gone without the names' own bytes
            // being touched, leaving `tracked_path` the only place a
            // separator is introduced.
            prefix: prefix.components().collect(),
            cleared,
        };
        repository.verify(root)?;
        Ok(Some(repository))
    }

    /// Establish that this binding describes the project at `root`.
    ///
    /// The paths git reported must exist, and the work tree plus the
    /// project's prefix must be the same directory as `root` — compared
    /// through the filesystem, so a symlinked or differently-cased route
    /// to the same directory agrees while a genuinely different one does
    /// not. Every downstream measurement is written against this binding,
    /// so a binding that cannot be shown to describe the project is an
    /// error here rather than a wrong answer later.
    fn verify(&self, root: &Path) -> io::Result<()> {
        let mismatch = |detail: String| {
            io::Error::other(format!(
                "git reported a repository that does not describe {}: {detail}",
                root.display()
            ))
        };
        if !self.git_dir.exists() {
            return Err(mismatch(format!(
                "git directory {} does not exist",
                self.git_dir.display()
            )));
        }
        let located = self.locate(&self.work_tree);
        let (Ok(located), Ok(root)) = (located.canonicalize(), root.canonicalize()) else {
            return Err(mismatch(format!(
                "{} could not be resolved on disk",
                located.display()
            )));
        };
        if located != root {
            return Err(mismatch(format!(
                "work tree plus prefix is {}",
                located.display()
            )));
        }
        Ok(())
    }

    /// A `git` invocation bound to this repository: the git directory
    /// and work tree are named outright, so neither discovery nor the
    /// environment participates. Paths passed to it are work-tree
    /// relative — [`tracked_path`](Self::tracked_path) writes them.
    ///
    /// Reads go through plumbing. Porcelain that refreshes the index
    /// (`status`, `diff`) takes the operator's index lock, which a `git commit`
    /// running beside this process needs.
    pub fn command(&self) -> Command {
        let mut git = scoped(self.cleared, &self.work_tree);
        git.arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.work_tree);
        git
    }

    /// A `git` invocation reading this repository's objects and
    /// configuration into a work tree and index of its own: a directory the
    /// repository's trees are checked out into without it being one of the
    /// repository's work trees, so no hook runs and nothing registers it.
    ///
    /// The operator's configuration applies, so content is converted as their
    /// own work tree converts it (line endings, filters, symlinks). What is
    /// pinned off is every setting that makes git reach past this directory
    /// and its index: sparse-checkout patterns leave the paths they exclude
    /// unwritten; a filesystem monitor starts a daemon watching the directory;
    /// a split index keeps its shared half in the git directory, where git
    /// expires it and the operator's own shared index against each other; and
    /// submodule recursion moves the operator's initialised submodules to the
    /// commits the tree records, from here.
    pub fn checkout_command(&self, work_tree: &Path, index: &Path) -> Command {
        let mut git = scoped(self.cleared, work_tree);
        git.args([
            "-c",
            "core.sparseCheckout=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.splitIndex=false",
            "-c",
            "submodule.recurse=false",
        ])
        .arg("--git-dir")
        .arg(&self.git_dir)
        .arg("--work-tree")
        .arg(work_tree)
        .env("GIT_INDEX_FILE", index);
        git
    }

    /// The files of the index at `index` whose attributes let git write them
    /// into `work_tree` as more than their blob: a `filter`, `ident` or
    /// `working-tree-encoding` makes the bytes a function of the
    /// configuration, and of whatever a filter reads, at the time they are
    /// written. Asked of `git
    /// check-attr`, which resolves every attribute source git checks out
    /// with. Line-ending conversion is left out: every reader of a document
    /// normalises line endings before it reads anything
    /// (`parser::frontmatter::canonicalize`).
    pub fn converted_files(&self, work_tree: &Path, index: &Path) -> io::Result<Vec<PathBuf>> {
        let listed = self
            .checkout_command(work_tree, index)
            .args(["ls-files", "--stage", "-z"])
            .output()?;
        if !listed.status.success() {
            return Err(io::Error::other(format!(
                "git could not list the index: {}",
                String::from_utf8_lossy(&listed.stderr).trim()
            )));
        }
        // `<mode> <object> <stage>\t<path>`; a regular file's mode is the only
        // one opening `100`, and git converts nothing else.
        let mut files = Vec::new();
        for entry in listed.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let (meta, path) = entry
                .split_once(|b| *b == b'\t')
                .ok_or_else(|| io::Error::other("git listed an index entry with no path"))?;
            if meta.starts_with(b"100") {
                files.extend_from_slice(path);
                files.push(0);
            }
        }
        let mut check = self
            .checkout_command(work_tree, index)
            .args(["check-attr", "--cached", "--all", "-z", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let mut stdin = check.stdin.take().expect("stdin is piped");
        let (fed, output) = std::thread::scope(|scope| {
            let feeding = scope.spawn(move || io::Write::write_all(&mut stdin, &files));
            let output = check.wait_with_output();
            (feeding.join(), output)
        });
        let output = output?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not read the attributes: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        fed.map_err(|_| io::Error::other("writing the paths to git panicked"))??;
        // `<path>\0<attribute>\0<value>\0`, for the attributes a path carries.
        let fields: Vec<&[u8]> = output.stdout.split(|b| *b == 0).collect();
        let mut converted = Vec::new();
        for &[path, attribute, value] in fields.as_chunks::<3>().0 {
            let converts = matches!(attribute, b"filter" | b"ident" | b"working-tree-encoding")
                && value != b"unset";
            if converts && converted.last() != Some(&path) {
                converted.push(path);
            }
        }
        converted
            .into_iter()
            .map(|path| os_path(path.to_vec()))
            .collect()
    }

    /// The git directory every work tree of this repository shares: the
    /// repository's own for its main work tree, the one a linked work tree's
    /// points back to otherwise. What nodex keeps for the repository as a
    /// whole lives under it, so the work trees share it and none of them
    /// lists it as untracked.
    pub fn common_dir(&self) -> io::Result<PathBuf> {
        let output = self
            .command()
            .args(["rev-parse", "--git-common-dir"])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git rev-parse --git-common-dir failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        // Relative answers are relative to the invocation's directory,
        // which `command` sets to the work tree.
        Ok(self.work_tree.join(answered_path(output.stdout)?))
    }

    /// A project-relative path as git tracks it: the project's prefix
    /// followed by `rel_path`, forward-slashed. The one translation from
    /// "where the project keeps this file" to "what this repository
    /// calls it", so a pathspec and a `<ref>:<path>` lookup can never
    /// disagree about which file is meant.
    ///
    /// The two halves are spelled differently on purpose. The prefix is
    /// the repository's own location, which only the operating system
    /// names, so it is carried byte-exact; `rel_path` comes from the
    /// graph, whose paths round-trip through JSON and are therefore text
    /// by construction, so its separators are normalised as everywhere
    /// else in the project.
    pub fn tracked_path(&self, rel_path: &Path) -> std::ffi::OsString {
        let mut tracked = self.prefix.clone().into_os_string();
        if !tracked.is_empty() {
            tracked.push("/");
        }
        tracked.push(git_path(rel_path));
        tracked
    }

    /// The project's own path inside the repository — empty when the
    /// project is the repository's top level. Diagnostics name it when a
    /// ref does not carry the project at all.
    pub fn prefix(&self) -> &Path {
        &self.prefix
    }

    /// Where the project sits inside `tree_root` — a checkout of this
    /// repository at some ref, or the live work tree. `tree_root` itself
    /// for a project at the repository's top level, the project's own
    /// subdirectory otherwise. A baseline build reads from here, so a
    /// subdirectory project is graphed as itself and not as the
    /// repository around it.
    pub fn locate(&self, tree_root: &Path) -> PathBuf {
        if self.prefix.as_os_str().is_empty() {
            tree_root.to_path_buf()
        } else {
            tree_root.join(&self.prefix)
        }
    }

    /// What a ref offers this project, established once so that a
    /// per-document answer can be trusted afterwards.
    ///
    /// Without it, "no bytes for this document at the baseline" covers
    /// two unrelated facts — the document is new, or the baseline holds
    /// nothing for this project at all — and a lock reading the second as
    /// the first permits every write it exists to refuse.
    pub fn ref_state(&self, git_ref: &str) -> io::Result<RefState> {
        let Some(commit) = self.resolve(&format!("{git_ref}^{{commit}}"))? else {
            // A repository that has recorded nothing is a different fact
            // from one pointed at a ref it does not know, and only the
            // first is an ordinary state to go inert on. `HEAD` cannot
            // discriminate them: it also names nothing when it is a
            // dangling symref over real history, which would report a
            // repository with commits as having none and downgrade a
            // refusal to an advisory.
            return Ok(if self.records_a_commit()? {
                RefState::Unresolvable
            } else {
                RefState::Unborn
            });
        };
        Ok(if self.carries_project(&commit)? {
            RefState::CarriesProject(commit)
        } else {
            RefState::WithoutProject(commit)
        })
    }

    /// Whether `treeish` — a commit or a tree git has resolved — records the
    /// project's directory as a directory. A project at the repository's top
    /// level is the tree itself, which every commit and tree records, so
    /// only a project with a prefix has a question to ask.
    ///
    /// A `rev-parse` of the path resolves just as happily for a file or a
    /// submodule gitlink recorded at that name, and binding to one would
    /// leave every document lookup empty — a baseline that reads as "nothing
    /// is frozen" for the whole project. Git's own type answer is the
    /// question that discriminates; the peel syntax cannot, because
    /// `<ref>:<path>^{tree}` reads the suffix as part of the path.
    ///
    /// A symlink recorded at the prefix answers `blob`, so a tree that
    /// reaches the project only through one reads as carrying nothing. That
    /// is the deliberate direction: following it would mean resolving a link
    /// inside a tree, whose target may be another link or outside the
    /// repository entirely, to decide what a lock compares against.
    /// Under-enforcing while saying so beats binding to a location git was
    /// not asked about.
    pub fn carries_project(&self, treeish: &str) -> io::Result<bool> {
        if self.prefix.as_os_str().is_empty() {
            return Ok(true);
        }
        let object = format!(
            "{treeish}:{}",
            crate::path_guard::forward_string(&self.prefix)
        );
        let output = self.command().args(["cat-file", "-t", &object]).output()?;
        Ok(output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "tree")
    }

    /// The index git reads: the file `named` names, against the work tree's
    /// top level when it is relative, as git reads `GIT_INDEX_FILE` from
    /// whatever directory it was started in — and the work tree's own index
    /// when nothing names one.
    pub fn index_file(&self, named: Option<&Path>) -> io::Result<PathBuf> {
        match named {
            Some(named) => Ok(self.work_tree.join(named)),
            None => self.repository_file("index"),
        }
    }

    /// The commits `heads` reach and `since` does not, and the boundary they
    /// were made on. With [`heads`](Self::heads) that is every commit the
    /// next commit will make reachable — `since..HEAD`, and while a merge is
    /// under way the side branch's commits too, which no commit reaches yet.
    ///
    /// Every commit, not only those touching the project's prefix: a range
    /// is walked to judge each commit against its parents, and a commit that
    /// changed nothing under the prefix is still the parent of one that did.
    ///
    /// `Err` when git cannot list the range, or when a commit in it records
    /// parents this repository does not hold — a shallow clone cut the
    /// history there, and a commit read with no parents would present every
    /// record it carries as new.
    pub fn range(&self, since: &str, heads: &[String]) -> io::Result<Range> {
        if heads.is_empty() {
            return Ok(Range::default());
        }
        let output = self
            .command()
            .args([
                "rev-list",
                "--boundary",
                "--topo-order",
                "--reverse",
                "--format=%m %H %T %P",
            ])
            .arg(format!("^{since}"))
            .args(heads)
            .arg("--")
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not list the commits since {since}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let mut range = Range::default();
        // `rev-list` heads every formatted line with one naming the commit.
        for line in String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.starts_with("commit "))
        {
            let mut fields = line.split_whitespace();
            let (Some(mark), Some(id), Some(tree)) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(io::Error::other(format!(
                    "git listed the commits since {since} in a shape it was not asked for: {line:?}"
                )));
            };
            let commit = Commit {
                id: id.to_string(),
                tree: tree.to_string(),
                parents: fields.map(str::to_string).collect(),
            };
            match mark {
                "-" => range.boundary.push(commit),
                _ => {
                    if commit.parents.is_empty() && !self.recorded_parents(&commit.id)?.is_empty() {
                        return Err(io::Error::other(format!(
                            "commit {} records parents this clone does not hold, so the step it \
                             takes cannot be judged; fetch the history since {since} (a shallow \
                             clone cuts it)",
                            commit.id
                        )));
                    }
                    range.added.push(commit);
                }
            }
        }
        Ok(range)
    }

    /// The commits the next commit will record as its parents: `HEAD`, then
    /// every `MERGE_HEAD` while a merge is under way. None at all on an
    /// unborn branch — a repository with no commits, or a fresh orphan
    /// branch — because the next commit there is a root.
    pub fn heads(&self) -> io::Result<Vec<String>> {
        let head = self.head()?;
        let merging = match std::fs::read_to_string(self.git_dir.join("MERGE_HEAD")) {
            Ok(text) => text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(head.into_iter().chain(merging).collect())
    }

    /// The commits the lines behind `commits` last shared — what a three-way
    /// merge reads a value's "before" from. Every one of them: lines that
    /// have merged each other before share several, none of which stands
    /// above the rest, and taking one would decide by whichever git listed
    /// first what the others say about the same record. [`Before::Commits`]
    /// empty where they share none, which is what
    /// `--allow-unrelated-histories` merges.
    ///
    /// [`Before::Cut`] in a shallow clone, because git answers a base beyond
    /// the cut exactly as it answers lines that never met — exit 1, nothing
    /// on either stream. The two are not the same state: one is a fact about
    /// the project and the other is a fetch away from being answerable, and a
    /// clone this shallow cannot say which it is holding, so it says that.
    pub fn merge_base(&self, commits: &[String]) -> io::Result<Before> {
        self.best_common(&["--octopus", "--all"], commits)
    }

    fn best_common(&self, sought: &[&str], commits: &[String]) -> io::Result<Before> {
        let output = self
            .command()
            .arg("merge-base")
            .args(sought)
            .args(commits)
            .output()?;
        if !output.status.success() {
            if output.status.code() != Some(1) {
                return Err(io::Error::other(format!(
                    "git merge-base failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            return match self.is_shallow()? {
                true => Ok(Before::Cut),
                false => Ok(Before::Commits(Vec::new())),
            };
        }
        Ok(Before::Commits(
            String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .map(str::to_string)
                .collect(),
        ))
    }

    /// The one best common ancestor of `commits`, where the history the clone
    /// holds establishes one, or which of the other [`MergeBase`] answers it
    /// gives instead.
    ///
    /// In a shallow clone a single base git names is trusted only once the
    /// commits from it to `commits` are all held: a cut can hide the newer
    /// base and leave an older one standing alone ([`Self::range`] refuses
    /// a range that runs into the cut). A base that is one of `commits`
    /// needs no such proof: a cut removes parents and never adds one, so
    /// the ancestry the clone shows holds in the full history too.
    pub fn unique_merge_base(&self, commits: &[String]) -> io::Result<MergeBase> {
        self.unique_base(self.merge_base(commits)?, commits)
    }

    /// The one commit at which a commit made on `heads` parted from `commit`,
    /// as [`Self::unique_merge_base`] answers: what any head shares with it
    /// counts, since the commit made on them holds all of them.
    pub fn parting_point(&self, commit: &str, heads: &[String]) -> io::Result<MergeBase> {
        let commits: Vec<String> = std::iter::once(commit.to_string())
            .chain(heads.iter().cloned())
            .collect();
        self.unique_base(self.best_common(&["--all"], &commits)?, &commits)
    }

    fn unique_base(&self, shared: Before, commits: &[String]) -> io::Result<MergeBase> {
        let base = match shared {
            Before::Commits(mut bases) if bases.len() == 1 => bases.remove(0),
            Before::Commits(bases) if bases.is_empty() => return Ok(MergeBase::Unrelated),
            Before::Commits(bases) => return Ok(MergeBase::Several(bases)),
            Before::Cut => return Ok(MergeBase::Cut),
        };
        if !commits.contains(&base) && self.is_shallow()? {
            self.range(&base, commits)?;
        }
        Ok(MergeBase::Unique(base))
    }

    /// What git ignores under the project.
    pub fn ignored(&self) -> io::Result<Ignored> {
        Ignored::under(&self.locate(&self.work_tree))
    }

    /// The commits holding `path` as it was before the change that left it as
    /// `commit` holds it: the parents of the last commit to change it, with
    /// each parent line rewound to where the path last changed there. Empty
    /// when that change created it.
    ///
    /// Every line of a merge is one of those, which is what `--full-history`
    /// buys: two lines that broke the same document leave the same bytes
    /// there, and git's default reading calls that no change at all and
    /// follows the first of them. What the lines held before they broke it
    /// differs even where the break does not, so the one git kept would
    /// decide the record by the order a merge recorded its parents in.
    ///
    /// [`Before::Cut`] in a shallow clone when no earlier change is listed:
    /// the path may have been changed beyond the cut, so what it held is
    /// unknown rather than nothing — reading "created here" there would forget
    /// the record it held.
    pub fn before_change(&self, commit: &str, path: &Path) -> io::Result<Before> {
        let output = self
            .command()
            .args([
                "rev-list",
                "--full-history",
                "--parents",
                "--max-count=1",
                commit,
                "--",
            ])
            .arg(self.tracked_path(path))
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not find the change that left {} as {commit} holds it: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let listed = String::from_utf8_lossy(&output.stdout);
        let mut fields = listed.split_whitespace();
        let Some(_changed) = fields.next() else {
            return Ok(Before::Commits(Vec::new()));
        };
        let parents: Vec<String> = fields.map(str::to_string).collect();
        if parents.is_empty() && self.is_shallow()? {
            return Ok(Before::Cut);
        }
        Ok(Before::Commits(parents))
    }

    /// The commit `HEAD` names, or `None` on an unborn branch — a
    /// repository with no commits, or a fresh orphan branch.
    pub fn head(&self) -> io::Result<Option<String>> {
        self.resolve("HEAD^{commit}")
    }

    /// Whether `descendant` reaches `ancestor`; a commit reaches itself.
    /// `Err` when git cannot answer — a commit this repository no longer
    /// holds among them — which a caller must not read as "unrelated".
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> io::Result<bool> {
        let output = self
            .command()
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(format!(
                "git could not say whether {descendant} reaches {ancestor}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }

    /// Whether git can change what a commit reaches without changing the
    /// commit. A shallow clone moves its cut on the next fetch, and a graft
    /// file or a replace ref substitutes parents in place; wherever any of
    /// them is present, a reading keyed by the commit it was taken at is no
    /// longer a function of that commit.
    pub fn reshapes_history(&self) -> io::Result<bool> {
        if self.is_shallow()? || self.repository_file("info/grafts")?.exists() {
            return Ok(true);
        }
        let output = self
            .command()
            .args([
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "refs/replace/",
            ])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not list the replace refs: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(!output.stdout.is_empty())
    }

    /// Where git keeps `name` for this repository. Asked of git rather than
    /// joined onto the git directory, because a linked worktree keeps some
    /// files in its own directory and others in the common one.
    fn repository_file(&self, name: &str) -> io::Result<PathBuf> {
        let output = self
            .command()
            .args(["rev-parse", "--git-path", name])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not say where it keeps {name}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        // A relative answer is relative to where the invocation ran.
        Ok(self.work_tree.join(answered_path(output.stdout)?))
    }

    /// Whether this clone holds only part of its history.
    fn is_shallow(&self) -> io::Result<bool> {
        let output = self
            .command()
            .args(["rev-parse", "--is-shallow-repository"])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not say whether the clone is shallow: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim() == "true")
    }

    /// The root tree `commit` records.
    pub fn tree(&self, commit: &str) -> io::Result<String> {
        let object = format!("{commit}^{{tree}}");
        self.resolve(&object)?
            .ok_or_else(|| io::Error::other(format!("git resolves no object for {object}")))
    }

    /// The object id git resolves `object` to, or `None` where it resolves
    /// none: one question answers both whether and what.
    fn resolve(&self, object: &str) -> io::Result<Option<String>> {
        let output = self
            .command()
            .args(["rev-parse", "--verify", "--quiet", object])
            .output()?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    }

    /// The parents the object `commit` names records — asked of the object
    /// itself, because a shallow clone reports a commit whose parents it cut as
    /// having none.
    pub fn recorded_parents(&self, commit: &str) -> io::Result<Vec<String>> {
        let output = self
            .command()
            .args(["cat-file", "commit", commit])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not read commit {commit}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(output
            .stdout
            .split(|byte| *byte == b'\n')
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix(b"parent "))
            .map(|parent| String::from_utf8_lossy(parent).trim().to_string())
            .collect())
    }

    /// Whether any ref in this repository names a commit — the question
    /// "has anything been recorded here yet", asked of the refs rather
    /// than of `HEAD`, which speaks only for itself.
    fn records_a_commit(&self) -> io::Result<bool> {
        let output = self
            .command()
            .args(["rev-list", "--all", "--max-count=1"])
            .output()?;
        Ok(output.status.success() && !output.stdout.is_empty())
    }

    /// Every regular file under `roots` a commit `revisions` reaches added
    /// or removed, newest commit first. `roots` are project paths; an empty
    /// one is the whole project.
    ///
    /// Side branches are read too (`--full-history`): a file added and
    /// removed on a branch its merge brought in was in the project for as
    /// long as that branch was. A merge reports what it holds and no parent
    /// does, or every parent does and it drops (`-c`).
    pub fn file_events(&self, revisions: &str, roots: &[String]) -> io::Result<Vec<FileEvent>> {
        let walked = self
            .command()
            .args([
                "log",
                "--full-history",
                "-c",
                "--no-renames",
                "--no-abbrev",
                "--raw",
                "-z",
                "--diff-filter=ADT",
                "--format=%x00%x00%H%x00%ct%x00%s",
                revisions,
                "--",
            ])
            .args(self.pathspecs(roots))
            .output()?;
        if !walked.status.success() {
            return Err(io::Error::other(format!(
                "git could not walk {revisions}: {}",
                String::from_utf8_lossy(&walked.stderr).trim()
            )));
        }
        let mut events = Vec::new();
        for change in raw_changes(&walked.stdout)? {
            let (kind, blob) = match (change.old.into_iter().flatten().next(), change.new) {
                (Some(old), None) => (FileEventKind::Removed, old),
                (None, Some(new)) => (FileEventKind::Added, new),
                _ => continue,
            };
            if let Some(path) = project_relative(&os_path(change.path)?, &self.prefix) {
                events.push(FileEvent {
                    path: PathBuf::from(path),
                    kind,
                    blob,
                    commit: change.commit,
                });
            }
        }
        Ok(events)
    }

    /// Every revision of the regular file at `path` that `HEAD` reaches, the
    /// last first: each commit that changed it, a merge once for each parent
    /// it differs from, with what it held before and after.
    pub fn revisions_of(&self, path: &Path) -> io::Result<Vec<PathRevision>> {
        let walked = self
            .command()
            .args([
                "log",
                "--topo-order",
                "--full-history",
                "-m",
                "--no-renames",
                "--no-abbrev",
                "--raw",
                "-z",
                "--format=%x00%x00%H%x00%ct%x00%s",
                "HEAD",
                "--",
            ])
            .arg(self.tracked_path(path))
            .output()?;
        if !walked.status.success() {
            return Err(io::Error::other(format!(
                "git could not walk the revisions of {}: {}",
                path.display(),
                String::from_utf8_lossy(&walked.stderr).trim()
            )));
        }
        Ok(raw_changes(&walked.stdout)?
            .into_iter()
            .map(|change| PathRevision {
                commit: change.commit,
                old: change.old.into_iter().flatten().next(),
                new: change.new,
            })
            .collect())
    }

    /// The regular files under `roots` that `revision`'s tree holds, each
    /// with its blob.
    pub fn held_files(
        &self,
        revision: &str,
        roots: &[String],
    ) -> io::Result<Vec<(PathBuf, String)>> {
        let listed = self
            .command()
            .args(["ls-tree", "-r", "-z", "--full-tree", revision, "--"])
            .args(self.pathspecs(roots))
            .output()?;
        if !listed.status.success() {
            return Err(io::Error::other(format!(
                "git could not list {revision}: {}",
                String::from_utf8_lossy(&listed.stderr).trim()
            )));
        }
        // `<mode> <type> <object>\t<path>`
        let mut held = Vec::new();
        for entry in listed
            .stdout
            .split(|byte| *byte == 0)
            .filter(|e| !e.is_empty())
        {
            let (meta, path) = entry
                .split_once(|byte| *byte == b'\t')
                .ok_or_else(|| io::Error::other("git listed a tree entry with no path"))?;
            let meta: Vec<&[u8]> = meta.split(|byte| *byte == b' ').collect();
            let [mode, _, blob] = meta.as_slice() else {
                return Err(io::Error::other(
                    "git listed a tree entry of an unexpected shape",
                ));
            };
            if !mode.starts_with(b"100") {
                continue;
            }
            if let Some(path) = project_relative(&os_path(path.to_vec())?, &self.prefix) {
                held.push((
                    PathBuf::from(path),
                    String::from_utf8_lossy(blob).into_owned(),
                ));
            }
        }
        Ok(held)
    }

    /// The regular files under `roots` that `revision` holds and the work
    /// tree no longer does, its index included: a removal staged or not yet
    /// staged. A file git is told not to check out (sparse, skip-worktree) is
    /// not one. Asked of plumbing, which never writes the operator's index:
    /// `git diff` refreshes it, taking the lock a `git commit` running beside
    /// this read needs.
    pub fn removed_since(&self, revision: &str, roots: &[String]) -> io::Result<Vec<PathBuf>> {
        let diffed = self
            .command()
            .args([
                "diff-index",
                "--no-renames",
                "--name-only",
                "-z",
                "--diff-filter=D",
                revision,
                "--",
            ])
            .args(self.pathspecs(roots))
            .output()?;
        if !diffed.status.success() {
            return Err(io::Error::other(format!(
                "git could not compare {revision} with the work tree: {}",
                String::from_utf8_lossy(&diffed.stderr).trim()
            )));
        }
        let mut removed = Vec::new();
        for path in diffed.stdout.split(|byte| *byte == 0) {
            if path.is_empty() {
                continue;
            }
            if let Some(path) = project_relative(&os_path(path.to_vec())?, &self.prefix) {
                removed.push(PathBuf::from(path));
            }
        }
        Ok(removed)
    }

    /// Pathspecs limiting a walk to `roots`, or to the project where a root
    /// is empty.
    fn pathspecs(&self, roots: &[String]) -> Vec<OsString> {
        if roots.is_empty() || roots.iter().any(String::is_empty) {
            (!self.prefix.as_os_str().is_empty())
                .then(|| self.prefix.clone().into_os_string())
                .into_iter()
                .collect()
        } else {
            roots
                .iter()
                .map(|root| self.tracked_path(Path::new(root)))
                .collect()
        }
    }

    /// The content of each blob `ids` names, in order.
    pub fn blobs(&self, ids: &[String]) -> io::Result<Vec<Vec<u8>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut batch = self
            .command()
            .args(["cat-file", "--batch"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let mut stdin = batch.stdin.take().expect("stdin is piped");
        let requests: Vec<u8> = ids
            .iter()
            .flat_map(|id| format!("{id}\n").into_bytes())
            .collect();
        let (fed, output) = std::thread::scope(|scope| {
            let feeding = scope.spawn(move || io::Write::write_all(&mut stdin, &requests));
            let output = batch.wait_with_output();
            (feeding.join(), output)
        });
        let output = output?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not read blobs: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        fed.map_err(|_| io::Error::other("writing the blob ids to git panicked"))??;
        // `<id> blob <size>\n<content>\n` per request; `<id> missing\n` for none.
        let mut contents = Vec::with_capacity(ids.len());
        let mut rest = output.stdout.as_slice();
        for id in ids {
            let (header, answer) = rest
                .split_once(|byte| *byte == b'\n')
                .ok_or_else(|| io::Error::other(format!("git answered nothing for blob {id}")))?;
            let header = String::from_utf8_lossy(header).into_owned();
            let size: usize = match header.split(' ').collect::<Vec<_>>().as_slice() {
                [_, "blob", size] => size
                    .parse()
                    .map_err(|_| io::Error::other(format!("git reported {header:?}")))?,
                _ => {
                    return Err(io::Error::other(format!(
                        "git reported {header:?} for {id}"
                    )));
                }
            };
            let body = answer
                .get(..size)
                .ok_or_else(|| io::Error::other(format!("git cut blob {id} short")))?;
            contents.push(body.to_vec());
            rest = answer.get(size + 1..).unwrap_or_default();
        }
        Ok(contents)
    }
}

/// A commit, as history names it to a reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CommitStamp {
    pub id: String,
    /// Commit time, as git records it.
    #[schemars(with = "crate::calendar::TimestampSchema")]
    pub committed: jiff::Timestamp,
    /// The first line of its message.
    pub subject: String,
}

/// Whether a commit added or removed a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileEventKind {
    Added,
    Removed,
}

/// A regular file one commit added or removed.
#[derive(Debug, Clone)]
pub struct FileEvent {
    /// Project path.
    pub path: PathBuf,
    pub kind: FileEventKind,
    /// The blob on the side that holds the file: the new one for an
    /// addition, the old one for a removal.
    pub blob: String,
    pub commit: CommitStamp,
}

/// What one commit made of the regular file at a path, by blob; `None` where
/// it holds none there.
#[derive(Debug, Clone)]
pub struct PathRevision {
    pub commit: CommitStamp,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// One path in a commit's diff, with the blob of the regular file each parent
/// compared and the commit hold there. A type change ends or begins a regular
/// file as a removal or an addition does, so a file turned into a symlink is
/// removed there.
struct RawChange {
    /// The repository path as git spells it.
    path: Vec<u8>,
    commit: CommitStamp,
    old: Vec<Option<String>>,
    new: Option<String>,
}

/// The stream of a `log --raw -z --format=%x00%x00%H%x00%ct%x00%s` walk.
fn raw_changes(stream: &[u8]) -> io::Result<Vec<RawChange>> {
    let malformed = |detail: &str| io::Error::other(format!("git reported {detail}"));
    let fields: Vec<&[u8]> = stream.split(|byte| *byte == 0).collect();
    let mut changes = Vec::new();
    let mut at = 0usize;
    while at < fields.len() {
        let opening = fields[at..].iter().take_while(|f| f.is_empty()).count();
        at += opening;
        if at == fields.len() {
            break;
        }
        if opening < 2 || at + 2 >= fields.len() {
            return Err(malformed("a commit record that does not open as asked"));
        }
        let committed = std::str::from_utf8(fields[at + 1])
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
            .ok_or_else(|| malformed("an unreadable commit time"))?;
        let commit = CommitStamp {
            id: String::from_utf8_lossy(fields[at]).into_owned(),
            committed,
            subject: String::from_utf8_lossy(fields[at + 2]).into_owned(),
        };
        at += 3;
        // A merge's own diff is set off by an empty field, any other by the
        // newline its first entry opens with.
        if fields.get(at).is_some_and(|field| field.is_empty())
            && fields
                .get(at + 1)
                .is_some_and(|field| field.starts_with(b"::"))
        {
            at += 1;
        }
        // A `:` for each parent compared, then a mode and a blob for each and
        // for the commit, `<modes> <blobs> <status>`, then the path.
        while let Some(entry) = fields
            .get(at)
            .map(|field| field.trim_prefix(b"\n"))
            .filter(|field| field.starts_with(b":"))
        {
            let path = fields
                .get(at + 1)
                .ok_or_else(|| malformed("a diff entry with no path"))?;
            let parents = entry.iter().take_while(|byte| **byte == b':').count();
            let parts: Vec<&[u8]> = entry[parents..].split(|byte| *byte == b' ').collect();
            if parts.len() != 2 * (parents + 1) + 1 {
                return Err(malformed("a diff entry of an unexpected shape"));
            }
            let (modes, blobs) = parts.split_at(parents + 1);
            let mut sides: Vec<Option<String>> = modes
                .iter()
                .zip(blobs)
                .map(|(mode, blob)| {
                    mode.starts_with(b"100")
                        .then(|| String::from_utf8_lossy(blob).into_owned())
                })
                .collect();
            let new = sides.pop().expect("a side for the commit itself");
            changes.push(RawChange {
                path: path.to_vec(),
                commit: commit.clone(),
                old: sides,
                new,
            });
            at += 2;
        }
    }
    Ok(changes)
}

/// A commit as a walk over history reads it.
#[derive(Debug, Clone)]
pub struct Commit {
    pub id: String,
    /// The root tree it records. Two commits recording one tree hold the same
    /// content, whatever else differs between them.
    pub tree: String,
    pub parents: Vec<String>,
}

/// What lies behind a point in history, as far as the clone can answer: what
/// a commit held at a path it could not parse ([`Repository::before_change`]),
/// and where the lines behind a merge last agreed ([`Repository::merge_base`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before {
    /// The commits to read the path from — empty where the change that left
    /// it there created it, so there was nothing before it.
    Commits(Vec<String>),
    /// The clone is shallow and what is being asked about lies at its graft
    /// boundary, so the answer may be beyond the cut and is unknown rather
    /// than nothing.
    Cut,
}

/// What [`Repository::unique_merge_base`] finds behind a set of commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeBase {
    /// Their one best common ancestor.
    Unique(String),
    /// Several best common ancestors, none of which stands above the rest:
    /// lines that each took commits of the other along different paths (a
    /// criss-cross merge). The snapshots they hold may disagree about the
    /// same record.
    Several(Vec<String>),
    /// No common ancestor: lines that never met.
    Unrelated,
    /// The clone is shallow and the common ancestor lies beyond its cut, so
    /// whether one exists is unknown rather than no.
    Cut,
}

/// The commits a revision range adds, and the ones they were made on.
#[derive(Debug, Clone, Default)]
pub struct Range {
    /// Every commit `HEAD` reaches and the range's base does not, parents
    /// before children.
    pub added: Vec<Commit>,
    /// The parents of those commits that are not among them.
    pub boundary: Vec<Commit>,
}

/// Every commit a revision range records for the project's paths,
/// indexed by what each one changed.
///
/// The question behind it is per document — "how many commits landed on
/// this path since it was reviewed" — but one revision walk holds every
/// answer, and putting the question to git per document spends a process
/// on each: the cost of a pass then tracks the size of the repository it
/// reads rather than of the corpus. The walk is bounded by the project's
/// prefix, so a project inside a larger repository indexes itself and
/// nothing around it.
///
/// The trade inverts where a project holds very few documents and a long
/// history: the walk pays for every commit under the prefix, where a
/// question per document would have paid for only as many as its own
/// targets carry. Where the two cross is not a constant — it is however
/// much history one document's question has to walk — so the shape is
/// worth stating and the number is not: measured over a 20k-commit
/// repository whose documents all cover its busiest file, they crossed
/// at around five documents, and below that the walk cost a tenth of a
/// second more.
///
/// What it counts is every commit that *introduced* a change to a path.
/// `--full-history` is what makes that true of a bounded walk: with a
/// pathspec, git's default is to report the simplest history explaining
/// the final state, so churn a later merge resolved away disappears, and
/// a document covering that file has drifted from it either way. A merge
/// introduces a change only where it differs from *every* parent — a
/// conflict resolved into something no side had — because one that took
/// a side's version whole introduced nothing that side's own commit did
/// not, and that is exactly what `--diff-merges=combined` reports.
/// `--no-renames` keeps a rename counting against both names, the way a
/// tree diff does, and `-z` makes the reported names the bytes git holds
/// rather than a quoted rendering of them — a name may contain a newline,
/// and every other rendering quotes it into something no lookup matches.
///
/// `--diff-merges=<how>` is git 2.31, so a project measuring drift on an
/// older git finds the walk refused. Nothing is mismeasured: the reading
/// fails and its targets report unmeasurable.
pub struct History {
    /// When each commit was made, in seconds since the epoch, by walk
    /// position: the zone-free reading a kept [`HistoryRecord`] stores.
    seconds: Vec<i64>,
    /// The local calendar date of each commit, by walk position.
    dates: Vec<Date>,
    /// `(project-relative path, walk position)` sorted by path, so
    /// everything under a directory is one contiguous range.
    touches: Vec<(OsString, u32)>,
}

/// A [`History`] in the shape a file can carry: every path once, beside the
/// walk positions that changed it, and each commit's time as git reported
/// it. Dates are derived again when a record is read back, in the zone of
/// whoever reads it, so a record written under one zone counts exactly as a
/// fresh walk does under another.
#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryRecord {
    seconds: Vec<i64>,
    paths: Vec<String>,
    commits: Vec<Vec<u32>>,
}

impl History {
    /// Walk `revisions` once. `Err` when git could not answer — an
    /// unborn `HEAD`, a range naming a ref the repository does not hold
    /// — which a caller must not read as "nothing changed".
    pub fn read(repository: &Repository, revisions: &str) -> io::Result<Self> {
        let prefix = repository.prefix();
        let mut git = repository.command();
        git.args([
            "log",
            "--full-history",
            "--diff-merges=combined",
            "--no-renames",
            "--name-only",
            "-z",
            "--format=%x00%x00%ct",
        ])
        .arg(revisions);
        if !prefix.as_os_str().is_empty() {
            git.arg("--").arg(prefix);
        }
        let output = git.output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git could not walk {revisions}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Self::index(&output.stdout, prefix)
    }

    /// Read the walk's stream. Every record opens `%x00%x00` — two empty
    /// fields, a shape no diff section can produce: git reports no empty
    /// name, and separates a commit from its names with at most one field
    /// of its own. That separator differs by commit — a newline for an
    /// ordinary diff, an empty field for a merge's combined one — so it
    /// is read rather than assumed, which is also what keeps a name
    /// legitimately beginning with a newline intact.
    fn index(stream: &[u8], prefix: &Path) -> io::Result<Self> {
        let malformed =
            |detail: &str| io::Error::other(format!("git reported {detail} for a commit"));
        let fields: Vec<&[u8]> = stream.split(|byte| *byte == 0).collect();
        let mut seconds: Vec<i64> = Vec::new();
        let mut dates: Vec<Date> = Vec::new();
        let mut touches: Vec<(OsString, u32)> = Vec::new();
        let mut at = 0usize;
        while at < fields.len() {
            let opening = fields[at..].iter().take_while(|f| f.is_empty()).count();
            at += opening;
            // The NUL terminating the last name closes the stream, so a
            // final run of empty fields is the end of the walk.
            if at == fields.len() {
                break;
            }
            if opening < 2 {
                return Err(malformed("a name where a record opens"));
            }
            let (time, date) = std::str::from_utf8(fields[at])
                .ok()
                .and_then(|time| time.parse().ok())
                .and_then(|time| Some((time, local_day(time)?)))
                .ok_or_else(|| malformed("an unreadable timestamp"))?;
            let commit = u32::try_from(dates.len())
                .map_err(|_| malformed("more history than an index can hold"))?;
            seconds.push(time);
            dates.push(date);
            // A merge's names sit behind an empty field; an ordinary
            // commit's behind the newline glued to the first of them.
            let combined = fields.get(at + 1).is_some_and(|f| f.is_empty())
                && fields.get(at + 2).is_some_and(|f| !f.is_empty());
            at += if combined { 2 } else { 1 };
            let mut opens_the_diff = !combined;
            while let Some(name) = fields.get(at).filter(|name| !name.is_empty()) {
                let name = if opens_the_diff {
                    opens_the_diff = false;
                    name.strip_prefix(b"\n")
                        .ok_or_else(|| malformed("a diff that does not open where git opens one"))?
                } else {
                    name
                };
                if let Some(path) = project_relative(&os_path(name.to_vec())?, prefix) {
                    touches.push((path, commit));
                }
                at += 1;
            }
        }
        touches.sort_unstable();
        Ok(Self {
            seconds,
            dates,
            touches,
        })
    }

    /// This reading followed by `newer`, the walk of a range that starts
    /// where this one was taken — `<its head>..<a descendant>`. The two hold
    /// disjoint commits, and together every commit the descendant reaches,
    /// so the result counts exactly what a walk of the descendant counts:
    /// a commit's changed paths and date are its own, whichever walk
    /// reported it.
    pub fn joined(self, newer: History) -> io::Result<Self> {
        let too_long = |_| io::Error::other("more history than an index can hold");
        u32::try_from(self.seconds.len() + newer.seconds.len()).map_err(too_long)?;
        let offset = u32::try_from(self.seconds.len()).map_err(too_long)?;
        let mut seconds = self.seconds;
        seconds.extend(newer.seconds);
        let mut dates = self.dates;
        dates.extend(newer.dates);
        let mut touches = self.touches;
        touches.extend(
            newer
                .touches
                .into_iter()
                .map(|(path, commit)| (path, commit + offset)),
        );
        touches.sort_unstable();
        Ok(Self {
            seconds,
            dates,
            touches,
        })
    }

    /// This reading as a file can carry it, or `None` where a path is not
    /// UTF-8: JSON has no byte-exact spelling for one, and a record that
    /// renamed a path would count a file nobody asks about.
    pub fn record(&self) -> Option<HistoryRecord> {
        let mut paths: Vec<String> = Vec::new();
        let mut commits: Vec<Vec<u32>> = Vec::new();
        for (path, commit) in &self.touches {
            let path = path.to_str()?;
            if paths.last().map(String::as_str) != Some(path) {
                paths.push(path.to_owned());
                commits.push(Vec::new());
            }
            commits
                .last_mut()
                .expect("a path was pushed with its list")
                .push(*commit);
        }
        Some(HistoryRecord {
            seconds: self.seconds.clone(),
            paths,
            commits,
        })
    }

    /// The reading a record carries, or `None` when the record could not
    /// have come from [`record`](Self::record): lists of unequal length, a
    /// walk position past the commits, or a time no calendar holds. The
    /// order of `paths` is not trusted, since the ranges a lookup reads
    /// depend on it; the touches are sorted again here.
    pub fn from_record(record: HistoryRecord) -> Option<Self> {
        let HistoryRecord {
            seconds,
            paths,
            commits,
        } = record;
        if paths.len() != commits.len() {
            return None;
        }
        let dates = seconds
            .iter()
            .map(|time| local_day(*time))
            .collect::<Option<Vec<_>>>()?;
        let mut touches = Vec::new();
        for (path, positions) in paths.into_iter().zip(commits) {
            for commit in positions {
                if commit as usize >= seconds.len() {
                    return None;
                }
                touches.push((OsString::from(path.clone()), commit));
            }
        }
        touches.sort_unstable();
        Some(Self {
            seconds,
            dates,
            touches,
        })
    }

    /// The commits that changed `path` — or anything under it, when `path`
    /// names a directory — on a day after `reviewed`, by walk position. A
    /// commit is one member however many files it changed there, and the
    /// commits to several paths are the union of their sets: one commit may
    /// change them all.
    ///
    /// The day is the operator's, the frame every other date in a pass is
    /// read in. Leaving the cutoff to git would make the answer depend on
    /// the hour it was asked for: `--since <date>` fills the time of day
    /// it was not given from the clock, so one repository read twice in a
    /// day answers twice.
    pub fn commits_since(&self, path: &Path, reviewed: Date) -> BTreeSet<u32> {
        self.touching(&git_path(path))
            .filter(|commit| self.dates[*commit as usize] > reviewed)
            .collect()
    }

    /// The walk positions recorded for `key` and for everything under it
    /// — a pathspec matches a directory as readily as a file, and a
    /// `covers` target is as often one as the other. `/` sorts below
    /// `0`, so the names under `key/` are exactly those between them.
    fn touching(&self, key: &OsStr) -> impl Iterator<Item = u32> {
        let mut under = key.to_os_string();
        under.push("/");
        let mut past = key.to_os_string();
        past.push("0");
        let named = self.between(|path| path < key, |path| path <= key);
        let nested = self.between(|path| path < under, |path| path < past);
        named.iter().chain(nested).map(|(_, commit)| *commit)
    }

    /// The entries between the two bounds, each given as the predicate
    /// that holds below it.
    fn between(
        &self,
        below_start: impl Fn(&OsStr) -> bool,
        below_end: impl Fn(&OsStr) -> bool,
    ) -> &[(OsString, u32)] {
        let start = self.touches.partition_point(|(path, _)| below_start(path));
        let end = self.touches.partition_point(|(path, _)| below_end(path));
        &self.touches[start..end]
    }
}

/// The operator's calendar day at `seconds` since the epoch — `None` for a
/// time no calendar holds.
fn local_day(seconds: i64) -> Option<Date> {
    let instant = jiff::Timestamp::from_second(seconds).ok()?;
    Some(
        instant
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .date(),
    )
}

/// What git ignores under a project and does not track, a directory ignored
/// whole standing for all it holds. None of it can reach a commit, because
/// `git add` passes it over.
#[derive(Debug, Clone, Default)]
pub struct Ignored(HashSet<PathBuf>);

impl Ignored {
    /// What git ignores under `root`, a project's directory: nothing where no
    /// work tree holds it. One invocation where one does, since every command
    /// that reads citations asks.
    pub fn under(root: &Path) -> io::Result<Self> {
        let output = command(root)?
            .args([
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "--",
                ".",
            ])
            .output()?;
        if !output.status.success() {
            let Some(repository) = Repository::discover(root)? else {
                return Ok(Self::default());
            };
            // git cannot list from below a directory it ignores.
            let prefix = crate::path_guard::forward_string(&repository.prefix);
            if !prefix.is_empty() && Self::under(&repository.work_tree)?.holds(&prefix) {
                return Ok(Self(HashSet::from([PathBuf::new()])));
            }
            return Err(io::Error::other(format!(
                "git could not list the paths it ignores: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            // `./` is the project itself, in a repository that ignores it.
            .map(|name| {
                let path = os_path(name.to_vec())?;
                let path = path.strip_prefix(".").unwrap_or(&path);
                Ok(crate::path_guard::forward_string(path).into())
            })
            .collect::<io::Result<_>>()
            .map(Self)
    }

    /// Whether the project itself is, by lying in a directory git ignores.
    pub fn all(&self) -> bool {
        self.0.contains(Path::new(""))
    }

    /// Whether `path`, a project-relative forward-slash name, is among them.
    pub fn holds(&self, path: &str) -> bool {
        !self.0.is_empty() && Path::new(path).ancestors().any(|at| self.0.contains(at))
    }
}

/// A path the walk reported, spelled as the project spells it — `None`
/// when it lies outside the project's own directory.
fn project_relative(path: &Path, prefix: &Path) -> Option<OsString> {
    if prefix.as_os_str().is_empty() {
        return Some(path.as_os_str().to_owned());
    }
    Some(path.strip_prefix(prefix).ok()?.as_os_str().to_owned())
}

/// The repositories every test that measures a history builds — the walk's
/// own, and the drift reading's that keeps it.
#[cfg(test)]
pub(crate) mod fixture {
    use super::command;
    use jiff::civil::Date;
    use std::path::Path;

    /// Run `git` in `root` under a fixed identity, so nothing a machine
    /// configures for its owner can move a fixture's history.
    pub(crate) fn run_git(root: &Path, args: &[&str]) {
        let out = command(root)
            .expect("git on PATH")
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git ran");
        assert!(out.status.success(), "git {args:?} failed");
    }

    /// A repository whose history the walk can be pointed at, with one
    /// commit per call so a fixture reads as the history it describes.
    pub(crate) fn history_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        run_git(dir.path(), &["init", "-q"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
        dir
    }

    /// Commit `files` as one commit dated `when` in the operator's own
    /// zone, so a fixture's calendar days are the days the count reads.
    pub(crate) fn commit_on(root: &Path, when: Date, hour: i8, files: &[(&str, &str)]) {
        let stamp = when
            .at(hour, 0, 0, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .expect("a local time on this day")
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string();
        for (path, body) in files {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().expect("a file has a parent")).unwrap();
            std::fs::write(file, body).unwrap();
        }
        run_git(root, &["add", "-A"]);
        let out = command(root)
            .expect("git on PATH")
            .args(["commit", "-q", "-m", "x"])
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_DATE", &stamp)
            .env("GIT_COMMITTER_DATE", &stamp)
            .output()
            .expect("git ran");
        assert!(out.status.success(), "commit failed");
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{commit_on, history_repo, run_git};
    use super::*;
    use jiff::ToSpan;

    /// Initialise a repository at `root` holding one committed document,
    /// in a project directory at `prefix` (the project *is* the repository
    /// when `prefix` is empty).
    fn init_repo_with_project(root: &Path, prefix: &str) {
        run_git(root, &["init", "-q"]);
        // Signing off, as every other git fixture in the workspace does:
        // a machine with `commit.gpgsign = true` would otherwise fail here
        // and nowhere else.
        run_git(root, &["config", "commit.gpgsign", "false"]);
        let project = root.join(prefix);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("d.md"), "committed\n").unwrap();
        run_git(root, &["add", "-A"]);
        run_git(root, &["commit", "-q", "-m", "base"]);
    }

    fn repo_with_project(prefix: &str) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        init_repo_with_project(dir.path(), prefix);
        dir
    }

    /// The scoping contract: every variable that could redirect the
    /// invocation is cleared, pathspec interpretation is pinned, and the
    /// working directory is the one asked for. The repository-identity
    /// group is asserted against git's live answer, so a variable the
    /// installed git knows about and this seam does not is a failure here
    /// rather than a silently mismeasured repository in the field.
    #[test]
    fn command_clears_every_overriding_variable_and_pins_pathspecs() {
        let root = tempfile::TempDir::new().unwrap();
        let git = command(root.path()).expect("git on PATH");
        let cleared: Vec<&str> = git
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_str().expect("git variable names are UTF-8"))
            .collect();
        for var in overriding_variables().expect("git on PATH") {
            assert!(
                cleared.contains(&var.as_str()),
                "{var} can redirect an invocation but is not cleared: {cleared:?}"
            );
        }
        let live = bare()
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .expect("git ran");
        for var in String::from_utf8_lossy(&live.stdout).lines() {
            assert!(
                cleared.contains(&var.trim()),
                "{var} is repository-local to the installed git but not cleared"
            );
        }
        assert!(
            git.get_args().any(|a| a == "--literal-pathspecs"),
            "pathspec interpretation must not depend on the environment"
        );
        assert_eq!(git.get_current_dir(), Some(root.path()));
    }

    #[test]
    fn discover_reports_absence_outside_a_work_tree() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(
            Repository::discover(dir.path())
                .expect("git on PATH")
                .is_none(),
            "a directory holding no repository has none to bind"
        );
    }

    /// A project at the repository's top level has no prefix, so tracked
    /// paths and checkouts are the project's own.
    #[test]
    fn discover_binds_a_top_level_project_without_a_prefix() {
        let dir = repo_with_project("");
        let repo = Repository::discover(dir.path())
            .expect("git on PATH")
            .expect("the project is a work tree");
        assert_eq!(repo.tracked_path(Path::new("docs/d.md")), "docs/d.md");
        assert_eq!(repo.locate(Path::new("/checkout")), Path::new("/checkout"));
    }

    /// A project in a subdirectory is bound to its own location: tracked
    /// paths carry the prefix and a checkout resolves to the project
    /// inside it. Without this, git answers about the repository root's
    /// same-named path — a different file, or none.
    #[test]
    fn discover_binds_a_subdirectory_project_to_its_own_prefix() {
        let dir = repo_with_project("docs-site");
        let repo = Repository::discover(&dir.path().join("docs-site"))
            .expect("git on PATH")
            .expect("a subdirectory of a work tree is a work tree");
        assert_eq!(repo.tracked_path(Path::new("d.md")), "docs-site/d.md");
        assert_eq!(
            repo.locate(Path::new("/checkout")),
            Path::new("/checkout/docs-site")
        );
    }

    /// A regular file carrying a filter, `ident` or `working-tree-encoding`
    /// is converted; one whose filter is unset, one converted only for line
    /// endings, and a symlink, which git writes as its target, are not.
    #[test]
    fn converted_files_are_the_regular_files_an_attribute_converts() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        run_git(root, &["init", "-q"]);
        std::fs::write(
            root.join(".gitattributes"),
            "*.md filter=crypt\nplain.md -filter\n*.c ident\n\
             *.latin working-tree-encoding=ISO-8859-1\n*.txt text eol=crlf\nlink filter=crypt\n",
        )
        .unwrap();
        for file in ["a.md", "plain.md", "b.c", "d.latin", "e.txt", "f.bin"] {
            std::fs::write(root.join(file), "x\n").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.md", root.join("link")).unwrap();
        run_git(root, &["add", "-A"]);
        let repository = Repository::discover(root)
            .expect("git on PATH")
            .expect("a work tree");
        let converted = repository
            .converted_files(root, &root.join(".git/index"))
            .expect("git answers");
        assert_eq!(
            converted,
            [
                PathBuf::from("a.md"),
                PathBuf::from("b.c"),
                PathBuf::from("d.latin")
            ]
        );
    }

    /// Every work tree of one repository answers with the same common
    /// directory, so what nodex keeps for the repository is kept once.
    #[test]
    fn common_dir_is_shared_by_every_work_tree_of_a_repository() {
        let dir = repo_with_project("");
        let elsewhere = tempfile::TempDir::new().unwrap();
        let linked = elsewhere.path().join("linked");
        run_git(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                linked.to_str().expect("UTF-8 temp path"),
            ],
        );
        let common = |root: &Path| {
            Repository::discover(root)
                .expect("git on PATH")
                .expect("a work tree")
                .common_dir()
                .expect("git answers")
                .canonicalize()
                .expect("the directory exists")
        };
        let main = dir.path().join(".git").canonicalize().unwrap();
        assert_eq!(common(dir.path()), main);
        assert_eq!(common(&linked), main);
    }

    /// A newline in a path component is legal on a POSIX filesystem, and
    /// `rev-parse` reports paths unquoted with no NUL-delimited mode —
    /// so answers from one invocation cannot be told apart, and a
    /// misread binding still *looks* bound while naming a directory that
    /// does not exist. One question per invocation keeps every answer
    /// exact, and the verdict identical to any other path's.
    #[cfg(unix)]
    #[test]
    fn discover_binds_a_repository_whose_path_is_not_one_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("we\nird");
        std::fs::create_dir(&root).unwrap();
        init_repo_with_project(&root, "docs-site");

        let repo = Repository::discover(&root.join("docs-site"))
            .expect("git on PATH")
            .expect("a subdirectory of a work tree is a work tree");
        assert_eq!(
            repo.tracked_path(Path::new("d.md")),
            std::ffi::OsStr::new("docs-site/d.md")
        );
    }

    /// "Nothing has been recorded yet" is the one state a baseline may go
    /// inert on, so it must not be inferred from `HEAD` alone: a dangling
    /// symref over real history names nothing either, and reading that as
    /// an empty repository turns a ref the operator must fix into an
    /// advisory the run continues past.
    #[test]
    fn ref_state_separates_an_empty_repository_from_a_head_that_names_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let run = |args: &[&str]| {
            command(dir.path())
                .expect("git on PATH")
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .expect("git ran")
        };
        run(&["init", "-q"]);
        let repo = Repository::discover(dir.path())
            .expect("git on PATH")
            .expect("an initialised repository is a work tree");
        assert_eq!(
            repo.ref_state("HEAD").expect("git ran"),
            RefState::Unborn,
            "a repository with no commit at all"
        );

        std::fs::write(dir.path().join("d.md"), "committed\n").unwrap();
        run(&["config", "commit.gpgsign", "false"]);
        run(&["add", "-A"]);
        run(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "base",
        ]);
        run(&["symbolic-ref", "HEAD", "refs/heads/does-not-exist"]);
        assert_eq!(
            repo.ref_state("HEAD").expect("git ran"),
            RefState::Unresolvable,
            "history exists; HEAD is the thing that names nothing"
        );

        // Deliberate: once the last ref to a commit is gone, the object
        // survives but no baseline could name it, and only the reflog
        // still reaches it — for as long as it is kept. Counting it would
        // make the verdict expire with the reflog, so a repository whose
        // refs name nothing is Unborn whatever objects it still holds.
        let refs = run(&["for-each-ref", "--format=%(refname)"]);
        for name in String::from_utf8_lossy(&refs.stdout).lines() {
            run(&["update-ref", "-d", name]);
        }
        assert_eq!(
            repo.ref_state("HEAD").expect("git ran"),
            RefState::Unborn,
            "no ref names a commit, so there is no snapshot to compare against"
        );
    }

    fn history_of(root: &Path) -> History {
        let repository = Repository::discover(root)
            .expect("git answered")
            .expect("a work tree");
        History::read(&repository, "HEAD").expect("a readable history")
    }

    /// The review day is the boundary, and the day is the whole day.
    /// Delegating the cutoff to `--since <date>` would instead fill the
    /// unstated time of day from the clock, so the same repository read
    /// at 09:00 and at 17:00 would report two different drifts.
    #[test]
    fn the_review_day_bounds_the_count_whatever_hour_it_is_asked_at() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        commit_on(dir.path(), reviewed, 23, &[("a.txt", "reviewed day\n")]);
        commit_on(
            dir.path(),
            reviewed.tomorrow().unwrap(),
            0,
            &[("a.txt", "day after\n")],
        );
        assert_eq!(
            history_of(dir.path())
                .commits_since(Path::new("a.txt"), reviewed)
                .len(),
            1,
            "the commit on the review day is what the review saw; the one after it is drift"
        );
    }

    /// A `covers` target is as often a directory as a file, and git
    /// measures a directory's history as one commit per commit — not one
    /// per file the commit changed under it.
    #[test]
    fn a_directory_counts_a_commit_once_however_many_files_it_changed() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        let day = reviewed.tomorrow().unwrap();
        commit_on(
            dir.path(),
            day,
            9,
            &[("src/one.rs", "1\n"), ("src/two.rs", "2\n")],
        );
        commit_on(dir.path(), day, 10, &[("src/nested/three.rs", "3\n")]);
        commit_on(dir.path(), day, 11, &[("srcs.rs", "beside, not under\n")]);
        let history = history_of(dir.path());
        assert_eq!(
            history.commits_since(Path::new("src"), reviewed).len(),
            2,
            "a directory counts commits, and only the ones under it"
        );
        assert_eq!(
            history
                .commits_since(Path::new("src/one.rs"), reviewed)
                .len(),
            1
        );
    }

    /// The prefix is the walk's boundary and its path language: a project
    /// below the repository root measures its own file, never the
    /// repository root's same-named one.
    #[test]
    fn a_project_below_the_repository_root_measures_only_itself() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        let day = reviewed.tomorrow().unwrap();
        commit_on(dir.path(), day, 9, &[("site/a.md", "project\n")]);
        commit_on(dir.path(), day, 10, &[("a.md", "repository root\n")]);
        commit_on(dir.path(), day, 11, &[("a.md", "root again\n")]);
        assert_eq!(
            history_of(&dir.path().join("site"))
                .commits_since(Path::new("a.md"), reviewed)
                .len(),
            1,
            "the project's own a.md moved once; the repository root's is not its file"
        );
    }

    /// A range git cannot resolve leaves no reading, and a caller must be
    /// able to tell that from a range that added nothing — one is an
    /// unmeasurable environment, the other is a measured zero.
    #[test]
    fn a_range_the_repository_does_not_hold_is_an_error_not_an_empty_reading() {
        let dir = history_repo();
        commit_on(
            dir.path(),
            jiff::civil::date(2024, 3, 11),
            9,
            &[("a.txt", "one\n")],
        );
        let repository = Repository::discover(dir.path())
            .expect("git answered")
            .expect("a work tree");
        assert!(History::read(&repository, "no-such-ref..HEAD").is_err());
        assert!(
            History::read(&repository, "HEAD..HEAD")
                .expect("an empty range is still a reading")
                .commits_since(Path::new("a.txt"), jiff::civil::date(2024, 3, 10))
                .is_empty()
        );
    }

    /// `-z` is what makes the walk's names the bytes git holds: a name
    /// carrying a newline reads back whole, where the quoted rendering
    /// git falls back to would have to be unescaped to be compared at
    /// all — and the newline the format writes before the first name is
    /// not part of it.
    #[cfg(unix)]
    #[test]
    fn a_name_carrying_a_newline_reads_back_whole() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        commit_on(
            dir.path(),
            reviewed.tomorrow().unwrap(),
            9,
            &[("\nodd.md", "odd\n"), ("plain.md", "plain\n")],
        );
        let history = history_of(dir.path());
        assert_eq!(
            history.commits_since(Path::new("\nodd.md"), reviewed).len(),
            1
        );
        assert_eq!(
            history.commits_since(Path::new("plain.md"), reviewed).len(),
            1
        );
    }

    /// Every commit that changed the path counts, including the ones a
    /// merge later resolved away. Git's default for a pathspec-limited
    /// walk is the opposite — it reports the simplest history explaining
    /// the final state, so a side branch whose change the merge did not
    /// keep disappears — and a document covering that file has drifted
    /// from it either way. The merge itself introduced nothing: it took
    /// one side's version whole.
    #[test]
    fn a_side_branch_the_merge_did_not_keep_still_counts() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        let day = reviewed.tomorrow().unwrap();
        commit_on(dir.path(), day, 8, &[("a.txt", "base\n")]);
        run_git(dir.path(), &["checkout", "-q", "-b", "feat"]);
        commit_on(dir.path(), day, 9, &[("a.txt", "feat\n")]);
        run_git(dir.path(), &["checkout", "-q", "-"]);
        commit_on(dir.path(), day, 10, &[("a.txt", "main\n")]);
        // Resolved in main's favour, which is what makes the branch's
        // commit invisible to the default walk.
        run_git(
            dir.path(),
            &[
                "merge",
                "-q",
                "--no-ff",
                "--no-commit",
                "-s",
                "ours",
                "feat",
            ],
        );
        run_git(dir.path(), &["commit", "-q", "-m", "merge"]);
        assert_eq!(
            history_of(dir.path())
                .commits_since(Path::new("a.txt"), reviewed)
                .len(),
            3,
            "base, the branch's commit and main's commit all changed the file"
        );
    }

    /// A merge that resolved a conflict into something no side had did
    /// change the path, and counts. One that took a side's version whole
    /// introduced nothing that side's own commit did not, and does not —
    /// counting it would charge the same change twice.
    #[test]
    fn a_merge_counts_only_where_it_changed_the_path_against_every_parent() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        let day = reviewed.tomorrow().unwrap();
        commit_on(dir.path(), day, 8, &[("p.txt", "base\n")]);
        run_git(dir.path(), &["checkout", "-q", "-b", "feat"]);
        commit_on(dir.path(), day, 9, &[("p.txt", "feat\n")]);
        run_git(dir.path(), &["checkout", "-q", "-"]);
        commit_on(dir.path(), day, 10, &[("p.txt", "main\n")]);
        run_git(
            dir.path(),
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "feat"],
        );
        run_git(dir.path(), &["commit", "-q", "-m", "merge taking ours"]);
        assert_eq!(
            history_of(dir.path())
                .commits_since(Path::new("p.txt"), reviewed)
                .len(),
            3,
            "a merge that took one side whole adds nothing to that side's own commit"
        );

        commit_on(dir.path(), day, 11, &[("q.txt", "base\n")]);
        run_git(dir.path(), &["checkout", "-q", "-b", "other"]);
        commit_on(dir.path(), day, 12, &[("q.txt", "theirs\n")]);
        run_git(dir.path(), &["checkout", "-q", "-"]);
        commit_on(dir.path(), day, 13, &[("q.txt", "ours\n")]);
        run_git(
            dir.path(),
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "other"],
        );
        commit_on(dir.path(), day, 14, &[("q.txt", "neither side had this\n")]);
        assert_eq!(
            history_of(dir.path())
                .commits_since(Path::new("q.txt"), reviewed)
                .len(),
            4,
            "a merge resolving into something no parent had changed the file itself"
        );
    }

    /// A file turned into a symlink is a regular file removed, and one turned
    /// back an addition, and a merge compares with each of its parents.
    #[test]
    fn a_diff_entry_reads_as_the_regular_file_on_each_side() {
        let stream = b"\0\0c0ffee\x001700000000\0convert\0\n\
                       :100644 120000 aaa bbb T\0docs/a.md\0\
                       :120000 100644 ccc ddd T\0docs/b.md\0\
                       \0\0facade\x001700000000\0merge\0\0\
                       ::100644 100644 000000 eee fff 000 DD\0docs/c.md\0";
        let some = |blob: &str| Some(blob.to_string());
        let changes: Vec<_> = raw_changes(stream)
            .unwrap()
            .into_iter()
            .map(|change| {
                (
                    String::from_utf8(change.path).unwrap(),
                    change.old,
                    change.new,
                )
            })
            .collect();
        assert_eq!(
            changes,
            [
                ("docs/a.md".into(), vec![some("aaa")], None),
                ("docs/b.md".into(), vec![None], some("ddd")),
                ("docs/c.md".into(), vec![some("eee"), some("fff")], None),
            ]
        );
    }

    /// A commit that changed nothing writes no diff section at all, so
    /// what separates it from the next record is the record delimiter
    /// alone — the case that decides whether the stream can be read back
    /// into commits without guessing.
    #[test]
    fn a_commit_that_changed_nothing_does_not_desynchronise_the_walk() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        let day = reviewed.tomorrow().unwrap();
        commit_on(dir.path(), day, 8, &[("a.txt", "one\n")]);
        run_git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "nothing"],
        );
        commit_on(dir.path(), day, 10, &[("a.txt", "two\n")]);
        assert_eq!(
            history_of(dir.path())
                .commits_since(Path::new("a.txt"), reviewed)
                .len(),
            2
        );
    }

    /// A merge that introduced nothing writes a diff section that is one
    /// empty field — indistinguishable, read alone, from the field that
    /// opens the next record. Two of them in a row is where a reader that
    /// guessed would lose the commit after them, so the framing is pinned
    /// here rather than left to the shapes an ordinary history happens to
    /// produce.
    #[test]
    fn merges_that_introduced_nothing_do_not_desynchronise_the_walk() {
        let dir = history_repo();
        let reviewed = jiff::civil::date(2024, 3, 10);
        let day = reviewed.tomorrow().unwrap();
        commit_on(dir.path(), day, 8, &[("a.txt", "base\n")]);
        run_git(dir.path(), &["tag", "base"]);
        // Named rather than inherited: which branch `git init` starts on is
        // the machine's `init.defaultBranch`, not this fixture's to assume.
        run_git(dir.path(), &["branch", "-M", "trunk"]);
        for (branch, hour) in [("feat1", 9), ("feat2", 10)] {
            run_git(dir.path(), &["checkout", "-q", "-b", branch, "base"]);
            commit_on(dir.path(), day, hour, &[("a.txt", &format!("{branch}\n"))]);
        }
        run_git(dir.path(), &["checkout", "-q", "trunk"]);
        commit_on(dir.path(), day, 11, &[("a.txt", "main\n")]);
        for branch in ["feat1", "feat2"] {
            run_git(
                dir.path(),
                &["merge", "--no-ff", "--no-commit", "-s", "ours", branch],
            );
            run_git(dir.path(), &["commit", "-q", "-m", "merge taking ours"]);
        }
        // Every commit that changed the file, and neither merge: each took
        // one side's version whole.
        assert_eq!(
            history_of(dir.path())
                .commits_since(Path::new("a.txt"), reviewed)
                .len(),
            4,
            "a record after two merges that introduced nothing is still read"
        );
    }

    /// A history whose shape exercises every way a range can differ from a
    /// prefix of the whole: a side branch forked before `kept` and merged
    /// after it, so commits older than the kept head arrive with the range;
    /// a merge that resolved into content neither side had; a commit that
    /// changed nothing. Returns the repository and the commit a reading was
    /// kept at.
    fn history_kept_midway() -> (tempfile::TempDir, String) {
        let dir = history_repo();
        let root = dir.path();
        let day = |d| jiff::civil::date(2024, 3, d);
        commit_on(root, day(1), 9, &[("src/a.rs", "1\n"), ("doc.md", "d\n")]);
        run_git(root, &["branch", "-M", "trunk"]);
        run_git(root, &["checkout", "-q", "-b", "side"]);
        commit_on(root, day(2), 9, &[("src/a.rs", "side\n")]);
        run_git(root, &["checkout", "-q", "trunk"]);
        commit_on(root, day(3), 9, &[("src/b.rs", "b\n")]);
        let kept = head_of(root);
        commit_on(root, day(4), 9, &[("src/a.rs", "trunk\n")]);
        run_git(
            root,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "side"],
        );
        commit_on(root, day(5), 9, &[("src/a.rs", "neither side had this\n")]);
        run_git(root, &["commit", "-q", "--allow-empty", "-m", "nothing"]);
        commit_on(root, day(6), 9, &[("doc.md", "d2\n")]);
        (dir, kept)
    }

    fn head_of(root: &Path) -> String {
        Repository::discover(root)
            .expect("git answered")
            .expect("a work tree")
            .head()
            .expect("git answered")
            .expect("a commit")
    }

    /// Every count two readings can give, over the paths and review days a
    /// fixture from [`history_kept_midway`] holds.
    fn counts(history: &History) -> Vec<usize> {
        let paths = ["src", "src/a.rs", "src/b.rs", "doc.md", "absent.md"];
        paths
            .iter()
            .flat_map(|path| {
                (0..=6i8).map(move |d| {
                    let reviewed = jiff::civil::date(2024, 2, 29) + d.days();
                    history.commits_since(Path::new(path), reviewed).len()
                })
            })
            .collect()
    }

    /// A reading taken at one commit and followed by the walk of the range
    /// to a descendant counts exactly what a walk of the descendant counts,
    /// including the side branch's commit: older than the kept head, and
    /// reached only through a merge made after it.
    #[test]
    fn a_reading_joined_with_the_range_after_it_counts_what_a_whole_walk_counts() {
        let (dir, kept) = history_kept_midway();
        let repository = Repository::discover(dir.path()).unwrap().unwrap();
        let head = repository.head().unwrap().unwrap();
        let whole = History::read(&repository, &head).unwrap();
        let joined = History::read(&repository, &kept)
            .unwrap()
            .joined(History::read(&repository, &format!("{kept}..{head}")).unwrap())
            .unwrap();
        assert_eq!(counts(&joined), counts(&whole));
        assert_eq!(
            whole
                .commits_since(Path::new("src/a.rs"), jiff::civil::date(2024, 3, 1))
                .len(),
            3,
            "the side branch's commit, trunk's, and the merge that resolved into neither"
        );
    }

    /// A record carries a reading whole: through JSON and back it counts as
    /// the walk did, whatever zone it is read in, because the times travel
    /// as git reported them and the days are derived on reading.
    #[test]
    fn a_record_reads_back_as_the_reading_it_was_taken_from() {
        let (dir, _) = history_kept_midway();
        let reading = history_of(dir.path());
        let json = serde_json::to_string(&reading.record().expect("every name is UTF-8")).unwrap();
        let back = History::from_record(serde_json::from_str(&json).unwrap())
            .expect("a record a walk produced");
        assert_eq!(counts(&back), counts(&reading));
    }

    /// Lookups read contiguous ranges of paths, so a record is read by what
    /// it holds and never by the order it happens to list it in.
    #[test]
    fn a_record_is_read_by_what_it_holds_not_the_order_it_lists_it_in() {
        let (dir, _) = history_kept_midway();
        let reading = history_of(dir.path());
        let mut record = reading.record().unwrap();
        record.paths.reverse();
        record.commits.reverse();
        assert_eq!(
            counts(&History::from_record(record).unwrap()),
            counts(&reading)
        );
    }

    /// A record that could not have come from a walk is no reading at all,
    /// rather than one that counts something nobody committed.
    #[test]
    fn a_record_no_walk_could_produce_is_refused() {
        let (dir, _) = history_kept_midway();
        let reading = history_of(dir.path());
        let mut unequal = reading.record().unwrap();
        unequal.commits.pop();
        assert!(History::from_record(unequal).is_none());
        let mut past_the_commits = reading.record().unwrap();
        past_the_commits.commits[0].push(u32::MAX);
        assert!(History::from_record(past_the_commits).is_none());
        let mut no_such_time = reading.record().unwrap();
        no_such_time.seconds[0] = i64::MAX;
        assert!(History::from_record(no_such_time).is_none());
    }

    /// Ancestry is git's answer, a commit reaches itself, and a commit the
    /// repository does not hold is no answer rather than "unrelated".
    #[test]
    fn ancestry_is_asked_of_git_and_an_unknown_commit_is_no_answer() {
        let dir = history_repo();
        let root = dir.path();
        let day = jiff::civil::date(2024, 3, 1);
        commit_on(root, day, 9, &[("a.txt", "1\n")]);
        let first = head_of(root);
        run_git(root, &["checkout", "-q", "-b", "side"]);
        commit_on(root, day, 10, &[("a.txt", "side\n")]);
        let side = head_of(root);
        run_git(root, &["checkout", "-q", &first]);
        commit_on(root, day, 11, &[("a.txt", "2\n")]);
        let second = head_of(root);
        let repository = Repository::discover(root).unwrap().unwrap();
        assert!(repository.is_ancestor(&first, &second).unwrap());
        assert!(repository.is_ancestor(&second, &second).unwrap());
        assert!(!repository.is_ancestor(&side, &second).unwrap());
        assert!(
            repository
                .is_ancestor("0000000000000000000000000000000000000000", &second)
                .is_err()
        );
    }

    /// `HEAD` names no commit on an unborn branch, and that is an answer
    /// rather than a failure.
    #[test]
    fn an_unborn_branch_has_no_head() {
        let dir = history_repo();
        let repository = Repository::discover(dir.path()).unwrap().unwrap();
        assert_eq!(repository.head().unwrap(), None);
    }

    /// Each way git can change what a commit reaches without changing the
    /// commit is named, one at a time, and a complete history carrying none
    /// of them is not.
    #[test]
    fn a_history_git_can_reshape_in_place_is_named_as_one() {
        let dir = history_repo();
        let root = dir.path();
        let day = jiff::civil::date(2024, 3, 1);
        commit_on(root, day, 9, &[("a.txt", "1\n")]);
        let first = head_of(root);
        commit_on(root, day, 10, &[("a.txt", "2\n")]);
        let second = head_of(root);
        let repository = Repository::discover(root).unwrap().unwrap();
        assert!(!repository.reshapes_history().unwrap());

        run_git(root, &["replace", &first, &second]);
        assert!(repository.reshapes_history().unwrap(), "a replace ref");
        run_git(root, &["replace", "-d", &first]);
        assert!(!repository.reshapes_history().unwrap());

        let grafts = repository.repository_file("info/grafts").unwrap();
        std::fs::create_dir_all(grafts.parent().unwrap()).unwrap();
        std::fs::write(&grafts, format!("{second}\n")).unwrap();
        assert!(repository.reshapes_history().unwrap(), "a graft file");
        std::fs::remove_file(&grafts).unwrap();
        assert!(!repository.reshapes_history().unwrap());

        let parent = tempfile::TempDir::new().unwrap();
        let clone = parent.path().join("clone");
        run_git(
            parent.path(),
            &[
                "clone",
                "-q",
                "--depth",
                "1",
                &format!("file://{}", root.display()),
                clone.to_str().unwrap(),
            ],
        );
        let shallow = Repository::discover(&clone).unwrap().unwrap();
        assert!(shallow.reshapes_history().unwrap(), "a shallow clone");
    }
}
