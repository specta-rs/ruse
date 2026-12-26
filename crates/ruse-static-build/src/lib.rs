//! Build-script helper for embedding static assets with `ruse-static`.
//!
//! Declare each asset set with [`bundle!`] in `build.rs` and load only the
//! sets your binary uses with [`ruse_static::bundled!`]. The result is a
//! [`ruse_static::StaticAssets`] that serves the directory from disk in debug
//! builds and from bytes embedded in the binary in release builds, so the same
//! code works for local development and for a self-contained release binary.
//!
//! # Examples
//!
//! `Cargo.toml`:
//!
//! ```toml
//! [dependencies]
//! ruse = "0.2"
//! ruse-static = "0.2"
//!
//! [build-dependencies]
//! ruse-static-build = "0.2"
//! ```
//!
//! `build.rs`, bundling two directories:
//!
//! ```no_run
//! # #![allow(clippy::needless_doctest_main)]
//! fn main() {
//!     if let Err(error) = ruse_static_build::bundle!(web, "web/dist") {
//!         panic!("could not bundle the web UI: {error}");
//!     }
//!     if let Err(error) = ruse_static_build::bundle!(docs, "docs/build") {
//!         panic!("could not bundle the docs: {error}");
//!     }
//! }
//! ```
//!
//! `src/main.rs`, serving `web` at the root and `docs` under `/docs`:
//!
//! ```
//! # // This crate does not depend on `ruse` or `ruse-static`, and doctests
//! # // have no `OUT_DIR`, so this is only parsed.
//! # #[cfg(any())]
//! fn router() -> ruse::Router {
//!     let docs = ruse_static::bundled!(docs).into_router();
//!     ruse_static::bundled!(web).attach(ruse::Router::new().nest("/docs", docs))
//! }
//! ```
//!
//! # Debug and release builds
//!
//! Paths are resolved relative to `CARGO_MANIFEST_DIR` (the directory of the
//! package's `Cargo.toml`). The profile is read from Cargo's `PROFILE`
//! variable, so it is `debug` for the `dev` and `test` profiles and
//! `release` for `release` and custom profiles inheriting from it.
//!
//! - **Debug**: the generated code is
//!   [`StaticAssets::disk`](https://docs.rs/ruse-static/latest/ruse_static/struct.StaticAssets.html#method.disk)
//!   with the absolute directory path. The directory may be missing, and its
//!   contents never cause a Rust rebuild, so a frontend dev server or watcher
//!   can rewrite it freely.
//! - **Release**: every file below the directory is embedded with
//!   [`include_bytes!`] through
//!   [`StaticAssets::embedded`](https://docs.rs/ruse-static/latest/ruse_static/struct.StaticAssets.html#method.embedded),
//!   and each file and directory is tracked with `cargo:rerun-if-changed`.
//!   A missing directory is an error: build the frontend before
//!   `cargo build --release`.
//!
//! # Compression
//!
//! Compression is opt-in. Enable the `brotli` feature here and the `brotli`
//! feature of `ruse-static`:
//!
//! ```toml
//! [dependencies]
//! ruse-static = { version = "0.2", features = ["brotli"] }
//!
//! [build-dependencies]
//! ruse-static-build = { version = "0.2", features = ["brotli"] }
//! ```
//!
//! With it, release builds compress each file with Brotli (quality 11) and embed the
//! compressed bytes when that saves at least a tenth of the file, so the
//! binary stays small. Files that are already compressed, such as images,
//! fonts and archives, are embedded as they are, judged by extension. At
//! runtime a client that accepts `br` gets the compressed bytes directly;
//! any other client gets them decompressed in memory, once, on first request.
//! See
//! [`StaticAssets::embedded_with_brotli`](https://docs.rs/ruse-static/latest/ruse_static/struct.StaticAssets.html#method.embedded_with_brotli).
//!
//! Brotli at quality 11 is slow (around a megabyte per second), so the
//! compressed files are cached in `OUT_DIR` by content hash: a rebuild only
//! compresses files whose contents changed.
//!
//! Enabling the feature here but not in `ruse-static` fails to compile with a
//! message asking for the `ruse-static` feature.
//!
//! Each named bundle is written to its own generated file,
//! `$OUT_DIR/ruse-static-<name>.rs`, so a bundle that is not referenced by
//! `bundled!` never contributes bytes to the binary.
//!
//! [`ruse_static::bundled!`]: https://docs.rs/ruse-static/latest/ruse_static/macro.bundled.html
//! [`ruse_static::StaticAssets`]: https://docs.rs/ruse-static/latest/ruse_static/struct.StaticAssets.html
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

use std::env;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

const PREFIX: &str = "ruse-static-";
const SUFFIX: &str = ".rs";

#[cfg(feature = "brotli")]
mod compress;

/// An error generating the embedded asset bundle.
///
/// Returned by [`bundle()`] and [`bundle!`]. It carries a human-readable
/// message (via [`Display`](fmt::Display)) naming the problem and the path
/// involved; a build script should usually `panic!` with it so Cargo shows it
/// and fails the build.
#[derive(Debug)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Bundles a named asset set, using `$name` as both the name and Rust ident.
///
/// This is equivalent to `ruse_static_build::bundle(stringify!($name), $directory)`,
/// and evaluates to its `Result<(), Error>`. Taking an identifier means the
/// name is checked by the compiler and reads the same as the matching
/// [`ruse_static::bundled!($name)`](https://docs.rs/ruse-static/latest/ruse_static/macro.bundled.html)
/// call. Use [`bundle()`] directly when the name is computed at build time.
///
/// # Examples
///
/// In `build.rs`:
///
/// ```no_run
/// # #![allow(clippy::needless_doctest_main)]
/// fn main() {
///     ruse_static_build::bundle!(web, "web/dist").expect("bundle the web UI");
/// }
/// ```
#[macro_export]
macro_rules! bundle {
    ($name:ident, $directory:expr $(,)?) => {
        $crate::bundle(stringify!($name), $directory)
    };
}

/// Bundles `directory` as the asset set named `name` for
/// [`ruse_static::bundled!(name)`](https://docs.rs/ruse-static/latest/ruse_static/macro.bundled.html).
///
/// Call this from a Cargo build script. A relative `directory` is resolved
/// against `CARGO_MANIFEST_DIR`; an absolute one is used as-is. Every file
/// below the directory is embedded into release builds and tracked with
/// `cargo:rerun-if-changed`; files are keyed by their path relative to the
/// directory, with `/` separators, and hidden files are included. Debug
/// builds read the directory from disk at runtime, so they neither require it
/// to exist nor depend on its contents at compile time. See the
/// [crate docs](crate#debug-and-release-builds) for details.
///
/// Calling it again with the same `name` overwrites the earlier bundle.
///
/// # Errors
///
/// Returns an [`Error`] when:
///
/// - `name` is not a plain Rust identifier (ASCII letters, digits and `_`,
///   not starting with a digit), since it must match the `bundled!` ident;
/// - `CARGO_MANIFEST_DIR` or `OUT_DIR` is unset, which means it was not
///   called from a build script;
/// - in a release build, the directory is missing, is not a directory, or
///   cannot be read;
/// - the generated file cannot be written to `OUT_DIR`.
///
/// # Examples
///
/// In `build.rs`, with the name chosen at build time:
///
/// ```no_run
/// # #![allow(clippy::needless_doctest_main)]
/// fn main() {
///     let theme = std::env::var("APP_THEME").unwrap_or_else(|_| "light".to_owned());
///     println!("cargo:rerun-if-env-changed=APP_THEME");
///     if let Err(error) = ruse_static_build::bundle("theme", format!("themes/{theme}")) {
///         panic!("could not bundle the theme: {error}");
///     }
/// }
/// ```
///
/// The name is checked before anything else:
///
/// ```
/// let error = ruse_static_build::bundle("web-ui", "web/dist").unwrap_err();
/// assert_eq!(
///     error.to_string(),
///     "`web-ui` is not a valid Rust identifier for an asset bundle name",
/// );
/// ```
pub fn bundle(name: &str, directory: impl AsRef<Path>) -> Result<(), Error> {
    validate_name(name)?;
    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR").ok_or_else(|| {
        Error::new(
            "CARGO_MANIFEST_DIR is not set; call ruse_static_build::bundle from a Cargo build script",
        )
    })?;
    let out_dir = env::var_os("OUT_DIR").ok_or_else(|| {
        Error::new("OUT_DIR is not set; call ruse_static_build::bundle from a Cargo build script")
    })?;

    let directory = directory.as_ref();
    let directory = if directory.is_absolute() {
        directory.to_path_buf()
    } else {
        PathBuf::from(manifest_dir).join(directory)
    };
    let debug_build = env::var("PROFILE").is_ok_and(|value| value == "debug");
    let out_dir = PathBuf::from(out_dir);
    let generated = generate(&directory, debug_build, &out_dir)?;

    if debug_build {
        // Emit an explicit unrelated watcher so Cargo does not fall back to
        // scanning the whole package, which would make debug builds depend on
        // the frontend output directory changing.
        println!("cargo:rerun-if-changed=Cargo.toml");
    } else {
        for path in &generated.rerun {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    let output = out_dir.join(format!("{PREFIX}{name}{SUFFIX}"));
    fs::write(&output, generated.source)
        .map_err(|error| Error::new(format!("could not write {}: {error}", output.display())))
}

fn validate_name(name: &str) -> Result<(), Error> {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return Err(Error::new("an asset bundle name cannot be empty"));
    };
    let valid = (first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric());
    if !valid {
        return Err(Error::new(format!(
            "`{name}` is not a valid Rust identifier for an asset bundle name"
        )));
    }
    Ok(())
}

#[derive(Debug)]
struct Generated {
    rerun: Vec<PathBuf>,
    source: String,
}

fn generate(directory: &Path, debug_assertions: bool, out_dir: &Path) -> Result<Generated, Error> {
    if debug_assertions {
        let mut source = String::new();
        source.push_str("// @generated by ruse-static-build.\n");
        source.push_str("{\n    #[allow(unused_qualifications)]\n");
        writeln!(
            source,
            "    let __ruse_static_assets = ruse_static::StaticAssets::disk({:?});",
            directory.to_string_lossy()
        )
        .expect("writing to a String cannot fail");
        source.push_str("    __ruse_static_assets\n}");

        return Ok(Generated {
            rerun: Vec::new(),
            source,
        });
    }

    let mut rerun = vec![directory.to_path_buf()];
    let mut files = Vec::new();

    match fs::metadata(directory) {
        Ok(metadata) if metadata.is_dir() => {
            collect_files(directory, directory, &mut files, &mut rerun)?;
        }
        Ok(_) => {
            return Err(Error::new(format!(
                "`{}` is not a directory",
                directory.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::new(format!(
                "`{}` does not exist; build the static assets before compiling a release binary",
                directory.display()
            )));
        }
        Err(error) => {
            return Err(Error::new(format!(
                "could not read `{}`: {error}",
                directory.display()
            )));
        }
    }

    files.sort();

    #[cfg(feature = "brotli")]
    let source = compress::source(directory, &files, out_dir)?;
    #[cfg(not(feature = "brotli"))]
    let source = {
        let _ = out_dir;
        plain_source(directory, &files)
    };

    Ok(Generated { rerun, source })
}

/// The generated code for a release bundle embedding every file as it is.
#[cfg(not(feature = "brotli"))]
fn plain_source(directory: &Path, files: &[String]) -> String {
    let mut source = String::new();
    source.push_str("// @generated by ruse-static-build.\n");
    source.push_str("{\n    #[allow(unused_qualifications)]\n");
    source.push_str("    let __ruse_static_assets = ruse_static::StaticAssets::embedded(&[\n");
    for relative in files {
        let absolute = directory.join(relative);
        writeln!(
            source,
            "        ruse_static::EmbeddedFile {{ path: {relative:?}, bytes: include_bytes!({:?}) }},",
            absolute.to_string_lossy()
        )
        .expect("writing to a String cannot fail");
    }
    source.push_str("    ]);\n    __ruse_static_assets\n}");
    source
}

fn collect_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<String>,
    rerun: &mut Vec<PathBuf>,
) -> Result<(), Error> {
    let entries = fs::read_dir(directory).map_err(|error| {
        Error::new(format!("could not read `{}`: {error}", directory.display()))
    })?;

    for entry in entries {
        let entry = entry.map_err(|error| {
            Error::new(format!(
                "could not read an entry in `{}`: {error}",
                directory.display()
            ))
        })?;
        let path = entry.path();
        if path.is_dir() {
            rerun.push(path.clone());
            collect_files(root, &path, files, rerun)?;
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("a walked path is inside the asset directory")
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            rerun.push(path);
            files.push(relative);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{generate, validate_name};

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(files: &[(&str, &str)]) -> Self {
            let root = std::env::temp_dir().join(format!(
                "ruse-static-build-test-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            for (path, contents) in files {
                let path = root.join(path);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(path, contents).unwrap();
            }
            Self(root)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn contains_path(paths: &[PathBuf], expected: &Path) -> bool {
        paths.iter().any(|path| path == expected)
    }

    #[test]
    fn embeds_files_and_tracks_them_for_rebuilds() {
        let site = TempDir::new(&[
            ("index.html", "<html></html>"),
            ("assets/app.js", "console.log('ok')"),
        ]);
        let out = TempDir::new(&[]);

        let generated = generate(&site.0, false, &out.0).unwrap();
        if cfg!(feature = "brotli") {
            assert!(
                generated
                    .source
                    .contains("ruse_static::__embedded_with_brotli!")
            );
        } else {
            assert!(generated.source.contains("StaticAssets::embedded(&["));
        }
        assert!(generated.source.contains("\"assets/app.js\""));
        assert!(generated.source.contains("\"index.html\""));
        assert!(generated.source.contains("include_bytes!"));
        assert!(contains_path(&generated.rerun, &site.0));
        assert!(contains_path(&generated.rerun, &site.0.join("index.html")));
        assert!(contains_path(
            &generated.rerun,
            &site.0.join("assets/app.js")
        ));
    }

    #[test]
    fn debug_generation_does_not_embed_or_watch_assets() {
        let site = TempDir::new(&[("index.html", "<html></html>")]);

        let generated = generate(&site.0, true, &site.0).unwrap();
        assert!(generated.source.contains("StaticAssets::disk"));
        assert!(!generated.source.contains("StaticAssets::embedded"));
        assert!(!generated.source.contains("include_bytes!"));
        assert_eq!(generated.rerun.len(), 0);
    }

    #[test]
    fn missing_directory_is_allowed_for_debug_but_not_release() {
        let root = std::env::temp_dir().join(format!(
            "ruse-static-build-missing-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));

        let generated = generate(&root, true, &root).unwrap();
        assert!(generated.source.contains("StaticAssets::disk"));
        assert_eq!(generated.rerun.len(), 0);

        let error = generate(&root, false, &root).unwrap_err();
        assert!(error.to_string().contains("does not exist"));
    }

    #[cfg(feature = "brotli")]
    #[test]
    fn compresses_files_that_shrink() {
        let script = "console.log('hello, world');\n".repeat(200);
        let site = TempDir::new(&[
            ("app.js", script.as_str()),
            ("tiny.txt", "hi"),
            ("logo.png", script.as_str()),
        ]);
        let out = TempDir::new(&[]);

        let generated = generate(&site.0, false, &out.0).unwrap();
        let line = |path: &str| {
            generated
                .source
                .lines()
                .find(|line| line.contains(&format!("path: \"{path}\"")))
                .unwrap()
                .to_owned()
        };
        // Compressible and large enough to shrink by a tenth.
        let app = line("app.js");
        assert!(app.contains("BrotliFile"), "{app}");
        assert!(app.contains(&format!("len: {}", script.len())), "{app}");
        let hash = super::compress::hex(&<sha2::Sha256 as sha2::Digest>::digest(script.as_bytes()));
        assert!(app.contains(&format!("etag: \"\\\"{hash}\\\"\"")), "{app}");
        let compressed = fs::read(
            out.0
                .join(super::compress::BROTLI_DIR)
                .join(format!("{hash}.br")),
        )
        .unwrap();
        let mut decompressed = Vec::new();
        brotli::BrotliDecompress(&mut &compressed[..], &mut decompressed).unwrap();
        assert_eq!(decompressed, script.as_bytes());
        // Too small to shrink, or already compressed by its type.
        assert!(line("tiny.txt").contains("EmbeddedFile"));
        assert!(line("logo.png").contains("EmbeddedFile"));

        // A second build reuses the cached output.
        let again = generate(&site.0, false, &out.0).unwrap();
        assert_eq!(again.source, generated.source);
    }

    #[test]
    fn bundle_names_are_rust_identifiers() {
        assert!(validate_name("web").is_ok());
        assert!(validate_name("web_assets").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("web-assets").is_err());
        assert!(validate_name("1web").is_err());
    }
}
