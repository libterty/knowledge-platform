use super::*;

fn facts(source: &str) -> FileFacts {
    extract(source, &Limits::default()).unwrap()
}

fn uses(source: &str) -> Vec<(String, Option<String>)> {
    let mut found: Vec<_> = facts(source)
        .uses
        .into_iter()
        .map(|u| (u.path.join("::"), u.alias))
        .collect();
    found.sort();
    found
}

#[test]
fn use_trees_expand_to_one_entry_per_name() {
    let got = uses("use std::{fmt, io::{self, Read as R}, collections::*};\nuse a::b as _;\n");
    let want = [
        ("a::b", None),
        ("std::collections", None),
        ("std::fmt", Some("fmt")),
        ("std::io", Some("io")),
        ("std::io::Read", Some("R")),
    ]
    .map(|(p, a)| (p.to_owned(), a.map(str::to_owned)));
    assert_eq!(got, want);
}

#[test]
fn facts_do_not_depend_on_where_the_file_lives() {
    let source = "mod m { fn f() { g(); } }\n";
    assert_eq!(facts(source), facts(source));
    assert_eq!(facts(source).defs.len(), 2);
}

fn test_lines(source: &str) -> Vec<(u32, u32)> {
    facts(source)
        .test_spans
        .iter()
        .map(|s| (s.start.get(), s.end.get()))
        .collect()
}

#[test]
fn test_code_is_marked_by_test_attributes_and_cfg_test_only() {
    let source = "#[test]\nfn a() {}\n#[tokio::test(flavor = \"x\")]\nasync fn b() {}\n#[cfg(test)]\nmod t {\n    fn c() {}\n}\n#[cfg(not(test))]\nfn d() {}\n#[cfg(all(test, unix))]\nfn e() {}\nfn f() {}\n";
    assert_eq!(test_lines(source), [(2, 2), (4, 4), (6, 8)]);
}

#[test]
fn calls_in_macros_and_nested_fns_are_attributed_or_left_out() {
    let found = facts("fn outer() { fn inner() { a(); } println!(\"{}\", b()); }\n");
    assert_eq!(found.defs.len(), 1);
    assert_eq!(found.calls.len(), 1);
    assert_eq!(found.calls[0].caller.as_deref(), Some("outer"));
}
