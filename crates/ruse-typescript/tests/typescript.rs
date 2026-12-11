//! Type-checks the generated module with `tsc`.

mod common;

use std::process::Command;

use ruse_typescript::{Config, generate};

#[test]
fn the_generated_module_type_checks() {
    let source = generate(&common::router(), Config::default()).expect("the router is valid");
    let directory = std::env::temp_dir().join(format!("ruse-typescript-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a temporary directory");
    let path = directory.join("client.ts");
    std::fs::write(&path, &source).expect("the generated module is written");

    let output = Command::new("tsc")
        .args([
            "--noEmit",
            "--strict",
            "--target",
            "es2022",
            "--module",
            "esnext",
            "--moduleResolution",
            "bundler",
            "--lib",
            "es2022,dom",
        ])
        .arg(&path)
        .output();

    let _ = std::fs::remove_dir_all(&directory);

    match output {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "the generated module does not type check:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping the TypeScript check: `tsc` is not on PATH");
        }
        Err(error) => panic!("running `tsc` failed: {error}"),
    }
}
