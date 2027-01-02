//! The graph and the files: what `query` answers from, and what `status` says
//! of the `graph.json` a build wrote.

use crate::support::{error_code, init_project, nodex, run_envelope, run_json, scratch, write_doc};
use serde_json::json;
use std::fs;

#[test]
fn a_query_answers_from_the_files_whatever_the_last_build_left() {
    let tmp = scratch();
    let root = tmp.path();
    init_project(root);
    write_doc(root, "docs/a.md", "---\nid: a\nrelated: [b]\n---\nFirst\n");
    write_doc(root, "docs/b.md", "---\nid: b\n---\n");
    let backlinks = || run_json(nodex(root).args(["query", "backlinks", "b"]))["total"].clone();
    assert_eq!(backlinks(), 1);
    assert!(!root.join("_index").exists(), "a query writes nothing");

    nodex(root).arg("build").assert().success();
    write_doc(root, "docs/a.md", "---\nid: a\n---\nSecond\n");
    write_doc(root, "docs/c.md", "---\nid: c\n---\n");
    assert_eq!(backlinks(), 0);
    let body = run_json(nodex(root).args(["query", "node", "a", "--with-body"]));
    assert_eq!(body["body"], "Second\n");
    run_json(nodex(root).args(["query", "node", "c"]));
    fs::remove_file(root.join("docs/c.md")).unwrap();
    assert_eq!(
        error_code(nodex(root).args(["query", "node", "c"])),
        "NOT_FOUND"
    );

    fs::write(root.join("_index/graph.json"), "not json").unwrap();
    fs::write(root.join("_index/cache.json"), "not json").unwrap();
    assert_eq!(backlinks(), 0);
}

/// An answer that cannot hold a document says so; a project that holds two
/// documents under one id has no answer to give.
#[test]
fn a_query_names_what_its_answer_cannot_hold() {
    let tmp = scratch();
    let root = tmp.path();
    init_project(root);
    write_doc(root, "docs/a.md", "---\nid: a\n---\n");
    assert!(
        run_envelope(nodex(root).args(["query", "nodes"]))
            .get("warnings")
            .is_none()
    );

    write_doc(root, "docs/bad.md", "---\nid: [\n---\n");
    let answer = run_envelope(nodex(root).args(["query", "nodes"]));
    assert_eq!(answer["data"]["total"], 1);
    assert_eq!(answer["warnings"][0]["code"], "scope_coverage");
    assert_eq!(
        answer["warnings"][0]["details"],
        json!({"type": "unparsed_documents", "paths": ["docs/bad.md"]})
    );

    write_doc(root, "docs/bad.md", "---\nid: a\n---\n");
    assert_eq!(
        error_code(nodex(root).args(["query", "nodes"])),
        "DUPLICATE_ID"
    );
}

#[test]
fn status_walks_the_snapshot_state_ladder() {
    let tmp = scratch();
    init_project(tmp.path());
    write_doc(
        tmp.path(),
        "docs/a.md",
        "---\nid: doc-a\ntitle: A\n---\n# A\n",
    );

    // No build yet → absent, exit 0 (probe, not gate).
    let data = run_json(nodex(tmp.path()).arg("status"));
    assert_eq!(data["state"], "absent");

    nodex(tmp.path()).arg("build").assert().success();
    let data = run_json(nodex(tmp.path()).arg("status"));
    assert_eq!(data["state"], "current");
    assert!(data.get("divergence").is_none());
    assert!(data["snapshot_nodex_version"].is_string());

    // Append to an indexed doc → the content probe flags it.
    let doc = tmp.path().join("docs/a.md");
    let mut content = fs::read_to_string(&doc).unwrap();
    content.push_str("\nmore\n");
    fs::write(&doc, content).unwrap();
    let data = run_json(nodex(tmp.path()).arg("status"));
    assert_eq!(data["state"], "outdated");
    assert_eq!(data["divergence"]["changed_paths"][0], "docs/a.md");

    // Rebuild clears it; a new in-scope file is membership divergence.
    nodex(tmp.path()).arg("build").assert().success();
    write_doc(
        tmp.path(),
        "docs/b.md",
        "---\nid: doc-b\ntitle: B\n---\n# B\n",
    );
    let data = run_json(nodex(tmp.path()).arg("status"));
    assert_eq!(data["state"], "outdated");
    assert_eq!(data["divergence"]["added_paths"][0], "docs/b.md");
}

#[test]
fn status_ignores_comment_edits_but_flags_graph_shaping_config_change() {
    let tmp = scratch();
    init_project(tmp.path());
    write_doc(
        tmp.path(),
        "docs/a.md",
        "---\nid: doc-a\ntitle: A\n---\n# A\n",
    );
    nodex(tmp.path()).arg("build").assert().success();

    // A comment-only nodex.toml edit perturbs no projected config.
    let toml_path = tmp.path().join("nodex.toml");
    let mut toml = fs::read_to_string(&toml_path).unwrap();
    toml.push_str("\n# a comment changes nothing\n");
    fs::write(&toml_path, &toml).unwrap();
    let data = run_json(nodex(tmp.path()).arg("status"));
    assert_eq!(data["state"], "current");

    // A semantic identity edit reshapes the graph → config_changed.
    toml.push_str("\n[[identity.kind_rules]]\nglob = \"docs/**\"\nkind = \"guide\"\n");
    fs::write(&toml_path, &toml).unwrap();
    let data = run_json(nodex(tmp.path()).arg("status"));
    assert_eq!(data["state"], "outdated");
    assert_eq!(data["divergence"]["config_changed"], true);
}

#[test]
fn nodes_body_contains_reads_the_governed_bodies() {
    let tmp = scratch();
    let root = tmp.path();
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n\
         [statuses]\nallowed = [\"active\", \"superseded\"]\nterminal = [\"superseded\"]\n",
    )
    .unwrap();
    write_doc(
        root,
        "docs/live.md",
        "---\nid: live\nstatus: active\n---\nTraces go to LANGFUSE,\nself-hosted.\n\n> At a rate\n> limit.\n",
    );
    write_doc(
        root,
        "docs/old.md",
        "---\nid: old\nstatus: superseded\nsuperseded_by: live\n---\nlangfuse, first cut\n",
    );
    write_doc(
        root,
        "docs/tagged.md",
        "---\nid: tagged\nstatus: active\ntags: [langfuse]\n---\nNo mention here.\n",
    );
    write_doc(root, "notes/outside.md", "langfuse outside the scope\n");

    let ids = |extra: &[&str]| -> Vec<String> {
        run_json(
            nodex(root)
                .args(["query", "nodes", "--body-contains", "Langfuse"])
                .args(extra),
        )["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_owned())
            .collect()
    };
    assert_eq!(
        ids(&[]),
        ["live", "old"],
        "body text of governed documents only"
    );
    assert_eq!(ids(&["--status", "active"]), ["live"]);

    for wrapped in ["langfuse, self-hosted", "at a rate limit"] {
        let asked = ["query", "nodes", "--body-contains", wrapped];
        let found = run_json(nodex(root).args(asked));
        assert_eq!(found["items"][0]["id"], "live", "{found}");
    }

    assert_eq!(
        error_code(nodex(root).args(["query", "nodes", "--body-contains", ""])),
        "INVALID_ARGUMENT"
    );
}
