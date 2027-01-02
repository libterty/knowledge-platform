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
fn a_cfg_test_const_or_static_is_test_code() {
    let source = "#[cfg(test)]\nconst A: u32 = helper();\n#[cfg(test)]\nstatic B: u32 = 2;\nconst C: u32 = 3;\n";
    assert_eq!(test_lines(source), [(2, 2), (4, 4)]);
}

#[test]
fn a_definition_leads_with_the_attributes_and_docs_right_above_it() {
    let found = facts("#[a]\n/// doc\nfn f() {}\n\n#[b]\n\nfn g() {}\n");
    let leads: Vec<(u32, u32)> = found
        .defs
        .iter()
        .map(|d| (d.lead.get(), d.lines.start.get()))
        .collect();
    assert_eq!(leads, [(1, 3), (7, 7)]);
}

/// `text caller include line` of each literal.
fn literals(source: &str) -> Vec<String> {
    let found = facts(source);
    found
        .literals
        .iter()
        .map(|l| {
            format!(
                "{} {} {} {}",
                l.text,
                l.caller
                    .and_then(|id| found.callers.get(id))
                    .map_or("-", String::as_str),
                l.include,
                l.lines.start
            )
        })
        .collect()
}

#[test]
fn a_plain_or_raw_literal_is_kept_with_its_symbol_and_line() {
    let got = literals(
        "const A: &str = \"a.json\";\nimpl S {\n    fn m() {\n        f(r#\"b.json\"#);\n    }\n}\nfn g() { let _ = || \"c.json\"; }\n",
    );
    assert_eq!(
        got,
        [
            "a.json - false 1",
            "b.json S::m false 4",
            "c.json g false 7"
        ]
    );
}

#[test]
fn a_literal_with_an_escape_in_an_attribute_or_in_another_macro_is_left_out() {
    let source = "#![allow(x = \"f.json\")]\n#[doc = \"a.json\"]\nfn f() {\n    let _ = \"b\\n\";\n    let _ = b\"c.json\";\n    println!(\"d.json\");\n    let _ = vec![\"e.json\"];\n}\n";
    assert_eq!(literals(source), Vec::<String>::new());
}

#[test]
fn only_the_sole_argument_of_include_str_and_include_bytes_is_an_include() {
    let source = "fn f() {\n    let _ = include_str!(\"../a.json\");\n    let _ = std::include_bytes!(\"b.json\");\n    let _ = include_str!(concat!(\"c\", \".json\"));\n    let _ = include_str!(\"d.json\", 1);\n    let _ = include!(\"e.json\");\n}\n";
    assert_eq!(literals(source), ["../a.json f true 2", "b.json f true 3"]);
}

#[test]
fn calls_in_macros_and_nested_fns_are_attributed_or_left_out() {
    let found = facts("fn outer() { fn inner() { a(); } println!(\"{}\", b()); }\n");
    assert_eq!(found.defs.len(), 1);
    assert_eq!(found.calls.len(), 1);
    assert_eq!(found.calls[0].caller.as_deref(), Some("outer"));
}
