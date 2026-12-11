//! The generated module for a representative router.

mod common;

use ruse_typescript::{Config, generate};

#[test]
fn snapshot() {
    let source = generate(&common::router(), Config::default()).expect("the router is valid");
    insta::assert_snapshot!("composition", source);
}
