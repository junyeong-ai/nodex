//! What files outside the graph cite: the reading, and every command that
//! owes the caller those places.

use crate::support::{error_code, git_runner, nodex, run_envelope, run_json, scratch, write_doc};
use serde_json::{Value, json};
use std::path::Path;

const CONFIG: &str = "[scope]\ninclude = [\"docs/**/*.md\"]\n\
    [citations]\ninclude = [\"src/**\", \"AGENTS.md\"]\n\
    [detection]\norphan_grace_days = 0\n\
    [rules]\nimmutable_baseline = \"HEAD\"\n";

/// `a` is cited from code by path and by id, `b` by the instructions, and
/// nothing names `c`.
fn project(root: &Path) {
    write_doc(root, "nodex.toml", CONFIG);
    for id in ["a", "b", "c"] {
        write_doc(
            root,
            &format!("docs/{id}.md"),
            &format!("---\nid: adr-{id}\n---\n# {id}\n"),
        );
    }
    write_doc(
        root,
        "src/main.rs",
        "// docs/a.md says why.\nfn main() {}\n// adr-a, again\n",
    );
    write_doc(root, "AGENTS.md", "Read [b](./docs/b.md) first.\n");
}

fn commit_all(root: &Path) {
    let git = git_runner(root);
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    assert!(git(&["commit", "-qm", "x"]).status.success());
}

fn sites(list: &Value) -> Vec<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|site| format!("{}:{}", site["path"].as_str().unwrap(), site["line"]))
        .collect()
}

fn broken(check: &Value) -> Vec<String> {
    check["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["rule_id"] == "removed_citation")
        .map(|v| {
            format!(
                "{}:{} {}",
                v["path"].as_str().unwrap(),
                v["details"]["line"],
                v["details"]["cites"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn a_document_cited_only_outside_the_graph_is_found_and_is_no_orphan() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    let backlinks = run_json(nodex(root).args(["query", "backlinks", "adr-a"]));
    assert_eq!(backlinks["total"], 0);
    assert_eq!(
        backlinks["citations"],
        json!([
            { "path": "src/main.rs", "line": 1, "cites": "docs/a.md" },
            { "path": "src/main.rs", "line": 3, "cites": "adr-a" },
        ])
    );
    let node = run_json(nodex(root).args(["query", "node", "adr-b"]));
    assert_eq!(sites(&node["citations"]), ["AGENTS.md:1"]);
    let orphans = run_json(nodex(root).args(["query", "orphans"]));
    assert_eq!(orphans["total"], 1);
    assert_eq!(orphans["items"][0]["id"], "adr-c");

    commit_all(root);
    let staged = run_json(nodex(root).args(["check", "--staged"]));
    let orphans: Vec<&Value> = staged["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["rule_id"] == "orphan")
        .map(|v| &v["node_id"])
        .collect();
    assert_eq!(orphans, ["adr-c"], "the index is read for citations too");
}

/// A path a document writes as text is a citation where no reference of its
/// own says the same from the same place, and its own path is attention from
/// nobody else.
#[test]
fn a_path_a_document_writes_as_text_cites_the_document_there() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    write_doc(
        root,
        "nodex.toml",
        &CONFIG.replace("\"src/**\"", "\"docs/**\""),
    );
    write_doc(
        root,
        "docs/d.md",
        "---\nid: adr-d\ncovers: [docs/b.md]\n---\n[docs/b.md](b.md), adr-a\n\n\
         `docs/b.md § Why` and docs/a.md\n",
    );
    write_doc(root, "docs/c.md", "---\nid: adr-c\n---\ndocs/c.md\n");
    let cited = |id: &str| {
        let backlinks = run_json(nodex(root).args(["query", "backlinks", id]));
        sites(&backlinks["citations"])
    };
    assert_eq!(cited("adr-a"), ["docs/d.md:7"], "an id in prose is a word");
    assert_eq!(cited("adr-b"), ["AGENTS.md:1", "docs/d.md:7"]);
    let orphans = run_json(nodex(root).args(["query", "orphans"]));
    let named: Vec<&Value> = (orphans["items"].as_array().unwrap().iter())
        .map(|orphan| &orphan["id"])
        .collect();
    assert_eq!(named, ["adr-c", "adr-d"]);
}

/// A path written from a file's own directory names something else, or nothing,
/// from where the file is moved.
#[test]
fn a_moved_file_says_which_citations_it_loses() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    let text = "// docs/a.md\n// ../docs/b.md and ../docs/a.md\n";
    write_doc(root, "src/near.rs", text);
    let moved = |from: &str, to: &str| {
        let envelope = run_envelope(nodex(root).args(["rename", from, to, "--dry-run"]));
        let skipped = envelope["warnings"].as_array().into_iter().flatten();
        skipped
            .filter(|w| w["code"] == "file_skipped")
            .map(|w| w["message"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let lost = moved("src/near.rs", "src/deep/near.rs");
    assert_eq!(lost.len(), 2, "{lost:?}");
    assert!(lost[0].contains("\"../docs/a.md\" at line 2"), "{lost:?}");
    assert!(moved("src/near.rs", "src/renamed.rs").is_empty());

    // A link is respelled on the way, and an `id` the document had from its path
    // is written into it: neither moves a path in other words.
    let of_documents = CONFIG.replace("\"AGENTS.md\"", "\"docs/**\"");
    write_doc(root, "nodex.toml", &of_documents);
    write_doc(
        root,
        "docs/d.md",
        "---\ntitle: D\n---\n[b](b.md) and ./b.md, docs/a.md\n",
    );
    let lost = moved("docs/d.md", "docs/deep/d.md");
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(lost[0].contains("writes \"./b.md\" at line 5"), "{lost:?}");
}

/// A build's output is no part of the project. A file git tracks, or would
/// add, is.
#[test]
fn a_file_git_ignores_cites_nothing() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    write_doc(root, ".gitignore", "src/out/\n*.log\n");
    write_doc(root, "src/out/bundle.js", "// docs/c.md\n");
    write_doc(root, "src/run.log", "docs/c.md\n");
    commit_all(root);
    let cited = || {
        let backlinks = run_json(nodex(root).args(["query", "backlinks", "adr-c"]));
        sites(&backlinks["citations"])
    };
    assert!(cited().is_empty());
    write_doc(root, "src/new.rs", "// docs/c.md\n");
    assert!(
        git_runner(root)(&["add", "-f", "src/run.log"])
            .status
            .success()
    );
    assert_eq!(cited(), ["src/new.rs:1", "src/run.log:1"]);

    // A project in a directory another repository ignores is read whole.
    let outer = scratch();
    git_runner(outer.path())(&["init", "-q"]);
    write_doc(outer.path(), ".gitignore", "tmp/\n");
    let inner = outer.path().join("tmp/deep/project");
    std::fs::create_dir_all(&inner).unwrap();
    project(&inner);
    let backlinks = run_envelope(nodex(&inner).args(["query", "backlinks", "adr-b"]));
    assert_eq!(sites(&backlinks["data"]["citations"]), ["AGENTS.md:1"]);
    assert_eq!(backlinks["warnings"], Value::Null);
}

#[test]
fn removing_or_moving_a_document_names_the_places_left_citing_it() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    commit_all(root);
    assert!(broken(&run_json(nodex(root).arg("check"))).is_empty());

    let removal = run_json(nodex(root).args(["check", "--remove", "docs/a.md"]));
    let both = ["src/main.rs:1 docs/a.md", "src/main.rs:3 adr-a"];
    assert_eq!(broken(&removal), both);

    std::fs::create_dir(root.join("docs/deep")).unwrap();
    std::fs::rename(root.join("docs/b.md"), root.join("docs/deep/b.md")).unwrap();
    let check = run_json(nodex(root).arg("check"));
    assert_eq!(broken(&check), ["AGENTS.md:1 ./docs/b.md"]);

    write_doc(root, "AGENTS.md", "Read [b](./docs/deep/b.md) first.\n");
    std::fs::remove_file(root.join("docs/a.md")).unwrap();
    assert_eq!(broken(&run_json(nodex(root).arg("check"))), both);

    let git = git_runner(root);
    git(&["add", "-A"]);
    assert!(git(&["commit", "-qm", "gone"]).status.success());
    assert!(broken(&run_json(nodex(root).arg("check"))).is_empty());
    for range in [
        &["check", "--since", "HEAD~1"][..],
        &["check", "--since", "HEAD~1", "--introduced"],
    ] {
        assert_eq!(
            broken(&run_json(nodex(root).args(range))),
            both,
            "{range:?}"
        );
    }
    let history = run_json(nodex(root).args(["history", "adr-a"]));
    assert_eq!(
        sites(&history["items"][0]["citations"]),
        ["src/main.rs:1", "src/main.rs:3"]
    );
}

/// Every way a file writes the path of the document that moved, and what a
/// rewrite of code may not disturb: line endings, the mode, an id, the text a
/// commit pins and the configuration the move is judged by.
#[cfg(unix)]
#[test]
fn a_rename_repoints_the_files_that_cite_the_path() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    let config = CONFIG.replace("\"AGENTS.md\"", "\"AGENTS.md\", \"nodex.toml\"")
        + "severity = { removed_citation = \"error\" }\n";
    write_doc(root, "nodex.toml", &config);
    let script = root.join("src/run.sh");
    write_doc(
        root,
        "src/run.sh",
        "cat docs/a.md docs/a.md#why\r\n# ../docs/a.md, 0123abc:docs/a.md, adr-a\r\n",
    );
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    commit_all(root);
    let rename = |args: &[&str]| {
        let mut command = nodex(root);
        run_envelope(
            command
                .args(["rename", "docs/a.md", "docs/deep/new.md"])
                .args(args),
        )
    };

    let updated = json!(["src/main.rs", "src/run.sh"]);
    let planned = rename(&["--dry-run"]);
    assert_eq!(planned["data"]["references_updated"], updated, "{planned}");
    assert!(
        std::fs::read_to_string(&script)
            .unwrap()
            .contains("cat docs/a.md")
    );

    let moved = rename(&[]);
    assert_eq!(moved["data"]["references_updated"], updated, "{moved}");
    assert_eq!(moved["data"]["completion"], "complete");
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "cat docs/deep/new.md docs/deep/new.md#why\r\n\
         # ../docs/deep/new.md, 0123abc:docs/a.md, adr-a\r\n"
    );
    let mode = std::fs::metadata(&script).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    assert!(broken(&run_json(nodex(root).arg("check"))).is_empty());

    // A path a document writes outside a link is no reference: it is named where
    // `[citations]` reads the document, and stays.
    let mention = "---\nid: adr-c\n---\n[b](b.md), `docs/b.md § Why`\n";
    write_doc(root, "docs/c.md", mention);
    write_doc(
        root,
        "docs/old/record.md",
        mention.replace("adr-c", "adr-d").as_str(),
    );
    let reading = config.replace(
        "\"AGENTS.md\", \"nodex.toml\"]",
        "\"AGENTS.md\", \"docs/**\"]\nexclude = [\"docs/old/**\"]",
    );
    write_doc(root, "nodex.toml", &reading);
    let named = run_envelope(nodex(root).args(["rename", "docs/b.md", "docs/b2.md"]));
    assert_eq!(named["data"]["completion"], "partial");
    assert_eq!(named["warnings"].as_array().unwrap().len(), 1, "{named}");
    let message = named["warnings"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("docs/c.md") && message.contains("line 4"),
        "{message}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("docs/c.md")).unwrap(),
        mention.replace("(b.md)", "(b2.md)")
    );
    assert_eq!(
        run_envelope(nodex(root).args(["rename", "docs/b2.md", "docs/b.md"]))["data"]["completion"],
        "complete"
    );

    // What it may not write it names, and refuses the move where that is an error.
    write_doc(root, "nodex.toml", &format!("# docs/b.md\n{config}"));
    let mut b = nodex(root);
    let b = b.args(["rename", "docs/b.md", "docs/deep/b.md"]);
    assert_eq!(error_code(b), "CONTENT_VIOLATIONS");
    let lenient = config.replace("\"error\"", "\"warning\"");
    write_doc(root, "nodex.toml", &format!("# docs/b.md\n{lenient}"));
    let left = run_envelope(b);
    assert_eq!(left["data"]["completion"], "partial");
    let message = left["warnings"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("nodex.toml") && message.contains("line 1"),
        "{message}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("AGENTS.md")).unwrap(),
        "Read [b](./docs/deep/b.md) first.\n"
    );
}

/// A write reads the citing files for the rules that can refuse it, so one
/// that can has to be told what it would otherwise take for an orphan.
#[test]
fn a_write_that_orphans_can_refuse_knows_what_code_cites() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    let config = format!("{CONFIG}severity = {{ orphan = \"error\" }}\n");
    write_doc(root, "nodex.toml", &config);
    commit_all(root);
    let reviewed = run_json(nodex(root).args(["lifecycle", "review", "adr-c"]));
    assert_eq!(reviewed["changed"], true, "{reviewed}");
}

/// The id stays, so only a citation the repoint cannot reach is left to name.
#[test]
fn a_retarget_names_the_citations_it_cannot_rewrite() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    commit_all(root);
    let answer = run_envelope(nodex(root).args(["retarget", "adr-a", "adr-c"]));
    let messages: Vec<&str> = answer["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["message"].as_str().unwrap())
        .collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages.iter().all(|m| m.contains("src/main.rs")));
}

/// A name that stopped being a document's and still means something is not
/// broken: the file is there, or another document answers to it.
#[test]
fn a_name_that_still_stands_is_not_broken() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    commit_all(root);
    write_doc(root, "docs/a.md", "---\nid: adr-new\n---\n# A\n");
    let check = run_json(nodex(root).arg("check"));
    assert_eq!(broken(&check), ["src/main.rs:3 adr-a"]);
    write_doc(root, "docs/a.md", "---\nid: [\n---\n");
    let output = nodex(root).arg("check").output().unwrap();
    let check: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(broken(&check["data"]).is_empty(), "it did not parse");
}

#[test]
fn no_citation_is_told_from_no_file_read_for_one() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    let asked = || {
        ["backlinks", "node"]
            .map(|query| run_json(nodex(root).args(["query", query, "adr-c"]))["citations"].clone())
    };
    assert_eq!(asked(), [json!([]), json!([])]);
    write_doc(root, "nodex.toml", "");
    assert_eq!(asked(), [Value::Null, Value::Null]);
}

#[test]
fn a_citations_section_that_reads_nothing_is_said_or_refused() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    write_doc(root, "nodex.toml", &CONFIG.replace("src/**", "lib/**"));
    let check = run_envelope(nodex(root).arg("check"));
    assert!(
        check["warnings"].as_array().unwrap().iter().any(|w| {
            w["message"]
                .as_str()
                .unwrap()
                .contains("citations.include pattern \"lib/**\"")
        }),
        "{check}"
    );
    write_doc(root, "nodex.toml", "[citations]\nexclude = [\"src/**\"]\n");
    assert_eq!(error_code(nodex(root).arg("check")), "CONFIG_ERROR");
}

/// A proposal is judged by the project it makes: the files it edits are read
/// as proposed, and what it breaks is measured from the tree it is made on.
#[test]
fn a_proposal_answers_for_the_citations_it_breaks_and_repairs() {
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    commit_all(root);
    write_doc(root, "docs/new.md", "---\nid: adr-new\n---\n# New\n");
    write_doc(root, "src/lib.rs", "// docs/new.md\n");
    let check = |args: &[&str], stdin: &str| {
        let mut command = nodex(root);
        command
            .arg("check")
            .args(args)
            .write_stdin(stdin.to_string());
        run_envelope(&mut command)
    };
    assert_eq!(
        broken(&check(&["--remove", "docs/new.md"], "")["data"]),
        ["src/lib.rs:1 docs/new.md"],
        "the baseline never held it"
    );
    let repaired = ["--remove", "docs/new.md", "--content", "src/lib.rs=-"];
    let repaired = check(&repaired, "// gone\n");
    assert!(broken(&repaired["data"]).is_empty(), "{repaired}");
    let both = ["--remove", "docs/new.md", "--remove", "src/lib.rs"];
    assert!(broken(&check(&both, "")["data"]).is_empty());

    // A name inside a longer one that still stands is not what was written.
    write_doc(root, "docs/plan.md", "---\nid: Plan\n---\n# P\n");
    write_doc(root, "docs/big.md", "---\nid: Big Plan\n---\n# B\n");
    write_doc(root, "src/lib.rs", "// Big Plan\n");
    assert!(broken(&check(&["--remove", "docs/plan.md"], "")["data"]).is_empty());

    // The moved document is no file beside the graph, at either end.
    write_doc(
        root,
        "nodex.toml",
        &format!(
            "{}[rules.severity]\nremoved_citation = \"error\"\n",
            CONFIG.replace("src/**", "**/*.md")
        ),
    );
    write_doc(root, "docs/c.md", "---\nid: adr-c\n---\ndocs/c.md\n");
    let moved = run_envelope(nodex(root).args(["rename", "docs/c.md", "docs/deep/c.md"]));
    assert_eq!(moved["ok"], true, "{moved}");
}

#[cfg(unix)]
#[test]
fn a_citing_file_is_read_once_whatever_links_lead_to_it() {
    use std::os::unix::fs::symlink;
    let tmp = scratch();
    let root = tmp.path();
    project(root);
    let named = CONFIG.replace("\"AGENTS.md\"", "\"*.md\", \".claude/**\"");
    write_doc(root, "nodex.toml", &named);
    write_doc(root, "shared/notes.txt", "adr-c\n");
    write_doc(root, ".claude/latin.txt", "");
    std::fs::write(root.join(".claude/latin.txt"), b"caf\xe9 docs/c.md\n").unwrap();
    std::fs::write(root.join(".claude/binary"), b"\0docs/c.md\n").unwrap();
    symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    symlink("../docs/b.md", root.join(".claude/b.md")).unwrap();
    symlink("../shared", root.join(".claude/shared")).unwrap();
    symlink("../docs", root.join(".claude/docs")).unwrap();
    let outside = scratch();
    write_doc(outside.path(), "notes.txt", "adr-c\n");
    symlink(outside.path(), root.join(".claude/outside")).unwrap();

    let cited = |id: &str| run_envelope(nodex(root).args(["query", "backlinks", id]));
    assert_eq!(sites(&cited("adr-b")["data"]["citations"]), ["AGENTS.md:1"]);
    let c = cited("adr-c");
    assert_eq!(
        sites(&c["data"]["citations"]),
        [".claude/latin.txt:1", ".claude/shared/notes.txt:1"]
    );
    let warnings = c["warnings"].to_string();
    assert!(warnings.contains("(.claude/outside)"), "{warnings}");
    let nodes = run_envelope(nodex(root).args(["query", "nodes"]));
    assert_eq!(nodes["warnings"], Value::Null, "it lists documents alone");

    // What a proposal says of a file, it says of every link to it.
    write_doc(root, "docs/b.md", "---\nid: adr-b\n---\ndocs/b.md\n");
    let removal = |edit: &str| {
        let mut command = nodex(root);
        command.args(["check", "--remove", "docs/b.md", "--content", edit]);
        run_json(command.write_stdin("nothing\n"))
    };
    assert!(broken(&removal("AGENTS.md=-")).is_empty());
    assert!(broken(&removal("CLAUDE.md=-")).is_empty());
}
