/// The HTTP method an endpoint responds to.
///
/// Each variant has a constructor on [`Endpoint`](crate::Endpoint), such as
/// [`Endpoint::get`](crate::Endpoint::get), and
/// [`ErasedEndpoint::method`](crate::ErasedEndpoint::method) reads it back.
/// Requests with any other method, such as `TRACE` or `CONNECT`, never
/// match an endpoint.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Method, Responses};
///
/// const PING: Endpoint = Endpoint::head("ping", "/ping");
///
/// let ping = PING.handle(|_req| async { Ok(Responses::empty()) });
/// assert_eq!(ping.method(), Method::Head);
/// assert_eq!(ping.method().as_str(), "HEAD");
/// assert!(ping.method().is_bodyless());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `PATCH`.
    Patch,
    /// `DELETE`.
    Delete,
    /// `HEAD`.
    Head,
    /// `OPTIONS`.
    Options,
}

impl Method {
    /// The method as it appears on the wire, for example `"GET"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
        }
    }

    /// Whether the method must not have a request body.
    ///
    /// `GET`, `HEAD` and `OPTIONS` take their input from the query string
    /// instead of a payload. [`Router::validate`](crate::Router::validate)
    /// rejects an endpoint with one of these methods that declares a payload.
    pub const fn is_bodyless(self) -> bool {
        match self {
            Self::Get | Self::Head | Self::Options => true,
            Self::Post | Self::Put | Self::Patch | Self::Delete => false,
        }
    }

    /// Converts an `http` method, returning `None` for methods Ruse doesn't
    /// route.
    #[inline(always)]
    pub(crate) fn from_http(method: &http::Method) -> Option<Self> {
        match method.as_str() {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "PATCH" => Some(Self::Patch),
            "DELETE" => Some(Self::Delete),
            "HEAD" => Some(Self::Head),
            "OPTIONS" => Some(Self::Options),
            _ => None,
        }
    }
}
