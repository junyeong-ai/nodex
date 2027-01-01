//! Configuration refused at load.

use crate::support::{init_project, nodex, scratch, write_doc};
use serde_json::Value;
use std::fs;

#[test]
fn detection_orphan_ok_kinds_typo_rejected_at_load() {
    let tmp = scratch();
    fs::write(
        tmp.path().join("nodex.toml"),
        r#"
[scope]
include = ["docs/**/*.md"]

[kinds]
allowed = ["generic", "skill"]

[detection]
orphan_ok_kinds = ["skll"]
"#,
    )
    .unwrap();
    let assert = nodex(tmp.path())
        .args(["query", "orphans"])
        .assert()
        .failure();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    let parsed: Value = serde_json::from_str(&stdout).expect("error envelope");
    let msg = parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        msg.contains("orphan_ok_kinds") && msg.contains("\"skll\""),
        "expected typo to surface at load, got: {msg}"
    );
}

/// A field name a document cannot spell is a config no document could ever
/// satisfy, so it is refused where the operator can fix it.
#[test]
fn a_declared_field_must_be_a_key_a_document_can_spell() {
    let tmp = scratch();
    let root = tmp.path();
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\n[kinds]\nallowed = [\"generic\"]\n\
         [schema]\nrequired = [\"bad: key\"]\n",
    )
    .unwrap();
    write_doc(root, "docs/bare.md", "# Bare\n");
    let output = nodex(root).arg("check").output().expect("ran");
    assert_eq!(output.status.code(), Some(2));
    let env: Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("json");
    assert_eq!(
        env.pointer("/error/code").and_then(Value::as_str),
        Some("CONFIG_ERROR")
    );
    assert!(
        env.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("bad: key")
    );
}

#[test]
fn link_pattern_naming_covers_is_rejected_at_load() {
    // `covers` is the built-in path-only coverage relation, fed
    // exclusively by the frontmatter `covers:` field. A body link
    // pattern naming it would silently attach path-only resolution to
    // a user-chosen relation name, so the config is refused before any
    // command runs — with the remediation naming the frontmatter field.
    let tmp = scratch();
    fs::write(
        tmp.path().join("nodex.toml"),
        "[kinds]\nallowed = [\"generic\"]\n\
         [parser]\nwikilink_enabled = true\n\
         [[parser.link_patterns]]\npattern = '@covers (\\S+)'\nrelation = \"covers\"\n\
         [[identity.id_rules]]\nkind = \"*\"\ntemplate = \"{kind}-{stem}\"\n",
    )
    .unwrap();
    let output = nodex(tmp.path()).arg("build").output().expect("ran");
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).expect("JSON");
    assert_eq!(parsed.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(
        parsed.pointer("/error/code").and_then(Value::as_str),
        Some("CONFIG_ERROR")
    );
    let msg = parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        msg.contains("parser.link_patterns[0]"),
        "error names the offending block: {msg}"
    );
    assert!(
        msg.contains("frontmatter covers: field"),
        "remediation names the frontmatter field: {msg}"
    );
}

#[test]
fn kinds_allowed_empty_rejected_at_load() {
    let tmp = scratch();
    fs::write(tmp.path().join("nodex.toml"), "[kinds]\nallowed = []\n").unwrap();
    let output = nodex(tmp.path()).arg("build").output().expect("ran");
    assert!(!output.status.success());
    let parsed: Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("JSON");
    assert_eq!(
        parsed.pointer("/error/code").and_then(Value::as_str),
        Some("CONFIG_ERROR")
    );
}

#[test]
fn huge_stale_days_does_not_panic() {
    let tmp = scratch();
    fs::write(
        tmp.path().join("nodex.toml"),
        r#"
[detection]
stale_days = 4294967295
orphan_grace_days = 4294967295
"#,
    )
    .unwrap();
    write_doc(
        tmp.path(),
        "docs/a.md",
        "---\nid: a\ntitle: A\nkind: generic\nstatus: active\nreviewed: 2020-01-01\n---\n# A\n",
    );
    // Pathological `stale_days` values must not panic in date arithmetic.
    nodex(tmp.path()).arg("check").assert().success();
    nodex(tmp.path())
        .args(["query", "stale"])
        .assert()
        .success();
    nodex(tmp.path())
        .args(["query", "orphans"])
        .assert()
        .success();
}

#[test]
fn invalid_naming_rule_rejected_at_config_load() {
    let tmp = scratch();
    // Invalid regex — should fail fast at Config::validate.
    fs::write(
        tmp.path().join("nodex.toml"),
        r#"
[[rules.naming]]
glob = "docs/**/*.md"
pattern = "[invalid("
"#,
    )
    .unwrap();
    let output = nodex(tmp.path()).arg("build").output().expect("ran");
    assert!(!output.status.success());
    let parsed: Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("JSON");
    assert_eq!(
        parsed.pointer("/error/code").and_then(Value::as_str),
        Some("CONFIG_ERROR")
    );
    assert!(
        parsed
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("rules.naming"),
        "error message should identify which rule failed"
    );
}

#[test]
fn empty_acyclic_relations_rejected_at_load() {
    let tmp = scratch();
    init_project(tmp.path());
    let path = tmp.path().join("nodex.toml");
    let content = fs::read_to_string(&path).expect("nodex.toml").replace(
        "immutable_baseline = \"HEAD\"",
        "immutable_baseline = \"HEAD\"\nacyclic_relations = []",
    );
    fs::write(&path, content).expect("nodex.toml writable");
    let output = nodex(tmp.path()).arg("build").output().expect("ran");
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(2), "config error exits 2");
    let parsed: Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("JSON");
    assert_eq!(
        parsed.pointer("/error/code").and_then(Value::as_str),
        Some("CONFIG_ERROR")
    );
}

/// Every answer depends on the configuration, so none is given on a guessed
/// one: under defaults a gate passes and a lock holds nothing.
#[test]
fn a_directory_without_a_nodex_toml_is_refused_and_told_where_the_project_is() {
    let tmp = scratch();
    let root = tmp.path().canonicalize().unwrap();
    let message = |dir: &std::path::Path| {
        let output = nodex(dir).arg("check").output().expect("ran");
        assert_eq!(output.status.code(), Some(2));
        let envelope: Value = serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(envelope["error"]["code"], "CONFIG_ERROR");
        envelope["error"]["message"].as_str().unwrap().to_string()
    };
    let below = root.join("docs/deep");
    fs::create_dir_all(&below).unwrap();
    assert!(message(&below).contains("nodex init"));

    init_project(&root);
    assert!(message(&below).contains(&format!("-C {root:?}")));

    #[cfg(unix)]
    {
        fs::remove_file(root.join("nodex.toml")).unwrap();
        std::os::unix::fs::symlink("gone.toml", root.join("nodex.toml")).unwrap();
        assert!(message(&root).contains("link to a file that is not there"));
    }
}

/// A ref or an index without the file is no project to compare, which says
/// nothing of the working tree's own.
#[test]
fn a_ref_or_an_index_without_a_nodex_toml_is_named() {
    let tmp = scratch();
    let root = tmp.path();
    let git = crate::support::git_runner(root);
    git(&["init", "-q", "-b", "main"]);
    init_project(root);
    write_doc(root, "docs/a.md", "# A\n");
    git(&["add", "docs"]);
    git(&["commit", "-qm", "a"]);
    for (args, named) in [
        (
            &["check", "--staged"][..],
            "the index records no nodex.toml",
        ),
        (&["diff", "HEAD", "HEAD"][..], "HEAD records no nodex.toml"),
        (
            &["impact", "HEAD", "HEAD"][..],
            "HEAD records no nodex.toml",
        ),
    ] {
        let output = nodex(root).args(args).output().expect("ran");
        let envelope: Value = serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(envelope["error"]["code"], "CONFIG_ERROR", "{envelope}");
        let message = envelope["error"]["message"].as_str().unwrap();
        assert!(message.contains(named), "{message}");
    }
}
