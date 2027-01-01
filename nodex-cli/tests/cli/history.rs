use super::support::*;
use serde_json::{Value, json};
use std::fs;

/// Each document — an id at a path — the project no longer holds is named as
/// a revision that held it reads, with how it left: a commit removed it, the
/// work tree removed it, or nothing did because its id changed in place,
/// committed or not. A path another document took again still names the one
/// that left it. The listing of what is gone holds only what was removed:
/// not an id changed in place, nor one that moved and is still present; an
/// id no document held has no history.
#[test]
fn history_names_what_the_project_no_longer_holds_and_how_it_left() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n",
    )
    .unwrap();
    let doc = |id: &str| format!("---\nid: {id}\ntitle: T\n---\n# T\n");
    let gone = doc("gone");
    for (path, id) in [
        ("gone", "gone"),
        ("kept", "kept"),
        ("leaving", "leaving"),
        ("plan", "first-plan"),
        ("named", "old-name"),
    ] {
        write_doc(root, &format!("docs/{path}.md"), &doc(id));
    }
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "add all"]);
    git(&["rm", "-q", "docs/gone.md", "docs/plan.md"]);
    git(&["mv", "docs/kept.md", "docs/moved.md"]);
    write_doc(root, "docs/named.md", &doc("new-name"));
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "retire"]);
    write_doc(root, "docs/plan.md", &doc("second-plan"));
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "reuse plan"]);
    git(&["rm", "-q", "docs/leaving.md"]);
    write_doc(root, "docs/named.md", &doc("newest-name"));

    let left = |data: &Value| -> Vec<Value> {
        assert_eq!(
            data["total"],
            data["items"].as_array().expect("items").len()
        );
        data["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|entry| {
                json!({
                    "id": entry["id"],
                    "path": entry["path"],
                    "added": entry["first_added"]["subject"],
                    "removal": entry["removal"]["type"],
                    "by": entry["removal"]["commit"]["subject"],
                })
            })
            .collect()
    };
    let entry = |id: &str, path: &str, removal: &str, by: Option<&str>| json!({"id": id, "path": path, "added": "add all", "removal": removal, "by": by});

    let departed = run_json(nodex(root).arg("history"));
    assert_eq!(departed.get("present"), None);
    assert_eq!(
        left(&departed),
        [
            entry("leaving", "docs/leaving.md", "uncommitted", None),
            entry("gone", "docs/gone.md", "committed", Some("retire")),
            entry("first-plan", "docs/plan.md", "committed", Some("retire")),
        ]
    );

    let by_id = run_json(nodex(root).args(["history", "gone"]));
    assert_eq!(by_id["present"], false);
    assert_eq!(left(&by_id), left(&departed)[1..2]);
    let blob = by_id["items"][0]["blob"].as_str().expect("blob");
    let printed = git(&["cat-file", "-p", blob]);
    assert_eq!(String::from_utf8_lossy(&printed.stdout), gone);
    assert_eq!(by_id["items"][0]["body"], "# T\n");
    let read = nodex(root).args(["history", "gone", "--body"]).output();
    assert_eq!(read.expect("ran").stdout, b"# T\n");
    let unread = nodex(root).args(["history", "never", "--body"]).output();
    let unread = unread.expect("ran");
    assert_eq!(unread.status.code(), Some(2));
    let refused: Value = serde_json::from_slice(&unread.stdout).expect("envelope");
    assert_eq!(refused["error"]["code"], "NOT_FOUND");
    assert_eq!(departed["items"][1].get("body"), None, "a listing names");

    let reused = run_json(nodex(root).args(["history", "--path", "docs/plan.md"]));
    assert_eq!(reused["present"], true);
    assert_eq!(left(&reused), left(&departed)[2..3]);
    for (id, added) in [("old-name", Some("add all")), ("new-name", None)] {
        let renamed = run_json(nodex(root).args(["history", id]));
        assert_eq!(
            left(&renamed),
            [
                json!({"id": id, "path": "docs/named.md", "added": added, "removal": "unattributed", "by": null})
            ]
        );
    }

    let moved = run_json(nodex(root).args(["history", "kept"]));
    assert_eq!(moved["present"], true);
    assert_eq!(
        left(&moved),
        [entry("kept", "docs/kept.md", "committed", Some("retire"))]
    );
    let by_path = run_json(nodex(root).args(["history", "--path", "./docs/kept.md"]));
    assert_eq!(by_path["present"], false);
    assert_eq!(left(&by_path), left(&moved));

    let never = run_json(nodex(root).args(["history", "never"]));
    assert_eq!(never, json!({"items": [], "total": 0, "present": false}));
}

/// What a document last said is what the last revision to hold it says: an
/// edit made before its id changed in place, one made on the side of a merge
/// that did not delete it, and one a merge's own resolution dropped.
#[test]
fn a_removed_document_reads_as_it_last_stood() {
    let tmp = scratch();
    let root = tmp.path();
    let git = git_runner(root);
    let commit = |subject: &str| {
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", subject]);
    };
    let write = |name: &str, id: &str, body: &str| {
        let text = format!("---\nid: {id}\ntitle: T\n---\n{body}\n");
        write_doc(root, &format!("docs/{name}.md"), &text);
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n",
    )
    .unwrap();
    for name in ["renamed", "contested", "dropped", "kept"] {
        write(name, name, "first");
    }
    commit("add all");
    git(&["switch", "-qc", "side"]);
    git(&["rm", "-q", "docs/contested.md"]);
    commit("delete one");
    git(&["switch", "-q", "main"]);
    for name in ["renamed", "contested", "dropped"] {
        write(name, name, "last");
    }
    commit("edit");
    write("renamed", "better-name", "last");
    commit("rename in place");
    git(&["merge", "-q", "--no-commit", "side"]);
    git(&["rm", "-qf", "docs/contested.md", "docs/dropped.md"]);
    commit("merge");

    for (id, by) in [
        ("renamed", None),
        ("contested", Some("delete one")),
        ("dropped", Some("merge")),
    ] {
        let found = run_json(nodex(root).args(["history", id]));
        assert_eq!(found["items"][0]["body"], "last\n", "{found}");
        assert_eq!(
            found["items"][0]["removal"]["commit"]["subject"],
            json!(by),
            "{found}"
        );
    }
    let listed = run_json(nodex(root).arg("history"));
    let listed: std::collections::BTreeMap<&str, &Value> = (listed["items"].as_array().unwrap())
        .iter()
        .map(|item| {
            let by = &item["removal"]["commit"]["subject"];
            (item["id"].as_str().unwrap(), by)
        })
        .collect();
    let named = [
        ("contested", &json!("delete one")),
        ("dropped", &json!("merge")),
    ];
    assert_eq!(listed, named.into());
}

/// A clone holding part of its history cannot say a document was never in
/// it, so it is refused rather than answered.
#[test]
fn history_refuses_a_shallow_clone() {
    let source = scratch();
    let git = git_runner(source.path());
    fs::write(
        source.path().join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n",
    )
    .unwrap();
    write_doc(source.path(), "docs/a.md", "# A\n");
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "a"]);
    write_doc(source.path(), "docs/b.md", "# B\n");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "b"]);
    let clone = scratch();
    assert!(
        git(&[
            "clone",
            "-q",
            "--no-local",
            "--depth",
            "1",
            source.path().to_str().unwrap(),
            clone.path().to_str().unwrap(),
        ])
        .status
        .success()
    );

    let refused = envelope_of(nodex(clone.path()).args(["history", "generic-docs-a"]));
    assert_eq!(refused["error"]["code"], "GIT_ERROR", "{refused}");
}
