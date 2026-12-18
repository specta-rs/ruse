//! Cookies: a `Set-Cookie` value builder and reading the request's
//! `Cookie` header.
//!
//! Endpoints don't declare cookies as an input part, matching Effect's
//! `HttpApi`. A handler reads them with
//! [`Request::cookie`](crate::Request::cookie), and sets them with
//! [`ResponseExt::set_cookie`](crate::ResponseExt::set_cookie).

use std::{fmt, time::Duration};

use http::{HeaderMap, HeaderValue, header};

/// How a cookie is attached to cross-site requests.
///
/// It maps to the `SameSite` attribute of `Set-Cookie`; set it with
/// [`Cookie::same_site`]. Without one, browsers apply their own default,
/// usually `Lax`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SameSite {
    /// Sent only in same-site requests: `SameSite=Strict`.
    Strict,
    /// Sent in same-site requests and on top-level cross-site navigation:
    /// `SameSite=Lax`.
    Lax,
    /// Sent in every request: `SameSite=None`.
    ///
    /// [`Cookie`] adds `Secure` automatically, because browsers reject
    /// `SameSite=None` without it.
    None,
}

impl SameSite {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }
}

impl fmt::Display for SameSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A `Set-Cookie` value.
///
/// Build one in a handler and attach it with
/// [`ResponseExt::set_cookie`](crate::ResponseExt::set_cookie). Its
/// [`Display`](std::fmt::Display) impl is the header value:
///
/// ```
/// use std::time::Duration;
///
/// use ruse::{Cookie, SameSite, Input};
///
/// let cookie = Cookie::new("session", "abc")
///     .path("/")
///     .http_only(true)
///     .secure(true)
///     .same_site(SameSite::Lax)
///     .max_age(Duration::from_secs(60 * 60));
/// assert_eq!(
///     cookie.to_string(),
///     "session=abc; Path=/; Max-Age=3600; Secure; HttpOnly; SameSite=Lax",
/// );
/// ```
///
/// The name must be an RFC 6265 token; an invalid name is a programming
/// error and panics. The value and the `Path` and `Domain` attributes are
/// percent-encoded where they contain bytes a cookie can't carry, so untrusted
/// values can't break out of the value or inject another header.
/// [`Request::cookie`](crate::Request::cookie) decodes them again:
///
/// ```
/// use ruse::Cookie;
///
/// let cookie = Cookie::new("greeting", "hello; world");
/// assert_eq!(cookie.to_string(), "greeting=hello%3B%20world");
/// ```
///
/// To remove a cookie, send it again with the same name, path and domain and
/// a zero [`max_age`](Self::max_age).
///
/// Cookies aren't an endpoint input part: a handler reads the request's
/// with [`Request::cookie`](crate::Request::cookie).
///
/// # Examples
///
/// Setting a session cookie, then reading it back on a later request:
///
/// ```
/// use std::time::Duration;
///
/// use ruse::{Cookie, Endpoint, ResponseExt, Responses, Router, SameSite, client::Args, response, Input};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct Session { user_id: u32 }
///
/// const SIGN_IN: Endpoint<Input, response::Ok<Session>> = Endpoint::post("signIn", "/session");
/// const WHO_AM_I: Endpoint<Input, response::Ok<Session>> = Endpoint::get("whoAmI", "/session");
///
/// fn router() -> Router {
///     Router::new()
///         .with(SIGN_IN.handle(|_req| async {
///             let cookie = Cookie::new("session", "42")
///                 .path("/")
///                 .http_only(true)
///                 .same_site(SameSite::Lax)
///                 .max_age(Duration::from_secs(60 * 60));
///             Ok(Responses::new(Session { user_id: 42 }).set_cookie(cookie))
///         }))
///         .with(WHO_AM_I.handle(|req| async move {
///             let user_id = req.cookie("session").and_then(|id| id.parse().ok()).unwrap_or(0);
///             Ok(Responses::new(Session { user_id }))
///         }))
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let client = ruse::test::client(router());
///
/// let (_, parts) = SIGN_IN.call_with_raw(&client, Args::default()).await.unwrap();
/// assert_eq!(
///     parts.headers["set-cookie"],
///     "session=42; Path=/; Max-Age=3600; HttpOnly; SameSite=Lax",
/// );
///
/// // A browser sends it back in the `Cookie` header.
/// let request = http::Request::get("/session")
///     .header("cookie", "theme=dark; session=42")
///     .body(ruse::Body::empty())
///     .unwrap();
/// let response = router().handle(request).await;
/// let body = response.into_body().collect().await.unwrap();
/// assert_eq!(&body[..], br#"{"user_id":42}"#);
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    name: String,
    value: String,
    path: Option<String>,
    domain: Option<String>,
    max_age: Option<Duration>,
    expires: Option<i64>,
    http_only: bool,
    secure: bool,
    same_site: Option<SameSite>,
}

impl Cookie {
    /// A cookie named `name` with `value`.
    ///
    /// # Panics
    ///
    /// Panics if `name` is empty or contains a byte that isn't allowed in an
    /// RFC 6265 cookie name, such as a space, `=` or `;`:
    ///
    /// ```should_panic
    /// ruse::Cookie::new("my session", "abc");
    /// ```
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        assert!(
            !name.is_empty() && name.bytes().all(is_token),
            "a cookie name must be a non-empty RFC 6265 token, got `{name}`"
        );
        Self {
            name,
            value: value.into(),
            path: None,
            domain: None,
            max_age: None,
            expires: None,
            http_only: false,
            secure: false,
            same_site: None,
        }
    }

    /// Sets the `Path` attribute, such as `/`.
    ///
    /// Without it, browsers scope the cookie to the request path's directory.
    #[must_use]
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Sets the `Domain` attribute, which also sends the cookie to
    /// subdomains.
    ///
    /// Without it, the cookie is sent only to the host that set it.
    #[must_use]
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self
    }

    /// Sets the `Max-Age` attribute in seconds. Sub-second precision is
    /// dropped.
    ///
    /// Without `Max-Age` or `Expires` the cookie lasts until the browser
    /// session ends. `Duration::ZERO` deletes the cookie.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// let signed_out = ruse::Cookie::new("session", "").path("/").max_age(Duration::ZERO);
    /// assert_eq!(signed_out.to_string(), "session=; Path=/; Max-Age=0");
    /// ```
    #[must_use]
    pub fn max_age(mut self, max_age: Duration) -> Self {
        self.max_age = Some(max_age);
        self
    }

    /// Sets the `Expires` attribute from a Unix timestamp in seconds.
    ///
    /// The date is written in the HTTP date format, in GMT. Browsers prefer
    /// [`max_age`](Self::max_age) when both are set.
    ///
    /// ```
    /// let cookie = ruse::Cookie::new("id", "1").expires_unix(784_111_777);
    /// assert_eq!(cookie.to_string(), "id=1; Expires=Sun, 06 Nov 1994 08:49:37 GMT");
    /// ```
    #[must_use]
    pub fn expires_unix(mut self, seconds: i64) -> Self {
        self.expires = Some(seconds);
        self
    }

    /// Sets the `HttpOnly` attribute, which hides the cookie from scripts.
    #[must_use]
    pub fn http_only(mut self, http_only: bool) -> Self {
        self.http_only = http_only;
        self
    }

    /// Sets the `Secure` attribute, which sends the cookie over HTTPS only.
    ///
    /// [`SameSite::None`] sets it whether or not this is called.
    #[must_use]
    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    /// Sets the `SameSite` attribute.
    ///
    /// [`SameSite::None`] also adds `Secure`, because browsers reject
    /// `SameSite=None` without it.
    ///
    /// ```
    /// use ruse::{Cookie, SameSite, Input};
    ///
    /// let cookie = Cookie::new("id", "1").same_site(SameSite::None);
    /// assert_eq!(cookie.to_string(), "id=1; Secure; SameSite=None");
    /// ```
    #[must_use]
    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.same_site = Some(same_site);
        self
    }

    /// The cookie as a `Set-Cookie` header value.
    ///
    /// This is what [`ResponseExt::set_cookie`](crate::ResponseExt::set_cookie)
    /// sends. It is the same text as the [`Display`](std::fmt::Display)
    /// impl, and it never fails because every unsafe byte is percent-encoded.
    #[must_use]
    pub fn to_header_value(&self) -> HeaderValue {
        HeaderValue::from_str(&self.to_string()).expect("an escaped cookie is a valid header value")
    }
}

impl fmt::Display for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}=", self.name)?;
        write_escaped(f, &self.value)?;
        if let Some(path) = &self.path {
            f.write_str("; Path=")?;
            write_escaped(f, path)?;
        }
        if let Some(domain) = &self.domain {
            f.write_str("; Domain=")?;
            write_escaped(f, domain)?;
        }
        if let Some(expires) = self.expires {
            write!(f, "; Expires={}", http_date(expires))?;
        }
        if let Some(max_age) = self.max_age {
            write!(f, "; Max-Age={}", max_age.as_secs())?;
        }
        if self.secure || self.same_site == Some(SameSite::None) {
            f.write_str("; Secure")?;
        }
        if self.http_only {
            f.write_str("; HttpOnly")?;
        }
        if let Some(same_site) = self.same_site {
            write!(f, "; SameSite={same_site}")?;
        }
        Ok(())
    }
}

/// Parses one `name=value` pair, percent-decoding the value.
///
/// A value in double quotes is unquoted first. Shared by request `Cookie`
/// headers and response `Set-Cookie` helpers.
pub(crate) fn parse_pair(pair: &str) -> Option<(String, String)> {
    let (key, value) = pair.split_once('=')?;
    Some((
        key.trim().to_owned(),
        crate::codec::cookie_decode(unquote(value.trim())),
    ))
}

/// The request's cookies, with their values percent-decoded.
///
/// A request can carry several `Cookie` headers, and each one lists pairs
/// separated by `;`.
pub(crate) fn values(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(parse_pair)
        .collect()
}

/// The first cookie called `name`.
pub(crate) fn find<'a>(cookies: &'a [(String, String)], name: &str) -> Option<&'a str> {
    cookies
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value)
}

/// Whether `byte` is allowed in an RFC 6265 cookie name.
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Writes `value`, percent-encoding every byte a cookie can't carry.
fn write_escaped(f: &mut fmt::Formatter<'_>, value: &str) -> fmt::Result {
    for byte in value.bytes() {
        if is_cookie_octet(byte) {
            f.write_str(&char::from(byte).to_string())?;
        } else {
            write!(f, "%{byte:02X}")?;
        }
    }
    Ok(())
}

/// Whether `byte` is an RFC 6265 `cookie-octet`.
fn is_cookie_octet(byte: u8) -> bool {
    matches!(byte, 0x21 | 0x23..=0x2B | 0x2D..=0x3A | 0x3C..=0x5B | 0x5D..=0x7E)
}

/// Formats a Unix timestamp as an `Expires` date, such as
/// `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date(unix: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    let days = unix.div_euclid(86_400);
    let seconds = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let weekday =
        usize::from(u8::try_from((days + 4).rem_euclid(7)).expect("a weekday number is 0 to 6"));
    let hour = seconds / 3_600;
    let minute = seconds % 3_600 / 60;
    let second = seconds % 60;
    format!(
        "{}, {day:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT",
        WEEKDAYS[weekday],
        MONTHS[(month - 1) as usize]
    )
}

/// The proleptic Gregorian date `(year, month, day)` of a day number since
/// 1970-01-01, by Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era =
        u64::try_from(days - era * 146_097).expect("a day of an era is between 0 and 146096");
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = i64::try_from(year_of_era).expect("a year of an era fits in an i64") + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * month_prime + 2) / 5 + 1)
        .expect("a day of a month is 1 to 31");
    let month = u32::try_from(if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    })
    .expect("a month number is 1 to 12");
    (if month <= 2 { year + 1 } else { year }, month, day)
}
