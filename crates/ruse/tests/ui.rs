//! Compile-fail tests for the parts of the API the type system must enforce.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
