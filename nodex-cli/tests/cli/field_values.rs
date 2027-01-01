//! A value a field cannot mean is reported, whatever the field.

use crate::support::*;

use std::collections::{BTreeMap, BTreeSet};

/// The fields any text is a value of.
const FREE_TEXT: &[&str] = &["id", "owner", "tags", "title"];

/// The fields come from `export schema`, so one added to the model is held to
/// this without being listed here.
#[test]
fn every_field_reports_a_value_it_cannot_mean() {
    let tmp = scratch();
    let root = tmp.path();
    init_project(root);
    let schema = run_json(nodex(root).args(["export", "schema"]));

    let mut wrong = BTreeMap::new();
    for (field, shape) in schema["properties"].as_object().expect("published fields") {
        let mut values = vec!["{ a: b }"];
        if shape["format"] == "date" {
            values.extend(["soon", "2062-01-01"]);
        } else if shape["type"] == "boolean" {
            values.push("sometimes");
        } else if !FREE_TEXT.contains(&field.as_str()) {
            values.push("no-such-value");
        }
        for value in values {
            let path = format!("docs/{}.md", wrong.len());
            write_doc(root, &path, &format!("---\n{field}: {value}\n---\n"));
            wrong.insert(path, format!("{field}: {value}"));
        }
    }

    let checked = nodex(root)
        .args(["check", "--today", "2026-06-15"])
        .output()
        .expect("command ran");
    let checked: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
    let reported: BTreeSet<&str> = (checked["data"]["violations"].as_array().unwrap().iter())
        .filter(|finding| finding["rule_id"] != "orphan")
        .filter_map(|finding| finding["path"].as_str())
        .collect();
    wrong.retain(|path, _| !reported.contains(path.as_str()));
    assert!(wrong.is_empty(), "accepted in silence: {wrong:#?}");
}
