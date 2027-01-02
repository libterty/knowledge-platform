use super::*;
use crate::facts::ImportBinding;

fn facts(source: &str) -> FileFacts {
    extract(source, Language::TypeScript, &Limits::default()).unwrap()
}

fn callees(source: &str) -> Vec<Callee> {
    facts(source).calls.into_iter().map(|c| c.callee).collect()
}

fn path(segs: &[&str]) -> Callee {
    Callee::Path(segs.iter().map(|s| (*s).to_owned()).collect())
}

fn member(name: &str) -> Callee {
    Callee::Member {
        name: name.to_owned(),
    }
}

#[test]
fn facts_do_not_depend_on_where_the_file_lives() {
    let source = "function f() { g(); }\nfunction g() {}\n";
    assert_eq!(facts(source), facts(source));
    assert_eq!(facts(source).defs.len(), 2);
}

#[test]
fn a_callee_is_a_name_a_namespace_member_or_a_member_name() {
    let source = "import * as ns from './x';\nfunction f(o) {\n  g();\n  ns.h();\n  o.h();\n  this.h();\n  a.b.c();\n  a?.b();\n  new K();\n  (0, g)();\n  o['x']();\n  g<string>();\n}\nfunction g() {}\n";
    assert_eq!(
        callees(source),
        [
            path(&["g"]),
            path(&["ns", "h"]),
            member("h"),
            member("h"),
            member("c"),
            member("b"),
            path(&["g"]),
        ]
    );
}

#[test]
fn a_shadowed_or_ambiguous_name_becomes_a_member_call() {
    let source = "function f() {}\nfunction g(f) { f(); }\nfunction h() { f(); }\n";
    assert_eq!(callees(source), [member("f"), path(&["f"])]);
    let twice = "function f() {}\nfunction f() {}\nf();\n";
    assert_eq!(callees(twice), [member("f")]);
    let value = "const f = () => {};\nlet x = f;\nf = 3;\nf();\n";
    assert_eq!(callees(value), [member("f")]);
    let defs = facts(value).defs;
    assert!(defs.iter().all(|d| d.cfg));
}

#[test]
fn a_member_of_a_namespace_that_something_rebinds_is_a_member_call() {
    let source =
        "import * as ns from './x';\nfunction f(ns) { ns.g(); }\nfunction h() { ns.g(); }\n";
    assert_eq!(callees(source), [member("g"), path(&["ns", "g"])]);
}

#[test]
fn imports_and_exports_are_listed_by_what_they_bind() {
    let source = "import d, { a, b as c } from './x';\nimport * as n from './y';\nimport './z';\nimport type { T } from './t';\nexport { a as e, c };\nexport * from './w';\nexport { q } from './v';\nexport default function main() {}\nexport const k = 1, l = () => {};\nexport function m() {}\nconst n2 = require('./r');\n";
    let script = facts(source).script.unwrap();
    let bound: Vec<(String, ImportBinding)> = script
        .imports
        .into_iter()
        .map(|i| (i.spec, i.bound))
        .collect();
    let named = |name: &str, local: &str| ImportBinding::Named {
        name: name.to_owned(),
        local: local.to_owned(),
    };
    assert_eq!(
        bound,
        [
            (
                "./x".to_owned(),
                ImportBinding::Default { local: "d".into() }
            ),
            ("./x".to_owned(), named("a", "a")),
            ("./x".to_owned(), named("b", "c")),
            (
                "./y".to_owned(),
                ImportBinding::Namespace { local: "n".into() }
            ),
            ("./z".to_owned(), ImportBinding::Nothing),
            ("./t".to_owned(), ImportBinding::Nothing),
            ("./w".to_owned(), ImportBinding::Nothing),
            ("./v".to_owned(), ImportBinding::Nothing),
            ("./r".to_owned(), ImportBinding::Nothing),
        ]
    );
    let exports: Vec<(String, String)> = script
        .exports
        .into_iter()
        .map(|e| (e.name, e.local))
        .collect();
    let want = [
        ("e", "a"),
        ("c", "c"),
        ("default", "main"),
        ("k", "k"),
        ("l", "l"),
        ("m", "m"),
    ]
    .map(|(n, l)| (n.to_owned(), l.to_owned()));
    assert_eq!(exports, want);
}

#[test]
fn a_specifier_that_is_not_a_plain_string_is_no_import() {
    let source = "import a from './x\\u0041';\nconst b = require(`./y${z}`);\nconst c = require('./a', 'b');\n";
    assert!(facts(source).script.unwrap().imports.is_empty());
}

#[test]
fn the_caller_is_the_definition_around_a_nested_function() {
    let source = "function outer() {\n  return [1].map(() => inner());\n}\nclass A { m() { return () => go(); } }\nconst top = () => { run(); };\nsetup(() => later());\n";
    let found = facts(source);
    let by: Vec<Option<&str>> = found
        .calls
        .iter()
        .map(|c| {
            c.caller
                .and_then(|id| found.callers.get(id))
                .map(String::as_str)
        })
        .collect();
    assert_eq!(
        by,
        [
            Some("outer"),
            Some("outer"),
            Some("A::m"),
            Some("top"),
            None,
            None
        ]
    );
}

#[test]
fn types_and_declare_bind_nothing_at_run_time() {
    let source = "interface I { f(cb: () => void): void }\ndeclare function g(cb: string): void;\nfunction over(cb: string): void;\nfunction over(cb: any) {}\nfunction cb() {}\nfunction h() { cb(); }\n";
    assert_eq!(callees(source), [path(&["cb"])]);
}

#[test]
fn a_catch_or_loop_variable_binds_in_its_own_scope() {
    for inside in [
        "try { x(); } catch (f) { f(); }",
        "for (const f of xs) { f(); }",
        "for (let f in xs) { f(); }",
        "for (const { f } of xs) f();",
    ] {
        let source = format!("function f() {{}}\nfunction g() {{ {inside} f(); }}\nf();\n");
        let found = callees(&source);
        // Inside: unknown. After the construct and at the top of the file: the function.
        assert!(found.contains(&member("f")), "{inside}: {found:?}");
        assert_eq!(
            found.iter().filter(|c| **c == path(&["f"])).count(),
            2,
            "{inside}: {found:?}"
        );
        assert!(facts(&source).defs.iter().all(|d| !d.cfg), "{inside}");
    }
}

#[test]
fn a_var_in_a_loop_or_catch_still_binds_in_the_function() {
    for inside in [
        "for (var f of xs) {}",
        "try {} catch (e) { var f = 1; }",
        "try {} catch (e) { function f() {} }",
        "for (const e of xs) { var f = 1; }",
    ] {
        let source = format!("function f() {{}}\nfunction g() {{ {inside} f(); }}\n");
        assert_eq!(callees(&source), [member("f")], "{inside}");
    }
}

#[test]
fn a_catch_variable_does_not_hide_a_name_in_a_sibling_function() {
    let source = "function f() {}\nfunction g() { try {} catch (f) {} }\nfunction h() { f(); }\n";
    assert_eq!(callees(source), [path(&["f"])]);
}
