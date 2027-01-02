//! Regression tests for false `resolved` edges. The invariant: anything not provably resolved is
//! unknown. Every source text here is made up.

// Test code. clippy.toml's allow-*-in-tests covers #[test] functions but not the helper functions
// of an integration test, so the same lints are relaxed for this file only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use kb_contract::CodeRevision;
use kb_graph::{Build, Config, ParseCache, ParseFailure, SourceFile, Tree, build};

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn run(files: &[(&str, &str)]) -> Build {
    let tree = Tree {
        revision: CodeRevision::parse(REV).unwrap(),
        unread: Vec::new(),
        files: files
            .iter()
            .map(|(path, text)| SourceFile {
                path: (*path).to_owned(),
                bytes: text.as_bytes().to_vec(),
            })
            .collect(),
    };
    build(&tree, &Config::default(), &mut ParseCache::default())
}

/// `from -> to resolution` of the claims of one type in one file.
fn edges(build: &Build, path: &str, relation: &str) -> Vec<String> {
    build.claims[path]
        .iter()
        .filter(|c| c.relation_type.as_str() == relation)
        .map(|c| {
            format!(
                "{} -> {}:{} {:?}",
                c.from.id, c.to.kind, c.to.id, c.resolution
            )
        })
        .collect()
}

fn has(build: &Build, path: &str, relation: &str, wanted: &str) -> bool {
    edges(build, path, relation).iter().any(|e| e == wanted)
}

#[test]
fn a_local_binding_shadows_a_module_function_of_the_same_name() {
    let source = "fn f() {}
fn by_let() { let f = || (); f(); }
fn by_param(f: impl Fn()) { f(); }
fn by_closure() { let g = |f: fn()| f(); }
fn by_nested() { fn f() {} f(); }
fn by_for(fs: Vec<fn()>) {
    for f in fs {
        f();
    }
}
fn by_pattern(o: Option<fn()>) {
    if let Some(f) = o {
        f();
    }
    match o {
        Some(f) => f(),
        None => {}
    }
}
fn plain() { f(); }
";
    let built = run(&[("src/lib.rs", source)]);
    let shadowed = |from: &str| format!("src/lib.rs::{from} -> name:f Unknown");
    for from in [
        "by_let",
        "by_param",
        "by_closure",
        "by_nested",
        "by_for",
        "by_pattern",
    ] {
        assert!(
            has(&built, "src/lib.rs", "calls", &shadowed(from)),
            "{from}"
        );
    }
    assert!(has(
        &built,
        "src/lib.rs",
        "calls",
        "src/lib.rs::plain -> symbol:src/lib.rs::f Resolved"
    ));
}

#[test]
fn a_function_local_use_binds_only_inside_that_function() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod a;\nmod b;\nuse a::f;\nfn own() { use b::f; f(); }\nfn plain() { f(); }\n",
        ),
        ("src/a.rs", "pub fn f() {}\n"),
        ("src/b.rs", "pub fn f() {}\n"),
    ]);
    let calls = edges(&built, "src/lib.rs", "calls");
    assert!(calls.contains(&"src/lib.rs::own -> symbol:src/b.rs::f Resolved".to_owned()));
    assert!(calls.contains(&"src/lib.rs::plain -> symbol:src/a.rs::f Resolved".to_owned()));
}

#[test]
fn a_module_is_not_a_function() {
    let built = run(&[
        ("src/lib.rs", "mod parse;\nfn run() { parse(); }\n"),
        ("src/parse.rs", "pub fn parse() {}\n"),
    ]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        ["src/lib.rs::run -> name:parse Unknown"]
    );
}

#[test]
fn an_unanchored_path_starts_in_the_current_module_not_at_the_crate_root() {
    // Edition 2018 and later: `a` in `mod b` is `b::a` or a crate named `a`, never `crate::a`.
    let built = run(&[
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", "pub fn f() {}\n"),
        (
            "src/b.rs",
            "use a::f;\npub fn g() {\n    f();\n    a::f();\n}\n",
        ),
    ]);
    assert_eq!(
        edges(&built, "src/b.rs", "calls"),
        [
            "src/b.rs::g -> external:a::f Unknown",
            "src/b.rs::g -> external:a::f Unknown"
        ]
    );
    assert_eq!(
        edges(&built, "src/b.rs", "imports"),
        ["src/b.rs -> external:a::f Unknown"]
    );
}

#[test]
fn a_leading_double_colon_is_always_outside_the_tree() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod log;\nuse ::log::info;\nfn run() {\n    ::log::info();\n    info();\n}\n",
        ),
        ("src/log.rs", "pub fn info() {}\n"),
    ]);
    let want = "src/lib.rs::run -> external:::log::info Unknown";
    assert_eq!(edges(&built, "src/lib.rs", "calls"), [want, want]);
    assert_eq!(
        edges(&built, "src/lib.rs", "imports"),
        ["src/lib.rs -> external:::log::info Unknown"]
    );
}

#[test]
fn bin_targets_are_crates_of_their_own() {
    let built = run(&[
        ("src/lib.rs", "mod util;\n"),
        ("src/util.rs", "pub fn f() {}\n"),
        (
            "src/bin/tool.rs",
            "fn helper() {}\nfn main() {\n    crate::helper();\n    crate::util::f();\n}\n",
        ),
        ("src/bin/x/main.rs", "mod m;\nfn main() { m::g(); }\n"),
        ("src/bin/x/m.rs", "pub fn g() {}\n"),
    ]);
    assert_eq!(
        edges(&built, "src/bin/tool.rs", "calls"),
        [
            "src/bin/tool.rs::main -> name:crate::util::f Unknown",
            "src/bin/tool.rs::main -> symbol:src/bin/tool.rs::helper Resolved",
        ]
    );
    assert_eq!(
        edges(&built, "src/bin/x/main.rs", "calls"),
        ["src/bin/x/main.rs::main -> symbol:src/bin/x/m.rs::g Resolved"]
    );
}

#[test]
fn a_file_its_parent_does_not_declare_is_not_a_module() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod a;\nfn run() {\n    orphan::f();\n    a::b::f();\n    a::d::f();\n}\n",
        ),
        ("src/a.rs", "pub mod d;\n"),
        ("src/a/d.rs", "pub fn f() {}\n"),
        ("src/a/b.rs", "pub fn f() {}\n"),
        ("src/orphan.rs", "pub fn f() {}\n"),
    ]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        [
            "src/lib.rs::run -> external:orphan::f Unknown",
            "src/lib.rs::run -> name:a::b::f Unknown",
            "src/lib.rs::run -> symbol:src/a/d.rs::f Resolved",
        ]
    );
}

#[test]
fn an_impl_for_another_path_or_a_generic_makes_no_local_method() {
    let source = "mod other;
struct X;
trait Tr {
    fn m(&self);
    fn d(&self) {
        self.m();
        Self::m2();
    }
    fn m2() {}
}
impl Tr for other::X { fn m(&self) {} }
impl<T> Tr for T { fn m(&self) {} }
fn run() {
    X::m();
    T::m();
}
";
    let built = run(&[("src/lib.rs", source), ("src/other.rs", "pub struct X;\n")]);
    let defines = edges(&built, "src/lib.rs", "defines");
    assert!(
        !defines
            .iter()
            .any(|d| d.ends_with("::X::m Resolved") || d.contains("::T::m"))
    );
    let calls = edges(&built, "src/lib.rs", "calls");
    for want in [
        "src/lib.rs::Tr::d -> name:m Unknown",
        "src/lib.rs::Tr::d -> name:Self::m2 Unknown",
        "src/lib.rs::run -> name:X::m Unknown",
        "src/lib.rs::run -> external:T::m Unknown",
    ] {
        assert!(calls.iter().any(|c| c == want), "{want}: {calls:?}");
    }
    assert!(calls.iter().all(|c| !c.ends_with("Resolved")), "{calls:?}");
}

#[test]
fn a_path_anchored_in_the_crate_that_matches_nothing_is_a_name_not_external() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod billing;\nfn run() {\n    crate::billing::missing();\n    billing::missing();\n    reqwest::get();\n}\n",
        ),
        ("src/billing.rs", "pub fn charge() {}\n"),
    ]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        [
            "src/lib.rs::run -> external:reqwest::get Unknown",
            "src/lib.rs::run -> name:billing::missing Unknown",
            "src/lib.rs::run -> name:crate::billing::missing Unknown",
        ]
    );
}

fn assert_clean_failure_or_overflow(built: &Build) {
    let failed = built.report.parse_errors.len() + built.report.overflow.len();
    assert_eq!(failed, 1, "{:?}", built.report);
    assert!(built.claims.is_empty());
}

#[test]
fn hostile_input_with_the_default_limits_ends_in_a_clean_report() {
    let nested = |open: &str, close: &str| {
        format!(
            "fn f() {{ let _ = {}1{}; }}\n",
            open.repeat(100_000),
            close.repeat(100_000)
        )
    };
    for source in [nested("(", ")"), nested("{", "}"), nested("[", "]")] {
        assert_clean_failure_or_overflow(&run(&[("src/lib.rs", &source)]));
    }
    // One line as long as the content limit allows, with a distinct name per function.
    let mut long_line = String::new();
    let mut n = 0;
    while long_line.len() + 16 <= kb_contract::MAX_CONTENT_BYTES {
        long_line.push_str(&format!("fn f{n:08}(){{}}"));
        n += 1;
    }
    // It overflows the fact limits, or on a loaded machine the parse time limit fires first. Any
    // other failure of this valid Rust is a regression.
    let built = run(&[("src/lib.rs", &long_line)]);
    let timed_out = built.report.parse_errors.len() == 1
        && built.report.parse_errors[0].path == "src/lib.rs"
        && built.report.parse_errors[0].reason == ParseFailure::Timeout;
    assert!(
        built.report.overflow == ["src/lib.rs"] && built.report.parse_errors.is_empty()
            || timed_out && built.report.overflow.is_empty(),
        "{:?}",
        built.report
    );
    assert!(built.claims.is_empty());
}

/// Every `calls` edge of the file is unknown.
fn none_resolved(built: &Build, path: &str) {
    let calls = edges(built, path, "calls");
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|c| c.ends_with("Unknown")), "{calls:?}");
}

#[test]
fn a_use_in_a_block_closure_or_nested_fn_leaks_nowhere() {
    let source = "mod a;
fn in_block() {
    {
        use crate::a::f;
        f();
    }
    f();
}
fn in_closure() {
    let c = || {
        use crate::a::f;
        f()
    };
    f();
}
fn in_nested() {
    fn inner() {
        use crate::a::f;
        f();
    }
    f();
}
";
    let built = run(&[("src/lib.rs", source), ("src/a.rs", "pub fn f() {}\n")]);
    let calls = edges(&built, "src/lib.rs", "calls");
    assert!(
        calls
            .iter()
            .all(|c| c.contains("-> name:") || c.contains("-> name:f")),
        "{calls:?}"
    );
    assert!(calls.iter().all(|c| c.ends_with("Unknown")), "{calls:?}");
}

#[test]
fn a_glob_import_inside_a_function_hides_every_path_in_it() {
    let source = "mod a;
fn direct() {
    use crate::a::*;
    f();
    a::f();
}
fn in_block() {
    {
        use crate::a::*;
    }
    f();
}
";
    let built = run(&[("src/lib.rs", source), ("src/a.rs", "pub fn f() {}\n")]);
    none_resolved(&built, "src/lib.rs");
}

#[test]
fn a_module_level_glob_does_not_hide_a_local_function() {
    // Explicit items win over glob imports, so this one is provably the local function.
    let built = run(&[
        (
            "src/lib.rs",
            "mod a;\nuse a::*;\nfn f() {}\nfn run() { f(); }\n",
        ),
        ("src/a.rs", "pub fn f() {}\n"),
    ]);
    assert!(has(
        &built,
        "src/lib.rs",
        "calls",
        "src/lib.rs::run -> symbol:src/lib.rs::f Resolved"
    ));
}

#[test]
fn a_module_with_a_path_attribute_is_not_followed() {
    let source = "#[path = \"other.rs\"]
mod x;
#[cfg_attr(unix, path = \"other.rs\")]
mod y;
fn run() {
    x::f();
    y::f();
}
";
    let built = run(&[
        ("src/lib.rs", source),
        ("src/x.rs", "pub fn f() {}\n"),
        ("src/y.rs", "pub fn f() {}\n"),
    ]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        [
            "src/lib.rs::run -> name:x::f Unknown",
            "src/lib.rs::run -> name:y::f Unknown"
        ]
    );
}

#[test]
fn trait_methods_never_resolve_and_self_calls_need_a_trait_free_name() {
    let source = "struct S;
trait Tr {
    fn m(&self);
    fn n(&self) {}
}
impl Tr for S {
    fn m(&self) {}
}
impl S {
    fn inh(&self) {}
    fn n(&self) {}
    fn t(&self) {
        Self::inh(self);
        self.m();
        self.n();
    }
}
fn run(s: S) {
    Tr::m(&s);
    S::m(&s);
    S::inh(&s);
}
";
    let built = run(&[("src/lib.rs", source)]);
    let calls = edges(&built, "src/lib.rs", "calls");
    let resolved: Vec<&String> = calls.iter().filter(|c| c.ends_with("Resolved")).collect();
    assert_eq!(
        resolved,
        [
            "src/lib.rs::S::t -> symbol:src/lib.rs::S::inh Resolved",
            "src/lib.rs::run -> symbol:src/lib.rs::S::inh Resolved",
        ]
    );
    for want in [
        "src/lib.rs::S::t -> name:m Unknown",
        "src/lib.rs::S::t -> name:n Unknown",
        "src/lib.rs::run -> name:Tr::m Unknown",
        "src/lib.rs::run -> name:S::m Unknown",
    ] {
        assert!(calls.iter().any(|c| c == want), "{want}: {calls:?}");
    }
}

#[test]
fn every_identifier_in_a_macro_call_may_bind_a_name() {
    let built = run(&[(
        "src/lib.rs",
        "fn f() {}\nfn run() {\n    declare!(f);\n    f();\n}\nfn plain() { f(); }\n",
    )]);
    let calls = edges(&built, "src/lib.rs", "calls");
    assert_eq!(
        calls,
        [
            "src/lib.rs::plain -> symbol:src/lib.rs::f Resolved",
            "src/lib.rs::run -> name:f Unknown"
        ]
    );
}

#[test]
fn items_and_imports_in_a_const_initializer_are_not_module_items() {
    let source = "mod a;
const X: u32 = {
    use crate::a::f;
    f();
    1
};
fn g() { f(); }
";
    let built = run(&[("src/lib.rs", source), ("src/a.rs", "pub fn f() {}\n")]);
    none_resolved(&built, "src/lib.rs");
}

#[test]
fn a_name_that_is_both_imported_and_defined_in_one_scope_is_unknown() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod a;\nuse a::f;\nfn f() {}\nfn run() { f(); }\n",
        ),
        ("src/a.rs", "pub fn f() {}\n"),
    ]);
    none_resolved(&built, "src/lib.rs");
}

#[test]
fn a_module_declared_twice_is_not_followed() {
    let built = run(&[
        (
            "src/lib.rs",
            "mod sys { pub fn f() {} }\nmod sys;\nfn run() { sys::f(); }\n",
        ),
        ("src/sys.rs", "pub fn f() {}\n"),
    ]);
    none_resolved(&built, "src/lib.rs");
}

#[test]
fn a_generic_parameter_hides_a_type_of_the_same_name() {
    let source = "struct T;
impl T { fn new() {} }
struct U;
impl U { fn new() {} }
struct Foo<X>(X);
fn by_fn<T: Default>() { T::new(); }
impl<U> Foo<U> {
    fn by_impl() { U::new(); }
}
fn plain() { T::new(); }
";
    let built = run(&[("src/lib.rs", source)]);
    let calls = edges(&built, "src/lib.rs", "calls");
    assert_eq!(
        calls,
        [
            "src/lib.rs::Foo::by_impl -> name:U::new Unknown",
            "src/lib.rs::by_fn -> name:T::new Unknown",
            "src/lib.rs::plain -> symbol:src/lib.rs::T::new Resolved",
        ]
    );
}

#[test]
fn a_type_declared_inside_a_function_hides_the_module_type() {
    let source = "struct S;
impl S { fn new() {} }
fn by_struct() { struct S; S::new(); }
fn by_enum() { enum S {} S::new(); }
fn by_mod() { mod S {} S::new(); }
";
    let built = run(&[("src/lib.rs", source)]);
    none_resolved(&built, "src/lib.rs");
}

fn no_resolved(built: &Build, path: &str, relation: &str, needle: &str) {
    let found = edges(built, path, relation);
    assert!(
        found
            .iter()
            .all(|e| !(e.contains(needle) && e.ends_with("Resolved"))),
        "{found:?}"
    );
}

#[test]
fn an_impl_inside_a_function_is_no_target_and_self_receivers_are_unknown() {
    // Probe a: the inner `Foo` is not the outer one.
    let source = "struct Foo;
impl Foo {
    fn q(&self) {}
}
fn run() {
    struct Foo;
    impl Foo {
        fn go(&self) {
            self.q();
            Self::q(self);
        }
        fn q(&self) {}
    }
    Foo.go();
}
";
    let built = run(&[("src/main.rs", source)]);
    no_resolved(&built, "src/main.rs", "calls", "Foo::q");
    assert!(
        edges(&built, "src/main.rs", "defines")
            .iter()
            .all(|d| !d.contains("Foo::go"))
    );
}

#[test]
fn a_self_receiver_may_be_a_method_of_a_trait_outside_the_tree() {
    // Probe b: `Display::to_string` versus an inherent `to_string`.
    let source = "use std::fmt;
struct Foo;
impl fmt::Display for Foo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str(\"\") }
}
impl Foo {
    fn to_string(self) -> String { String::new() }
    fn go(&self) -> String { self.to_string() }
}
";
    let built = run(&[("src/main.rs", source)]);
    assert!(has(
        &built,
        "src/main.rs",
        "calls",
        "src/main.rs::Foo::go -> name:to_string Unknown"
    ));
}

#[test]
fn a_module_inside_a_function_anchors_nothing() {
    // Probe c: `self::h()` in the local `m` is the local `h`.
    let source = "mod m { pub fn h() {} }
fn run() {
    mod m {
        pub fn g() { self::h(); }
        pub fn h() {}
    }
    m::g();
}
fn main() { run(); m::h(); }
";
    let built = run(&[("src/main.rs", source)]);
    assert_eq!(
        edges(&built, "src/main.rs", "calls"),
        [
            "src/main.rs::main -> symbol:src/main.rs::m::h Resolved",
            "src/main.rs::main -> symbol:src/main.rs::run Resolved",
            "src/main.rs::run -> name:m::g Unknown",
            "src/main.rs::run -> name:self::h Unknown",
        ]
    );
}

#[test]
fn a_function_local_import_of_a_local_module_is_unknown_as_an_edge_and_as_a_call() {
    // Probe d: `use a::b` in `run` names the local module `a`, not the file.
    let built = run(&[
        (
            "src/main.rs",
            "mod a;\nfn run() {\n    mod a { pub fn b() {} }\n    use a::b;\n    b();\n}\nfn main() { run(); a::b(); }\n",
        ),
        ("src/a.rs", "pub fn b() {}\n"),
    ]);
    assert_eq!(
        edges(&built, "src/main.rs", "imports"),
        ["src/main.rs -> name:a::b Unknown"]
    );
    assert!(has(
        &built,
        "src/main.rs",
        "calls",
        "src/main.rs::run -> name:b Unknown"
    ));
    assert!(has(
        &built,
        "src/main.rs",
        "calls",
        "src/main.rs::main -> symbol:src/a.rs::b Resolved"
    ));
}

#[test]
fn a_macro_may_define_items_in_its_module_scope() {
    // Probe e: `mk!()` declares a trait whose `q` competes with the inherent one.
    let source = "macro_rules! mk { () => {
    trait Tr { fn q(self); }
    impl Tr for &Foo { fn q(self) {} }
} }
mk!();
struct Foo;
impl Foo {
    fn q(self) {}
    fn go(&self) { Self::q(*self); helper(); }
}
fn helper() {}
";
    let built = run(&[("src/main.rs", source)]);
    let calls = edges(&built, "src/main.rs", "calls");
    assert!(calls.iter().all(|c| c.ends_with("Unknown")), "{calls:?}");
    // The same file without the macro call resolves, and an explicit crate path still does.
    let quiet = source.replace("mk!();\n", "");
    let built = run(&[("src/main.rs", &quiet)]);
    assert!(has(
        &built,
        "src/main.rs",
        "calls",
        "src/main.rs::Foo::go -> symbol:src/main.rs::helper Resolved"
    ));
    let with_path = source.replace("helper();", "crate::helper();");
    let built = run(&[("src/main.rs", &with_path)]);
    assert!(has(
        &built,
        "src/main.rs",
        "calls",
        "src/main.rs::Foo::go -> symbol:src/main.rs::helper Resolved"
    ));
}

#[test]
fn a_definition_under_cfg_is_never_a_call_target() {
    // Probe f: the local `f` may not exist; the glob would then supply `other::f`.
    let source = "mod other { pub fn f() {} }
use other::*;
#[cfg(any())]
fn f() {}
#[cfg_attr(unix, inline)]
fn g() {}
#[cfg(unix)]
mod m { pub fn h() {} }
#[cfg(unix)]
impl S { fn k() {} }
struct S;
fn main() {
    f();
    g();
    m::h();
    S::k();
}
";
    let built = run(&[("src/main.rs", source)]);
    assert!(
        edges(&built, "src/main.rs", "calls")
            .iter()
            .all(|c| c.ends_with("Unknown")),
        "{:?}",
        edges(&built, "src/main.rs", "calls")
    );
}

#[test]
fn a_trait_and_impl_inside_a_function_do_not_change_what_self_means_outside() {
    // Probe g: `Foo.q()` outside `run` is the inherent method; the trait is local to `run`.
    let source = "struct Foo;
impl Foo {
    fn q(self) {}
}
fn run() {
    trait Tr { fn q(self); }
    impl Tr for &Foo { fn q(self) {} }
    impl Foo { fn go(&self) { self.q(); } }
}
";
    let built = run(&[("src/main.rs", source)]);
    no_resolved(&built, "src/main.rs", "calls", "Foo::q");
}

#[test]
fn a_statement_macro_in_a_function_may_declare_or_import_anything() {
    // Probe A: `make_f!()` may define a local `f`, `glob_in!()` may import a `g`.
    let source = "macro_rules! make_f { () => { fn f() -> u8 { 2 } }; }
macro_rules! glob_in { () => { use crate::other::*; }; }
pub mod other { pub fn g() -> u8 { 3 } }
pub fn f() -> u8 { 1 }
pub fn g() -> u8 { 1 }
pub fn a() -> u8 { make_f!(); f() }
pub fn b() -> u8 { glob_in!(); g() }
pub fn c() -> u8 { let _ = vec![1]; f() }
";
    let built = run(&[("src/lib.rs", source)]);
    let calls = edges(&built, "src/lib.rs", "calls");
    assert_eq!(
        calls,
        [
            "src/lib.rs::a -> name:f Unknown",
            "src/lib.rs::b -> name:g Unknown",
            // An expression macro only hides the names it mentions.
            "src/lib.rs::c -> symbol:src/lib.rs::f Resolved",
        ]
    );
}

#[test]
fn a_raw_identifier_is_the_same_name_as_the_plain_one() {
    // Probe B: `r#f` is `f`, so the local binding hides the module function.
    let source = "pub fn f() -> u8 { 1 }
pub fn a() -> u8 { let r#f = || 2; f() }
pub fn b() -> u8 { fn r#f() -> u8 { 3 } f() }
";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        [
            "src/lib.rs::a -> name:f Unknown",
            "src/lib.rs::b -> name:f Unknown"
        ]
    );
}

#[test]
fn a_raw_identifier_in_an_import_binds_the_plain_name() {
    // Probe I: `use crate::other::r#g` binds `g` and shadows the module's own `g`.
    let source = "pub mod other { pub fn g() -> u8 { 2 } }
pub fn g() -> u8 { 1 }
pub fn a() -> u8 { use crate::other::r#g; g() }
";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        ["src/lib.rs::a -> symbol:src/lib.rs::other::g Resolved"]
    );
}

#[test]
fn modules_declared_inside_a_path_module_are_not_followed() {
    // Probe C: `#[path = "foo"] mod x { mod y; }` looks in `foo/`, not `x/`.
    let built = run(&[
        (
            "src/lib.rs",
            "#[path = \"foo\"]\npub mod x { pub mod y; }\npub fn a() -> u8 { x::y::f() }\n",
        ),
        ("src/foo/y.rs", "pub fn f() -> u8 { 1 }\n"),
        ("src/x/y.rs", "pub fn f() -> u8 { 2 }\n"),
    ]);
    none_resolved(&built, "src/lib.rs");
}

#[test]
fn an_impl_for_a_specialised_generic_type_defines_no_method() {
    // Probe D: `impl Foo<u8>` and `impl Foo<u16>` both define `Foo::m`.
    let built = run(&[
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub fn c() -> u16 { let x: a::Foo<u16> = a::Foo::m(); x.0 }\n",
        ),
        (
            "src/a.rs",
            "pub struct Foo<T>(pub T);\nimpl Foo<u8> { pub fn m() -> Self { Foo(1) } }\n",
        ),
        (
            "src/b.rs",
            "use crate::a::Foo;\nimpl Foo<u16> { pub fn m() -> Self { Foo(2) } }\n",
        ),
    ]);
    none_resolved(&built, "src/lib.rs");
    assert!(
        edges(&built, "src/a.rs", "defines")
            .iter()
            .all(|d| !d.contains("Foo::m"))
    );
}

#[test]
fn a_cfg_import_makes_its_name_ambiguous() {
    // Probes E and J: which `f` a call means depends on the build.
    let module_level = "pub mod b { pub fn f() -> u8 { 1 } }
pub mod c { pub fn f() -> u8 { 2 } }
#[cfg(feature = \"x\")]
use crate::b::f;
#[cfg(not(feature = \"x\"))]
use crate::c::*;
pub fn a() -> u8 { f() }
";
    let built = run(&[("src/lib.rs", module_level)]);
    none_resolved(&built, "src/lib.rs");
    assert_eq!(edges(&built, "src/lib.rs", "imports").len(), 2);
    let local = "pub mod b { pub fn f() -> u8 { 2 } }
pub fn f() -> u8 { 1 }
pub fn a() -> u8 {
    #[cfg(feature = \"x\")]
    use crate::b::f;
    f()
}
";
    let built = run(&[("src/lib.rs", local)]);
    none_resolved(&built, "src/lib.rs");
}

#[test]
fn a_file_of_both_lib_and_main_has_no_single_crate_root() {
    // Probe F: `crate::g` is `lib.rs`'s `g` in one crate and `main.rs`'s in the other.
    let built = run(&[
        ("src/lib.rs", "mod a;\npub fn g() -> u8 { 1 }\n"),
        (
            "src/main.rs",
            "mod a;\nfn g() -> u8 { 2 }\nfn main() { a::h(); }\n",
        ),
        ("src/a.rs", "pub fn h() -> u8 { crate::g() }\n"),
    ]);
    none_resolved(&built, "src/a.rs");
}

#[test]
fn a_path_through_a_type_alias_or_union_is_a_name_not_external() {
    // Probe G: `Foo` is an alias of `Bar`, so `Foo::m` is not a path outside the crate.
    let source = "pub struct Bar;
impl Bar { pub fn m() -> u8 { 1 } }
pub type Foo = Bar;
pub union U { a: u8 }
pub fn a() -> u8 { Foo::m() + U::n() }
";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        [
            "src/lib.rs::a -> name:Foo::m Unknown",
            "src/lib.rs::a -> name:U::n Unknown"
        ]
    );
}

#[test]
fn an_extern_block_inside_a_function_binds_its_names() {
    // Probe H: the `f` declared in the block is not the module's `f`.
    let source = "pub fn f() -> u8 { 1 }
pub fn a() -> u8 {
    extern \"C\" { #[link_name = \"f_impl\"] fn f() -> u8; }
    unsafe { f() }
}
";
    let built = run(&[("src/lib.rs", source)]);
    assert_eq!(
        edges(&built, "src/lib.rs", "calls"),
        ["src/lib.rs::a -> name:f Unknown"]
    );
}
