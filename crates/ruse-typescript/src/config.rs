//! Options for TypeScript generation.

/// How 64-bit integers are exported.
///
/// `specta-typescript` refuses to export `usize`, `isize`, `i64`, `u64`,
/// `i128`, `u128` and `f128` by default, because a JavaScript `number` can't
/// hold them exactly. Choose a representation here, or opt an individual field
/// in with `#[specta(type = specta_typescript::BigInt)]` (or `Number`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Bigint {
    /// Fail generation when a 64-bit integer is exported.
    ///
    /// This is `specta-typescript`'s default and the default here.
    #[default]
    Forbid,
    /// Export them as TypeScript `number`.
    ///
    /// Values above `2^53 - 1` lose precision. Pick this only when the runtime
    /// already sends them as JSON numbers and accepts the loss.
    Number,
    /// Export them as TypeScript `bigint`.
    ///
    /// A `bigint` survives JSON only when the server sends the value as a
    /// string and the caller converts it; Ruse's JSON encoder sends it as a
    /// number, so this is for APIs that do that conversion themselves.
    BigInt,
}

/// Options for [`generate`](crate::generate).
///
/// `Config::default()` matches `specta-typescript`'s defaults, except that the
/// generated file has a Ruse header instead of Specta's.
#[derive(Clone, Debug, Default)]
pub struct Config {
    header: Option<String>,
    bigint: Bigint,
}

impl Config {
    /// Creates the default configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Prepends `header` to the generated file.
    ///
    /// Use it for a licence header or a lint directive such as
    /// `// eslint-disable`.
    #[must_use]
    pub fn header(mut self, header: impl Into<String>) -> Self {
        self.header = Some(header.into());
        self
    }

    /// Chooses how 64-bit integers are exported.
    ///
    /// See [`Bigint`] for the trade-offs. The default, [`Bigint::Forbid`],
    /// reports an error from `specta-typescript`.
    #[must_use]
    pub fn bigint(mut self, bigint: Bigint) -> Self {
        self.bigint = bigint;
        self
    }

    pub(crate) fn header_text(&self) -> Option<&str> {
        self.header.as_deref()
    }

    pub(crate) const fn bigint_value(&self) -> Bigint {
        self.bigint
    }
}
