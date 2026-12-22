use assert_cmd::Command;
use serde_json::Value;
use std::path::Path;
use tempfile::TempDir;

const CONFIG: &str = r#"
[kinds]
allowed = ["generic", "record"]
[statuses]
allowed = ["draft", "sealed"]
terminal = ["sealed"]
[detection]
orphan_ok_kinds = ["generic", "record"]
[rules]
immutable_baseline = "HEAD"
[[rules.body_immutable]]
name = "record"
trigger = "creation"
kinds = ["record"]
mode = "frozen"
"#;

fn git(root: &Path, args: &[&str]) {
    let result = nodex_core::git::command(root)
        .unwrap()
        .args(["-c", "core.hooksPath=", "-c", "commit.gpgsign=false"])
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn write(root: &Path, name: &str, content: &str) {
    std::fs::write(root.join(name), content).unwrap();
}

fn record(body: &str) -> String {
    format!("---\nid: record\nkind: record\nstatus: draft\n---\n{body}")
}

fn commit(root: &Path) {
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "fixture"]);
}

fn project(config: &str, body: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "nodex.toml", config);
    write(dir.path(), ".gitignore", "_index/\n");
    write(dir.path(), "record.md", &record(body));
    git(dir.path(), &["init", "-q"]);
    commit(dir.path());
    dir
}

fn run(root: &Path, args: &[&str], content: Option<String>, code: i32) -> Value {
    let mut command = Command::cargo_bin("nodex").unwrap();
    command.arg("-C").arg(root).args(args);
    if let Some(content) = content {
        command.write_stdin(content);
    }
    let result = command.assert().code(code);
    let envelope: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    envelope["data"].clone()
}

fn issues(root: &Path) -> Value {
    run(root, &["build"], None, 0);
    run(root, &["query", "issues"], None, 0)
}

/// How the locks hold the citation of `target`, one entry per occurrence.
fn protection(report: &Value, target: &str) -> Vec<String> {
    report["unresolved_edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| edge["raw_target"] == target)
        .unwrap()["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["protection"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn an_appended_occurrence_does_not_inherit_the_protection_of_a_committed_one() {
    let config = CONFIG.replace("frozen", "append_only");
    let dir = project(&config, "[original](same.md)\n[other](old.md)\n");
    write(
        dir.path(),
        "record.md",
        &record("[original](same.md)\n[other](old.md)\n\n[again](same.md)\n"),
    );
    let report = issues(dir.path());
    assert_eq!(protection(&report, "same.md"), ["protected", "unprotected"]);
    assert_eq!(protection(&report, "old.md"), ["protected"]);
}

/// A citation is protected by its place in the committed body, so a field
/// added above the body moves it down the file without moving it out.
#[test]
fn a_committed_citation_stays_protected_below_a_grown_frontmatter() {
    let dir = project(
        &CONFIG.replace("frozen", "append_only"),
        "[original](same.md)\n",
    );
    let root = dir.path();
    write(
        root,
        "record.md",
        "---\nid: record\nkind: record\nstatus: draft\nowner: team\n---\n[original](same.md)\n[again](same.md)\n",
    );
    let report = issues(root);
    let same = report["unresolved_edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["raw_target"] == "same.md")
        .unwrap();
    let sources: Vec<(u64, &str)> = same["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| {
            (
                source["reference"]["location"]["start_line"]
                    .as_u64()
                    .unwrap(),
                source["protection"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(sources, [(7, "protected"), (8, "unprotected")]);
}

#[test]
fn a_link_an_appended_line_completes_is_a_new_citation() {
    let config = CONFIG.replace("frozen", "append_only");
    for (before, after) in [
        ("[label][key]\n", "[label][key]\n\n[key]: missing.md\n"),
        ("[label](\n", "[label](\nmissing.md)\n"),
    ] {
        let dir = project(&config, before);
        write(dir.path(), "record.md", &record(after));
        assert_eq!(
            protection(&issues(dir.path()), "missing.md"),
            ["unprotected"]
        );
    }
}

#[test]
fn appended_superseded_citations_are_checked_even_when_a_prior_citation_is_protected() {
    let config = CONFIG.replace("frozen", "append_only");
    let dir = project(&config, "[original](old.md)\n");
    let root = dir.path();
    write(root, "old.md", "---\nid: old\nstatus: sealed\n---\nOld\n");
    write(
        root,
        "new.md",
        "---\nid: new\nstatus: draft\nsupersedes: [old]\n---\nNew\n",
    );
    commit(root);
    let text = record("[original](old.md)\n\n[again](old.md)\n");
    write(root, "record.md", &text);
    let data = run(root, &["check"], None, 0);
    assert_eq!(data["violations"].as_array().unwrap().len(), 1);
    let finding = &data["violations"][0];
    assert_eq!(finding["rule_id"], "superseded_reference");
    assert_eq!(finding["details"]["sources"][0]["protection"], "protected");
    assert_eq!(
        finding["details"]["sources"][1]["protection"],
        "unprotected"
    );
}

#[test]
fn a_missing_baseline_leaves_protection_unknown_and_a_lock_that_just_armed_protects_nothing() {
    let unanchored = CONFIG.replace("immutable_baseline = \"HEAD\"", "");
    let dir = project(&unanchored, "[missing](missing.md)\n");
    assert_eq!(protection(&issues(dir.path()), "missing.md"), ["unknown"]);

    let on_status = CONFIG.replace(
        "trigger = \"creation\"",
        "trigger = \"status\"\nstatuses = [\"sealed\"]",
    );
    let dir = project(&on_status, "[missing](missing.md)\n");
    write(
        dir.path(),
        "record.md",
        &record("[missing](missing.md)\n").replace("status: draft", "status: sealed"),
    );
    assert_eq!(
        protection(&issues(dir.path()), "missing.md"),
        ["unprotected"]
    );
}

#[test]
fn a_step_protects_a_record_created_after_the_baseline_and_a_snapshot_does_not() {
    let steps = CONFIG.replace(
        "immutable_baseline = \"HEAD\"",
        "immutable_baseline = \"anchor\"",
    );
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, "nodex.toml", &steps);
    write(root, ".gitignore", "_index/\n");
    write(root, "index.md", "Index\n");
    commit(root);
    git(root, &["tag", "anchor"]);
    write(root, "record.md", &record("[missing](missing.md)\n"));
    commit(root);
    assert_eq!(protection(&issues(root), "missing.md"), ["protected"]);

    let snapshot = steps.replace("[rules]", "[rules]\nimmutable_history = \"snapshot\"");
    write(root, "nodex.toml", &snapshot);
    assert_eq!(protection(&issues(root), "missing.md"), ["unprotected"]);
}

#[test]
fn a_frontmatter_citation_is_protected_by_the_lock_on_its_own_field() {
    let config = format!(
        r#"{CONFIG}
[[parser.frontmatter_relations]]
field = "sources"
relation = "derived_from"
retarget = "keep"
[[rules.frontmatter_immutable]]
name = "sources"
trigger = "creation"
fields = ["sources"]
"#
    );
    let dir = project(&config, "Body\n");
    let text = record("Body\n").replace(
        "status: draft",
        "status: draft\nsources: [missing-source]\nrelated: [missing-related]",
    );
    write(dir.path(), "record.md", &text);
    commit(dir.path());
    let report = issues(dir.path());
    assert_eq!(protection(&report, "missing-source"), ["protected"]);
    assert_eq!(protection(&report, "missing-related"), ["unprotected"]);
}
