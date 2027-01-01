//! `diff` and `impact`.

use crate::support::{
    envelope_of, error_code, git_runner, init_project, nodex, run_envelope, run_json, scratch,
    walk_entries, write_doc,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

#[test]
fn diff_outside_git_work_tree_errors_cleanly() {
    let tmp = scratch();
    init_project(tmp.path());
    let output = nodex(tmp.path())
        .args(["diff", "HEAD~1", "HEAD"])
        .output()
        .expect("ran");
    // Not a git work tree → GIT_ERROR with exit 2 (semantically distinct
    // from CONFIG_ERROR, which is reserved for `nodex.toml` problems).
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let envelope: Value = serde_json::from_str(stdout.trim()).expect("json envelope");
    assert_eq!(
        envelope.pointer("/error/code").and_then(Value::as_str),
        Some("GIT_ERROR")
    );
}

#[test]
fn a_diff_refused_for_its_before_ref_leaves_the_project_untouched() {
    let tmp = scratch();
    let root = tmp.path();
    init_project(root);
    let git = git_runner(root);
    git(&["init", "-q"]);
    write_doc(
        root,
        "docs/a.md",
        "---\nid: generic-a\ntitle: A\nkind: generic\nstatus: active\n---\n# A\n",
    );
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "first"]);
    let entries = || -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> = walk_entries(root)
            .into_iter()
            .filter(|p| !p.starts_with(root.join(".git")))
            .collect();
        entries.sort();
        entries
    };
    let before = entries();

    let output = nodex(root)
        .args(["diff", "no-such-ref", "HEAD"])
        .output()
        .expect("ran");
    assert_eq!(output.status.code(), Some(2));
    let envelope: Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("json");
    assert_eq!(
        envelope.pointer("/error/code").and_then(Value::as_str),
        Some("GIT_ERROR")
    );
    assert_eq!(
        entries(),
        before,
        "a refused diff writes nothing into the project"
    );
}

/// `impact` graphs both refs under the after ref's config, so that config is
/// the vocabulary `--relations` names, whatever the working tree declares.
#[test]
fn impact_relations_are_the_after_refs_vocabulary() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    git(&["init", "-q"]);
    let plain = "[scope]\ninclude = [\"docs/**/*.md\"]\n";
    let declaring = format!(
        "{plain}[[parser.link_patterns]]\npattern = \"DEP:([a-z]+)\"\nrelation = \"depends_on\"\n"
    );
    fs::write(root.join("nodex.toml"), plain).unwrap();
    write_doc(root, "docs/a.md", "---\nid: a\ntitle: A\n---\n# A\n");
    write_doc(root, "docs/b.md", "---\nid: b\ntitle: B\n---\n# B\n");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "plain"]);
    fs::write(root.join("nodex.toml"), &declaring).unwrap();
    write_doc(root, "docs/b.md", "---\nid: b\ntitle: B\n---\n# B\nDEP:a\n");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "declared"]);

    fs::write(root.join("nodex.toml"), plain).unwrap();
    let env =
        run_envelope(nodex(root).args(["impact", "HEAD~1", "HEAD", "--relations", "depends_on"]));
    let added = env
        .pointer("/data/diff/added_edges")
        .and_then(Value::as_array)
        .expect("added_edges");
    assert!(
        added.iter().any(|e| e["relation"] == "depends_on"),
        "the relation the after ref declares is walked: {added:?}"
    );

    fs::write(root.join("nodex.toml"), &declaring).unwrap();
    assert_eq!(
        error_code(nodex(root).args(["impact", "HEAD", "HEAD~1", "--relations", "depends_on"])),
        "INVALID_ARGUMENT",
        "a relation only the working tree declares names no edge of either graph"
    );
}

/// A review list names what references the changed record; how far beyond
/// that to walk is asked for, because a hub's closure over citations reaches
/// most of a corpus.
#[test]
fn impact_names_direct_dependents_unless_asked_for_more_hops() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    git(&["init", "-q"]);
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n",
    )
    .unwrap();
    write_doc(root, "docs/a.md", "---\nid: a\ntitle: A\n---\n# A\n");
    write_doc(
        root,
        "docs/b.md",
        "---\nid: b\ntitle: B\n---\n# B\n[a](a.md)\n",
    );
    write_doc(
        root,
        "docs/c.md",
        "---\nid: c\ntitle: C\n---\n# C\n[b](b.md)\n",
    );
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    write_doc(
        root,
        "docs/a.md",
        "---\nid: a\ntitle: A revised\n---\n# A\n",
    );
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "revise a"]);

    let dependents_of_a = |extra: &[&str]| -> Vec<String> {
        let data = run_json(nodex(root).args(["impact", "HEAD~1", "HEAD"]).args(extra));
        data["impacted"]
            .as_array()
            .expect("impacted")
            .iter()
            .find(|entry| entry["id"] == "a")
            .expect("a is impacted")["dependents"]
            .as_array()
            .expect("dependents")
            .iter()
            .map(|d| d["id"].as_str().expect("id").to_owned())
            .collect()
    };
    assert_eq!(dependents_of_a(&[]), ["b"]);
    assert_eq!(dependents_of_a(&["--depth", "2"]), ["b", "c"]);
}

#[test]
fn diff_reports_an_added_document_and_a_changed_text() {
    let tmp = scratch();
    let root = tmp.path();
    init_project(root);

    // Initialise a real git repo so worktree add works.
    let git = git_runner(root);
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "commit.gpgsign", "false"]);

    write_doc(
        root,
        "docs/a.md",
        "---\nid: doc-a\ntitle: A\nkind: generic\nstatus: active\n---\n# A\n",
    );
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "first"]);

    write_doc(
        root,
        "docs/b.md",
        "---\nid: doc-b\ntitle: B\nkind: generic\nstatus: active\n---\n# B\n",
    );
    write_doc(
        root,
        "docs/a.md",
        "---\nid: doc-a\ntitle: A\nkind: generic\nstatus: active\n---\n# A\n\nReworded.\n",
    );
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "add b"]);

    let data = run_json(nodex(root).args(["diff", "HEAD~1", "HEAD"]));
    let added: Vec<&str> = data
        .get("added_nodes")
        .and_then(Value::as_array)
        .expect("added_nodes")
        .iter()
        .filter_map(|n| n.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(added, vec!["doc-b"]);
    assert_eq!(data["body_changes"], serde_json::json!([{ "id": "doc-a" }]));
}

/// Every way a branch breaks a reference, each in a file the break is not in:
/// a guide moved with its relative link left as it was, a file a document
/// `covers`, one outside the scope a document links to, and a document that
/// code cites. What `main` did after the two parted is neither read as undone
/// nor blamed on the branch.
#[test]
fn what_a_branch_broke_is_one_answer_from_where_it_left() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    git(&["init", "-q", "-b", "main"]);
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n\
         [citations]\ninclude = [\"src/**\"]\n\
         [[identity.id_rules]]\nkind = \"*\"\ntemplate = \"{stem}\"\n",
    )
    .unwrap();
    write_doc(root, "docs/api.md", "# API\n");
    write_doc(root, "docs/setup.md", "# Setup\n\n[api](api.md)\n");
    write_doc(root, "docs/gone.md", "# Gone\n");
    write_doc(
        root,
        "docs/auth.md",
        "---\ncovers: [src/auth.rs]\n---\n[notes](../NOTES.md) [broken](nowhere.md)\n",
    );
    write_doc(root, "docs/index.md", "[gone](gone.md)\n");
    write_doc(root, "docs/top.md", "[index](index.md)\n");
    write_doc(root, "NOTES.md", "notes\n");
    write_doc(root, "src/auth.rs", "// auth\n");
    write_doc(root, "src/main.rs", "// see docs/gone.md\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    let fork = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();

    git(&["switch", "-qc", "branch"]);
    fs::create_dir(root.join("docs/sub")).unwrap();
    git(&["mv", "docs/setup.md", "docs/sub/setup.md"]);
    git(&["rm", "-q", "NOTES.md", "src/auth.rs", "docs/gone.md"]);
    git(&["commit", "-qm", "branch"]);
    git(&["switch", "-q", "main"]);
    write_doc(root, "docs/later.md", "# Later\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "main moved on"]);
    git(&["switch", "-q", "branch"]);

    let broken = |rows: &Value| -> Vec<(String, String)> {
        let mut named: Vec<(String, String)> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                let rule = row["rule_id"].as_str().unwrap();
                rule == "unresolved_reference" || rule == "removed_citation"
            })
            .map(|row| {
                let text = |key: &str| row["details"][key].as_str().map(str::to_string);
                (
                    row["path"].as_str().unwrap().to_string(),
                    text("raw_target").or_else(|| text("cites")).unwrap(),
                )
            })
            .collect();
        named.sort();
        named
    };
    let impact = run_json(nodex(root).args(["impact", "main", "HEAD"]));
    let named = broken(&impact["broken"]);
    assert_eq!(
        named
            .iter()
            .map(|(path, to)| (path.as_str(), to.as_str()))
            .collect::<Vec<_>>(),
        [
            ("docs/auth.md", "../NOTES.md"),
            ("docs/auth.md", "src/auth.rs"),
            ("docs/index.md", "gone.md"),
            ("docs/sub/setup.md", "api.md"),
            ("src/main.rs", "docs/gone.md"),
        ]
    );
    for args in [
        &["check", "--since", "main"][..],
        &["check", "--since", "main", "--introduced"][..],
    ] {
        assert_eq!(
            broken(&run_json(nodex(root).args(args))["violations"]),
            named,
            "{args:?}"
        );
    }

    assert_eq!(impact["before"], fork.trim());
    assert!(
        !impact["diff"]["removed_nodes"]
            .to_string()
            .contains("later")
    );
    let impacted: Vec<(&str, &str)> = impact["impacted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["id"].as_str().unwrap(),
                entry["change"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(impacted, [("gone", "removed")], "{impact}");

    let merged = run_envelope(nodex(root).args(["impact", "HEAD", "main~1"]));
    assert_eq!(merged["warnings"][0]["code"], "change_start", "{merged}");
}

/// A change holds every line it is made on: while a merge is under way, what
/// the merged line already shares with the ref is no part of it. A file removed
/// under a directory breaks what covers the directory, and not a reference that
/// only shares its name.
#[test]
fn a_change_answers_for_no_error_the_ref_already_had() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    git(&["init", "-q", "-b", "main"]);
    init_project(root);
    write_doc(
        root,
        "docs/a.md",
        "---\nid: a\nimplements: [auth]\ncovers: [auth]\n---\n# A\n",
    );
    write_doc(root, "auth/login.rs", "");
    write_doc(root, "auth/token.rs", "");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    git(&["branch", "ours"]);
    write_doc(root, "docs/b.md", "---\nid: b\n---\n[gone](gone.md)\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "an error on main"]);
    git(&["branch", "theirs"]);
    git(&["commit", "-q", "--allow-empty", "-m", "later on main"]);
    git(&["switch", "-q", "ours"]);
    git(&["rm", "-q", "auth/login.rs"]);
    git(&["commit", "-qm", "ours"]);
    git(&["merge", "-q", "--no-ff", "--no-commit", "theirs"]);

    let errors = |args: &[&str]| -> Vec<String> {
        let check = envelope_of(
            nodex(root)
                .args(["check", "--severity", "error"])
                .args(args),
        );
        (check["data"]["violations"].as_array().unwrap().iter())
            .map(|violation| {
                let details = &violation["details"];
                format!("{} {}", details["relation"], details["raw_target"])
            })
            .collect()
    };
    for args in [
        &["--since", "main"][..],
        &["--since", "main", "--introduced"],
        &["--since", "main", "--staged"],
    ] {
        assert!(errors(args).is_empty(), "{args:?}: {:?}", errors(args));
    }
    git(&["rm", "-q", "auth/token.rs"]);
    assert_eq!(errors(&["--since", "main"]), ["\"covers\" \"auth\""]);
}

/// A clone too shallow to hold where the two parted compares them as they
/// stand, and says so. One cut at the commit that merges the two holds neither
/// line, and its own record says which commit it was made on.
#[test]
fn a_clone_that_cannot_say_where_a_branch_left_says_so() {
    let tmp = scratch();
    let origin = tmp.path().join("origin");
    fs::create_dir(&origin).unwrap();
    let git = git_runner(&origin);
    git(&["init", "-q", "-b", "main"]);
    init_project(&origin);
    write_doc(&origin, "docs/a.md", "# A\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    git(&["switch", "-qc", "branch"]);
    write_doc(&origin, "docs/b.md", "# B\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "branch"]);
    git(&["switch", "-q", "main"]);
    write_doc(&origin, "docs/c.md", "# C\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "main"]);

    let clone = tmp.path().join("clone");
    let url = format!("file://{}", origin.display());
    git_runner(tmp.path())(&[
        "clone",
        "-q",
        "--depth=1",
        "--no-single-branch",
        "-b",
        "branch",
        &url,
        "clone",
    ]);
    let compared = run_envelope(nodex(&clone).args(["impact", "origin/main", "HEAD"]));
    assert_eq!(
        compared["warnings"][0]["code"], "change_start",
        "{compared}"
    );
    assert!(
        compared["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("shallow")
    );

    git(&["merge", "-q", "--no-ff", "-m", "merged", "branch"]);
    git(&["tag", "merged"]);
    let pull = tmp.path().join("pull");
    git_runner(tmp.path())(&["clone", "-q", "--depth=1", "-b", "merged", &url, "pull"]);
    let ours = String::from_utf8(git(&["rev-parse", "merged^1"]).stdout).unwrap();
    git_runner(&pull)(&["fetch", "-q", "--depth=1", "origin", ours.trim()]);
    let compared = run_envelope(nodex(&pull).args(["impact", ours.trim(), "HEAD"]));
    assert_eq!(compared["warnings"], Value::Null, "{compared}");
}

/// A supersession cycle an earlier commit holds cannot be corrected there, so
/// it does not refuse a comparison that starts from it: the repair would be
/// what it refuses. Where it is the later side's, the error names that side.
#[test]
fn a_cycle_in_the_past_does_not_refuse_its_repair() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    write_doc(
        root,
        "nodex.toml",
        "[scope]\ninclude = [\"docs/**/*.md\"]\n\
         [[rules.body_immutable]]\nname = \"b\"\nmode = \"frozen\"\ntrigger = \"creation\"\n",
    );
    write_doc(root, "docs/a.md", "---\nid: a\nsupersedes: b\n---\n# A\n");
    write_doc(root, "docs/b.md", "---\nid: b\nsupersedes: a\n---\n# B\n");
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "a cycle"]);
    write_doc(root, "docs/b.md", "---\nid: b\n---\n# B\n");
    git(&["commit", "-qam", "repaired"]);

    for args in [
        &["diff", "HEAD~1", "HEAD"][..],
        &["impact", "HEAD~1", "HEAD"],
        &["check", "--since", "HEAD~1"],
        &["check", "--since", "HEAD~1", "--introduced"],
        &["check", "--baseline", "HEAD~1"],
        &[
            "rename",
            "docs/b.md",
            "docs/c.md",
            "--dry-run",
            "--baseline",
            "HEAD~1",
        ],
    ] {
        nodex(root).args(args).assert().success();
    }
    let refused = envelope_of(nodex(root).args(["diff", "HEAD", "HEAD~1"]));
    assert_eq!(refused["error"]["code"], "CYCLE_DETECTED", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("HEAD~1"),
        "{refused}"
    );
}
