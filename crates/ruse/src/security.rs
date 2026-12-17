//! Security schemes: credentials a middleware reads and `OpenAPI` documents.
//!
//! A security middleware is an ordinary [`Middleware`] whose
//! [`Security`](crate::Middleware::Security) lists the schemes it accepts.
//! Its layer implements [`SecurityLayer`] and receives the credential
//! already decoded from the request. Supported schemes:
//!
//! | Scheme                 | Sent as                                   | Credential           |
//! |------------------------|-------------------------------------------|----------------------|
//! | [`Bearer<N>`]          | `Authorization: Bearer <token>`           | `Redacted<String>`   |
//! | [`Basic<N>`]           | `Authorization: Basic <base64(user:pass)>` | [`Credentials`]     |
//! | [`ApiKey<N>`]          | a header, query parameter or cookie       | `Redacted<String>`   |
//! | [`OAuth2<N>`]          | `Authorization: Bearer <token>`           | `Redacted<String>`   |
//! | [`OpenIdConnect<N>`]   | `Authorization: Bearer <token>`           | `Redacted<String>`   |
//!
//! `N` is a marker type implementing [`Name`] (and [`ApiKeyName`],
//! [`OAuth2Name`] or [`OpenIdConnectName`] where the scheme needs more): the
//! scheme's key in `OpenAPI`'s `components.securitySchemes`.
//!
//! Security middleware differs from other middleware in two ways:
//!
//! - every endpoint behind it gets an `OpenAPI` security requirement, with
//!   the middleware's [`SCOPES`](crate::Middleware::SCOPES);
//! - a Rust [`Client`](crate::client::Client) must call
//!   [`authenticate::<M>(credential)`](crate::client::Client::authenticate)
//!   before it can call those endpoints. The client then sends the credential
//!   the way the scheme says, and only to endpoints behind `M`. Forgetting it
//!   fails to compile (see
//!   [`Authenticated`](crate::middleware::Authenticated)).
//!
//! As in Effect, a missing or malformed credential decodes to an empty one
//! (an empty token, or empty [`Credentials`]); the layer decides whether
//! that's a `401`. A middleware that lists several schemes accepts any of
//! them: its layer receives a [`one_of`](crate::one_of) enum holding the
//! first scheme the request carries, in declaration order, or the first
//! scheme's empty credential when it carries none.
//!
//! # Examples
//!
//! A group behind a session token, and a client that signs in:
//!
//! ```
//! use http::Response as HttpResponse;
//! use ruse::{
//!     Body, Endpoint, Errors, Group, GroupDef, LayerRequest, Middleware, Next, Responses, Router,
//!     client::{Args, ClientError},
//!     errors, response,
//!     security::{Bearer, CredentialOf, Name, Redacted, SecurityLayer},
//! };
//!
//! /// The signed-in user, provided by `SessionAuth`.
//! struct Session {
//!     user: String,
//! }
//!
//! /// Names the scheme in `OpenAPI`.
//! struct SessionToken;
//! impl Name for SessionToken {
//!     const NAME: &'static str = "session";
//!     const DESCRIPTION: Option<&'static str> = Some("A session token from /login");
//! }
//!
//! struct SessionAuth;
//! impl Middleware for SessionAuth {
//!     type Provides = (Session,);
//!     type Requires = ();
//!     type Errors = response::Of<errors::Unauthorized>;
//!     type Security = (Bearer<SessionToken>,);
//! }
//!
//! struct SessionAuthLayer;
//! impl SecurityLayer for SessionAuthLayer {
//!     type Middleware = SessionAuth;
//!
//!     async fn authenticate(
//!         &self,
//!         token: CredentialOf<SessionAuth>,
//!         request: LayerRequest,
//!         next: Next<SessionAuth>,
//!     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
//!         // A real layer would look the token up in a session store.
//!         let Some(user) = token.expose().strip_prefix("token-") else {
//!             return Err(Errors::new(errors::Unauthorized));
//!         };
//!         let session = Session { user: user.to_owned() };
//!         Ok(next.run(request, (session,)).await)
//!     }
//! }
//!
//! struct Users;
//! impl GroupDef for Users {
//!     const ID: &'static str = "users";
//!     type Api = ();
//!     type Middleware = (SessionAuth,);
//! }
//!
//! const ME: Endpoint<(), response::Ok<String>, (), Users> = Endpoint::get("me", "/me");
//!
//! fn app() -> Router {
//!     Router::new().group(
//!         Group::<Users>::new()
//!             .middleware(SessionAuthLayer)
//!             .with(ME.handle(|req| async move {
//!                 let session: &Session = req.provided.get();
//!                 Ok(Responses::new(session.user.clone()))
//!             })),
//!     )
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let none = || Args::new((), (), (), ruse::NoPayload);
//!
//! // Without `authenticate`, `ME.call(&client, ..)` doesn't compile.
//! let client = ruse::test::client(app())
//!     .authenticate::<SessionAuth>(Redacted::new("token-ferris".to_owned()));
//! let me = ME.call(&client, none()).await.unwrap();
//! assert_eq!(me.take::<String, _>().unwrap(), "ferris");
//!
//! let client = ruse::test::client(app())
//!     .authenticate::<SessionAuth>(Redacted::new("forged".to_owned()));
//! let Err(ClientError::Declared(errors)) = ME.call(&client, none()).await else {
//!     panic!("expected a 401");
//! };
//! assert!(errors.is::<errors::Unauthorized, _>());
//! # }
//! ```
//!
//! [`ruse-openapi`](https://docs.rs/ruse-openapi) documents `session` as an
//! HTTP bearer scheme and adds `security: [{"session": []}]` to `GET /me`,
//! alongside its `401` response.
use std::{fmt, future::Future, marker::PhantomData};

use base64::Engine as _;
use http::{Response as HttpResponse, header};

use crate::{
    body::Body,
    codec,
    cookie::{self, Cookie},
    middleware::{
        Layer, LayerRequest, Middleware, Next,
        list::{Cons, List},
    },
    one_of::{Four, Three, Two},
    union::Errors,
};

/// A value that never shows up in `Debug` output or logs.
///
/// Credentials are wrapped in it. It deliberately implements neither
/// `Serialize` nor `specta::Type`, so a credential can't end up in a
/// response or a schema by accident. Comparing two values isn't constant
/// time; compare secrets with a constant-time function.
///
/// ```
/// use ruse::security::Redacted;
///
/// let token = Redacted::new("s3cret".to_owned());
/// assert_eq!(format!("{token:?}"), "Redacted(..)");
/// assert_eq!(token.expose(), "s3cret");
/// assert_eq!(token.into_inner(), "s3cret");
/// ```
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    /// Wraps a secret.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The secret, for the code that has to use it.
    pub fn expose(&self) -> &T {
        &self.0
    }

    /// The secret, unwrapped.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Redacted(..)")
    }
}

/// A username and password from HTTP Basic authentication: the credential of
/// a [`Basic`] scheme.
///
/// A missing or malformed `Authorization` header decodes to the default,
/// with both fields empty. The password is [`Redacted`], so `Debug` output
/// shows only the username.
///
/// ```
/// use ruse::security::{Credentials, Redacted};
///
/// let credentials = Credentials {
///     username: "ferris".to_owned(),
///     password: Redacted::new("hunter2".to_owned()),
/// };
/// assert!(!format!("{credentials:?}").contains("hunter2"));
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    /// The username, empty when the request has none.
    pub username: String,
    /// The password, empty when the request has none.
    pub password: Redacted<String>,
}

/// Names a security scheme: its `OpenAPI` key and description.
///
/// Implement it on a marker type and use it as a scheme's parameter, such as
/// `Bearer<SessionToken>`. Two schemes with the same name but different
/// definitions are an error when the `OpenAPI` document is generated.
///
/// ```
/// use ruse::security::{Bearer, Name, Scheme, SchemeKind};
///
/// struct AccessToken;
/// impl Name for AccessToken {
///     const NAME: &'static str = "accessToken";
///     const DESCRIPTION: Option<&'static str> = Some("A JWT from the identity provider");
///     const FORMAT: Option<&'static str> = Some("JWT");
/// }
///
/// let meta = <Bearer<AccessToken> as Scheme>::META;
/// assert_eq!(meta.name, "accessToken");
/// assert_eq!(meta.kind, SchemeKind::Bearer { format: Some("JWT") });
/// ```
pub trait Name: 'static {
    /// The key in `components.securitySchemes`, and the name used in each
    /// operation's `security` requirement.
    const NAME: &'static str;
    /// The scheme's description.
    const DESCRIPTION: Option<&'static str> = None;
    /// The `bearerFormat` of a [`Bearer`] scheme, such as `"JWT"`. Ignored
    /// by other schemes. Documentation only: the token isn't validated.
    const FORMAT: Option<&'static str> = None;
}

/// Where an [`ApiKey`] is sent: [`ApiKeyName::LOCATION`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApiKeyIn {
    /// A request header.
    Header,
    /// A query parameter.
    Query,
    /// A cookie.
    Cookie,
}

impl ApiKeyIn {
    /// The `OpenAPI` `in` value: `header`, `query` or `cookie`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Header => "header",
            Self::Query => "query",
            Self::Cookie => "cookie",
        }
    }
}

/// Names an [`ApiKey`] scheme and says where the key is sent.
///
/// # Examples
///
/// A key in the `x-api-key` header, which the client sends once it has
/// authenticated:
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{
///     Body, Endpoint, Errors, LayerRequest, Middleware, Next, Responses, Router, With,
///     client::Args,
///     errors, response,
///     security::{ApiKey, ApiKeyIn, ApiKeyName, CredentialOf, Name, Redacted, SecurityLayer},
/// };
///
/// struct ServiceKey;
/// impl Name for ServiceKey {
///     const NAME: &'static str = "serviceKey";
/// }
/// impl ApiKeyName for ServiceKey {
///     const KEY: &'static str = "x-api-key";
///     const LOCATION: ApiKeyIn = ApiKeyIn::Header;
/// }
///
/// struct Service;
/// impl Middleware for Service {
///     type Provides = ();
///     type Requires = ();
///     type Errors = response::Of<errors::Unauthorized>;
///     type Security = (ApiKey<ServiceKey>,);
/// }
///
/// struct ServiceLayer {
///     key: String,
/// }
///
/// impl SecurityLayer for ServiceLayer {
///     type Middleware = Service;
///
///     async fn authenticate(
///         &self,
///         key: CredentialOf<Service>,
///         request: LayerRequest,
///         next: Next<Service>,
///     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
///         if *key.expose() != self.key {
///             return Err(Errors::new(errors::Unauthorized));
///         }
///         Ok(next.run(request, ()).await)
///     }
/// }
///
/// const SYNC: Endpoint<(), response::Ok<String>, (), With<(), (Service,)>> =
///     Endpoint::post("sync", "/sync");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let layer = ServiceLayer { key: "k-123".to_owned() };
/// let router = Router::new().with(SYNC.handle_with((layer,), |_req| async {
///     Ok(Responses::new("synced".to_owned()))
/// }));
///
/// let client = ruse::test::client(router)
///     .authenticate::<Service>(Redacted::new("k-123".to_owned()));
/// let synced = SYNC.call(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap();
/// assert_eq!(synced.take::<String, _>().unwrap(), "synced");
/// # }
/// ```
pub trait ApiKeyName: Name {
    /// The header, query parameter or cookie name.
    const KEY: &'static str;
    /// Where the key is sent.
    const LOCATION: ApiKeyIn;
}

/// One OAuth 2.0 flow, for `OpenAPI`.
///
/// Build one with [`authorization_code`](Self::authorization_code), or a
/// struct literal for the other flows, and put it in [`OAuthFlows`]. See
/// [`OAuth2Name`] for an example.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OAuthFlow {
    /// The authorization endpoint (`implicit` and `authorizationCode` flows).
    pub authorization_url: Option<&'static str>,
    /// The token endpoint (`password`, `clientCredentials` and
    /// `authorizationCode` flows).
    pub token_url: Option<&'static str>,
    /// The refresh endpoint.
    pub refresh_url: Option<&'static str>,
    /// Every scope this flow accepts, with its description.
    pub scopes: &'static [(&'static str, &'static str)],
}

impl OAuthFlow {
    /// An `authorizationCode` flow with no refresh endpoint and no scopes.
    pub const fn authorization_code(
        authorization_url: &'static str,
        token_url: &'static str,
    ) -> Self {
        Self {
            authorization_url: Some(authorization_url),
            token_url: Some(token_url),
            refresh_url: None,
            scopes: &[],
        }
    }

    /// Sets the refresh endpoint, often the token endpoint.
    #[must_use]
    pub const fn refresh_url(mut self, url: &'static str) -> Self {
        self.refresh_url = Some(url);
        self
    }

    /// Sets the flow's scopes and their descriptions, as
    /// `(scope, description)` pairs.
    ///
    /// These are the scopes the flow offers. The scopes an endpoint requires
    /// come from its middleware's [`SCOPES`](crate::Middleware::SCOPES).
    #[must_use]
    pub const fn scopes(mut self, scopes: &'static [(&'static str, &'static str)]) -> Self {
        self.scopes = scopes;
        self
    }
}

/// The OAuth 2.0 flows a scheme advertises, for `OpenAPI`:
/// [`OAuth2Name::FLOWS`].
///
/// The default advertises none. Set the flows the authorization server
/// supports, with a struct literal or
/// [`authorization_code`](Self::authorization_code).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct OAuthFlows {
    /// The `implicit` flow.
    pub implicit: Option<OAuthFlow>,
    /// The `password` flow.
    pub password: Option<OAuthFlow>,
    /// The `clientCredentials` flow.
    pub client_credentials: Option<OAuthFlow>,
    /// The `authorizationCode` flow.
    pub authorization_code: Option<OAuthFlow>,
}

impl OAuthFlows {
    /// Flows with only `authorizationCode` set.
    pub const fn authorization_code(flow: OAuthFlow) -> Self {
        Self {
            implicit: None,
            password: None,
            client_credentials: None,
            authorization_code: Some(flow),
        }
    }
}

/// How a scheme is sent, for `OpenAPI`: the `kind` of a [`SchemeMeta`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
// Every value lives in a `const` `Scheme::META`, so boxing the large OAuth
// variant would only cost the `const` construction and save nothing.
#[allow(clippy::large_enum_variant)]
pub enum SchemeKind {
    /// `Authorization: Bearer <token>`.
    Bearer {
        /// The `bearerFormat`.
        format: Option<&'static str>,
    },
    /// `Authorization: Basic <base64(username:password)>`.
    Basic,
    /// A key in a header, query parameter or cookie.
    ApiKey {
        /// The header, query parameter or cookie name.
        key: &'static str,
        /// Where it's sent.
        location: ApiKeyIn,
    },
    /// OAuth 2.0 (`authorizationCode` and other flows).
    OAuth2 {
        /// The flows the authorization server supports.
        flows: OAuthFlows,
    },
    /// `OpenID` Connect discovery.
    OpenIdConnect {
        /// The `OpenID` Connect discovery document URL.
        url: &'static str,
    },
}

/// A scheme's runtime description: what `OpenAPI` exporters read.
///
/// Every [`Scheme`] has one as [`Scheme::META`]. A handled endpoint lists
/// its security middleware's with
/// [`ErasedEndpoint::security`](crate::ErasedEndpoint::security).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SchemeMeta {
    /// The key in `components.securitySchemes`.
    pub name: &'static str,
    /// The description.
    pub description: Option<&'static str>,
    /// How it's sent.
    pub kind: SchemeKind,
}

/// A security scheme: how a credential is read from a request.
///
/// Implemented by [`Bearer`], [`Basic`], [`ApiKey`], [`OAuth2`] and
/// [`OpenIdConnect`]. It decodes the credential on the server (for a
/// [`SecurityLayer`]) and sends it from the client (for
/// [`Client::authenticate`](crate::client::Client::authenticate)). Users
/// never implement it.
pub trait Scheme: 'static {
    /// The scheme's description.
    const META: SchemeMeta;
    /// The decoded credential.
    type Credential: Send + Sync + 'static;

    /// Reads the credential, or an empty one when it's missing or malformed.
    ///
    /// `Authorization` schemes are matched case-insensitively.
    fn decode(request: &LayerRequest) -> Self::Credential;

    /// Whether the request carried the credential.
    fn present(credential: &Self::Credential) -> bool;

    /// Sends the credential with an outgoing client request.
    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>);
}

/// Sets `Authorization: {scheme} {parameters}`.
fn set_authorization(request: &mut http::Request<Body>, scheme: &str, parameters: &str) {
    if let Ok(value) = http::HeaderValue::from_str(&format!("{scheme} {parameters}")) {
        request.headers_mut().insert(header::AUTHORIZATION, value);
    }
}

/// `Authorization: Bearer <token>` (RFC 6750). The credential is the token,
/// as a [`Redacted<String>`](Redacted).
///
/// `N` names the scheme; see [`Name`]. A request without a bearer token
/// decodes to an empty token. See the [module documentation](self) for a
/// complete example.
pub struct Bearer<N>(PhantomData<fn() -> N>);

/// `Authorization: Basic <credentials>` (RFC 7617). The credential is
/// [`Credentials`].
///
/// `N` names the scheme; see [`Name`]. The header's base64 is decoded and
/// split at the first `:`; anything malformed decodes to empty
/// [`Credentials`].
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{
///     Body, Endpoint, Errors, LayerRequest, Middleware, Next, Responses, Router, With,
///     client::Args,
///     errors, response,
///     security::{Basic, CredentialOf, Credentials, Name, Redacted, SecurityLayer},
/// };
///
/// struct Admin;
/// impl Name for Admin {
///     const NAME: &'static str = "admin";
/// }
///
/// struct AdminAuth;
/// impl Middleware for AdminAuth {
///     type Provides = ();
///     type Requires = ();
///     type Errors = response::Of<errors::Unauthorized>;
///     type Security = (Basic<Admin>,);
/// }
///
/// struct AdminAuthLayer;
/// impl SecurityLayer for AdminAuthLayer {
///     type Middleware = AdminAuth;
///
///     async fn authenticate(
///         &self,
///         credentials: CredentialOf<AdminAuth>,
///         request: LayerRequest,
///         next: Next<AdminAuth>,
///     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
///         if credentials.username != "admin" || credentials.password.expose() != "hunter2" {
///             return Err(Errors::new(errors::Unauthorized));
///         }
///         Ok(next.run(request, ()).await)
///     }
/// }
///
/// const STATS: Endpoint<(), response::Ok<u32>, (), With<(), (AdminAuth,)>> =
///     Endpoint::get("stats", "/stats");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(STATS.handle_with((AdminAuthLayer,), |_req| async {
///     Ok(Responses::new(42))
/// }));
/// let client = ruse::test::client(router).authenticate::<AdminAuth>(Credentials {
///     username: "admin".to_owned(),
///     password: Redacted::new("hunter2".to_owned()),
/// });
/// let stats = STATS.call(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap();
/// assert_eq!(stats.take::<u32, _>().unwrap(), 42);
/// # }
/// ```
pub struct Basic<N>(PhantomData<fn() -> N>);

/// A key in a header, query parameter or cookie. The credential is the key,
/// as a [`Redacted<String>`](Redacted).
///
/// `N` names the scheme and says where the key is sent; see
/// [`ApiKeyName`] for an example. A request without the key decodes to an
/// empty one.
pub struct ApiKey<N>(PhantomData<fn() -> N>);

/// Names an [`OAuth2`] security scheme and its flows.
///
/// ```
/// use ruse::{
///     Middleware,
///     security::{Name, OAuth2, OAuth2Name, OAuthFlow, OAuthFlows},
/// };
///
/// struct Oauth;
/// impl Name for Oauth {
///     const NAME: &'static str = "oauth";
/// }
/// impl OAuth2Name for Oauth {
///     const FLOWS: OAuthFlows = OAuthFlows::authorization_code(
///         OAuthFlow::authorization_code("/oauth/authorize", "/oauth/token")
///             .refresh_url("/oauth/token")
///             .scopes(&[("deployments:read", "Read deployments")]),
///     );
/// }
///
/// /// Requires a token with the `deployments:read` scope.
/// struct ReadDeployments;
/// impl Middleware for ReadDeployments {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = (OAuth2<Oauth>,);
///     const SCOPES: &'static [&'static str] = &["deployments:read"];
/// }
/// ```
pub trait OAuth2Name: Name {
    /// The OAuth 2.0 flows the scheme advertises.
    const FLOWS: OAuthFlows;
}

/// Names an [`OpenIdConnect`] security scheme.
///
/// ```
/// use ruse::security::{Name, OpenIdConnectName};
///
/// struct Oidc;
/// impl Name for Oidc {
///     const NAME: &'static str = "oidc";
/// }
/// impl OpenIdConnectName for Oidc {
///     const URL: &'static str = "https://idp.example/.well-known/openid-configuration";
/// }
/// ```
pub trait OpenIdConnectName: Name {
    /// The `OpenID` Connect discovery document URL.
    const URL: &'static str;
}

/// An OAuth 2.0 bearer token scheme (RFC 6749). The credential is the token,
/// extracted like [`Bearer`].
///
/// It differs from [`Bearer`] only in `OpenAPI`, where it advertises the
/// flows of [`OAuth2Name::FLOWS`] and the scopes of the middleware's
/// [`SCOPES`](crate::Middleware::SCOPES). Ruse doesn't validate the token or
/// its scopes; the layer does.
pub struct OAuth2<N>(PhantomData<fn() -> N>);

/// An `OpenID` Connect bearer token scheme. The credential is the token,
/// extracted like [`Bearer`].
///
/// It differs from [`Bearer`] only in `OpenAPI`, where it points at the
/// discovery document of [`OpenIdConnectName::URL`].
pub struct OpenIdConnect<N>(PhantomData<fn() -> N>);

macro_rules! debug_marker {
    ($($name:ident),+) => {$(
        impl<N> fmt::Debug for $name<N> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    )+};
}

debug_marker!(Bearer, Basic, ApiKey, OAuth2, OpenIdConnect);

/// The parameters of an `Authorization` header with the auth scheme
/// `scheme`, matched case-insensitively (RFC 9110 §11.1).
fn authorization<'a>(request: &'a LayerRequest, scheme: &str) -> Option<&'a str> {
    let value = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .trim();
    let split = value.find([' ', '\t'])?;
    let (name, rest) = value.split_at(split);
    name.eq_ignore_ascii_case(scheme).then(|| rest.trim_start())
}

impl<N: Name> Scheme for Bearer<N> {
    const META: SchemeMeta = SchemeMeta {
        name: N::NAME,
        description: N::DESCRIPTION,
        kind: SchemeKind::Bearer { format: N::FORMAT },
    };
    type Credential = Redacted<String>;

    fn decode(request: &LayerRequest) -> Self::Credential {
        Redacted(
            authorization(request, "bearer")
                .unwrap_or_default()
                .to_owned(),
        )
    }

    fn present(credential: &Self::Credential) -> bool {
        !credential.0.is_empty()
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        set_authorization(request, "Bearer", &credential.0);
    }
}

impl<N: OAuth2Name> Scheme for OAuth2<N> {
    const META: SchemeMeta = SchemeMeta {
        name: N::NAME,
        description: N::DESCRIPTION,
        kind: SchemeKind::OAuth2 { flows: N::FLOWS },
    };
    type Credential = Redacted<String>;

    fn decode(request: &LayerRequest) -> Self::Credential {
        Redacted(
            authorization(request, "bearer")
                .unwrap_or_default()
                .to_owned(),
        )
    }

    fn present(credential: &Self::Credential) -> bool {
        !credential.0.is_empty()
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        set_authorization(request, "Bearer", &credential.0);
    }
}

impl<N: OpenIdConnectName> Scheme for OpenIdConnect<N> {
    const META: SchemeMeta = SchemeMeta {
        name: N::NAME,
        description: N::DESCRIPTION,
        kind: SchemeKind::OpenIdConnect { url: N::URL },
    };
    type Credential = Redacted<String>;

    fn decode(request: &LayerRequest) -> Self::Credential {
        Redacted(
            authorization(request, "bearer")
                .unwrap_or_default()
                .to_owned(),
        )
    }

    fn present(credential: &Self::Credential) -> bool {
        !credential.0.is_empty()
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        set_authorization(request, "Bearer", &credential.0);
    }
}

impl<N: Name> Scheme for Basic<N> {
    const META: SchemeMeta = SchemeMeta {
        name: N::NAME,
        description: N::DESCRIPTION,
        kind: SchemeKind::Basic,
    };
    type Credential = Credentials;

    fn decode(request: &LayerRequest) -> Self::Credential {
        let decoded = authorization(request, "basic")
            .and_then(|encoded| {
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .ok()
            })
            .and_then(|bytes| String::from_utf8(bytes).ok());
        // RFC 7617 §2: the user-id can't contain a colon, so split at the
        // first one.
        match decoded.as_deref().and_then(|text| text.split_once(':')) {
            Some((username, password)) => Credentials {
                username: username.to_owned(),
                password: Redacted(password.to_owned()),
            },
            None => Credentials::default(),
        }
    }

    fn present(credential: &Self::Credential) -> bool {
        !credential.username.is_empty() || !credential.password.0.is_empty()
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        let pair = format!("{}:{}", credential.username, credential.password.0);
        let encoded = base64::engine::general_purpose::STANDARD.encode(pair);
        set_authorization(request, "Basic", &encoded);
    }
}

impl<N: ApiKeyName> Scheme for ApiKey<N> {
    const META: SchemeMeta = SchemeMeta {
        name: N::NAME,
        description: N::DESCRIPTION,
        kind: SchemeKind::ApiKey {
            key: N::KEY,
            location: N::LOCATION,
        },
    };
    type Credential = Redacted<String>;

    fn decode(request: &LayerRequest) -> Self::Credential {
        let value = match N::LOCATION {
            ApiKeyIn::Header => request
                .headers()
                .get(N::KEY)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            ApiKeyIn::Query => request.uri().query().and_then(|query| {
                codec::parse_query(query)
                    .into_iter()
                    .find(|(name, _)| name == N::KEY)
                    .map(|(_, value)| value)
            }),
            ApiKeyIn::Cookie => {
                let values = cookie::values(request.headers());
                cookie::find(&values, N::KEY).map(str::to_owned)
            }
        };
        Redacted(value.unwrap_or_default())
    }

    fn present(credential: &Self::Credential) -> bool {
        !credential.0.is_empty()
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        let value = &credential.0;
        match N::LOCATION {
            ApiKeyIn::Header => {
                if let (Ok(name), Ok(value)) = (
                    http::HeaderName::from_bytes(N::KEY.as_bytes()),
                    http::HeaderValue::from_str(value),
                ) {
                    request.headers_mut().insert(name, value);
                }
            }
            ApiKeyIn::Query => {
                let mut uri = request.uri().to_string();
                uri.push(if uri.contains('?') { '&' } else { '?' });
                codec::form_encode(N::KEY, &mut uri);
                uri.push('=');
                codec::form_encode(value, &mut uri);
                if let Ok(uri) = http::Uri::try_from(uri) {
                    *request.uri_mut() = uri;
                }
            }
            ApiKeyIn::Cookie => {
                // A `Cookie` with no attributes displays as `name=value`, with
                // the value escaped the way `LayerRequest::cookie` reads it.
                let pair = Cookie::new(N::KEY, value.as_str()).to_string();
                let cookies = match request.headers().get(header::COOKIE) {
                    Some(existing) => format!("{}; {pair}", existing.to_str().unwrap_or_default()),
                    None => pair,
                };
                if let Ok(cookies) = http::HeaderValue::from_str(&cookies) {
                    request.headers_mut().insert(header::COOKIE, cookies);
                }
            }
        }
    }
}

impl<N: ApiKeyName> ApiKey<N> {
    /// A cookie that carries the key, for a scheme sent in a cookie.
    ///
    /// It's `HttpOnly` and `Secure`, so scripts can't read it and it's only
    /// sent over HTTPS; change either with the [`Cookie`] builder. Attach it
    /// to a response with
    /// [`ResponseExt::set_cookie`](crate::ResponseExt::set_cookie), for
    /// example from a login handler.
    ///
    /// ```
    /// use ruse::security::{ApiKey, ApiKeyIn, ApiKeyName, Name};
    ///
    /// struct SessionCookie;
    /// impl Name for SessionCookie {
    ///     const NAME: &'static str = "sessionCookie";
    /// }
    /// impl ApiKeyName for SessionCookie {
    ///     const KEY: &'static str = "sid";
    ///     const LOCATION: ApiKeyIn = ApiKeyIn::Cookie;
    /// }
    ///
    /// let cookie = ApiKey::<SessionCookie>::cookie("abc123").path("/");
    /// let header = cookie.to_string();
    /// assert!(header.starts_with("sid=abc123"));
    /// assert!(header.contains("HttpOnly") && header.contains("Secure"));
    /// ```
    pub fn cookie(value: impl Into<String>) -> Cookie {
        Cookie::new(N::KEY, value).http_only(true).secure(true)
    }
}

/// The schemes a middleware accepts: `()` for none, or a tuple of up to four
/// [`Scheme`]s, any one of which is enough.
///
/// With one scheme the credential is that scheme's; with several it's a
/// [`one_of`](crate::one_of) enum (`Two`, `Three` or `Four`) with a variant
/// per scheme, in order. Users never implement it.
///
/// # Examples
///
/// A middleware that accepts a bearer token or an API key. The client picks
/// one by authenticating with the matching variant:
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{
///     Body, Endpoint, Errors, LayerRequest, Middleware, Next, Responses, Router, With,
///     client::Args,
///     errors,
///     one_of::Two,
///     response,
///     security::{ApiKey, ApiKeyIn, ApiKeyName, Bearer, CredentialOf, Name, Redacted, SecurityLayer},
/// };
///
/// struct UserToken;
/// impl Name for UserToken {
///     const NAME: &'static str = "user";
/// }
///
/// struct ServiceKey;
/// impl Name for ServiceKey {
///     const NAME: &'static str = "service";
/// }
/// impl ApiKeyName for ServiceKey {
///     const KEY: &'static str = "x-api-key";
///     const LOCATION: ApiKeyIn = ApiKeyIn::Header;
/// }
///
/// struct Caller;
/// impl Middleware for Caller {
///     type Provides = (String,);
///     type Requires = ();
///     type Errors = response::Of<errors::Unauthorized>;
///     type Security = (Bearer<UserToken>, ApiKey<ServiceKey>);
/// }
///
/// struct CallerLayer;
/// impl SecurityLayer for CallerLayer {
///     type Middleware = Caller;
///
///     async fn authenticate(
///         &self,
///         credential: CredentialOf<Caller>,
///         request: LayerRequest,
///         next: Next<Caller>,
///     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
///         // A request with neither is `Two::A` with an empty token.
///         let caller = match credential {
///             Two::A(token) if !token.expose().is_empty() => format!("user {}", token.expose()),
///             Two::B(key) => format!("service {}", key.expose()),
///             Two::A(_) => return Err(Errors::new(errors::Unauthorized)),
///         };
///         Ok(next.run(request, (caller,)).await)
///     }
/// }
///
/// const WHOAMI: Endpoint<(), response::Ok<String>, (), With<(), (Caller,)>> =
///     Endpoint::get("whoami", "/whoami");
///
/// fn app() -> Router {
///     Router::new().with(WHOAMI.handle_with((CallerLayer,), |req| async move {
///         let caller: &String = req.provided.get();
///         Ok(Responses::new(caller.clone()))
///     }))
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let client = ruse::test::client(app())
///     .authenticate::<Caller>(Two::B(Redacted::new("k-1".to_owned())));
/// let caller = WHOAMI.call(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap();
/// assert_eq!(caller.take::<String, _>().unwrap(), "service k-1");
/// # }
/// ```
pub trait SchemeList: 'static {
    /// Each scheme's description, in order.
    const METAS: &'static [SchemeMeta];
    /// What the layer receives: one scheme's credential, or a
    /// [`one_of`](crate::one_of) enum of them.
    type Credential: Send + Sync + 'static;

    /// The first scheme the request carries, or the first scheme's empty
    /// credential.
    fn decode(request: &LayerRequest) -> Self::Credential;

    /// Sends the credential with an outgoing client request.
    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>);

    /// `Rest` with the middleware `M` in front when it has schemes: how
    /// [`Middlewares::Secured`](crate::middleware::Middlewares::Secured)
    /// keeps only security middleware.
    type Keep<M: 'static, Rest: List>: List;
}

impl SchemeList for () {
    const METAS: &'static [SchemeMeta] = &[];
    type Credential = ();
    type Keep<M: 'static, Rest: List> = Rest;

    fn decode(_: &LayerRequest) {}

    fn apply((): &(), _: &mut http::Request<Body>) {}
}

impl<A: Scheme> SchemeList for (A,) {
    const METAS: &'static [SchemeMeta] = &[A::META];
    type Credential = A::Credential;
    type Keep<M: 'static, Rest: List> = Cons<M, Rest>;

    fn decode(request: &LayerRequest) -> Self::Credential {
        A::decode(request)
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        A::apply(credential, request);
    }
}

macro_rules! scheme_lists {
    ($($enum:ident: $first:ident $(, $rest:ident)+;)+) => {$(
        impl<$first: Scheme $(, $rest: Scheme)+> SchemeList for ($first, $($rest),+) {
            const METAS: &'static [SchemeMeta] = &[$first::META $(, $rest::META)+];
            type Credential = $enum<$first::Credential $(, $rest::Credential)+>;
            type Keep<M: 'static, Rest: List> = Cons<M, Rest>;

            fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
                match credential {
                    $enum::A(credential) => $first::apply(credential, request),
                    $($enum::$rest(credential) => $rest::apply(credential, request),)+
                }
            }

            fn decode(request: &LayerRequest) -> Self::Credential {
                let first = $first::decode(request);
                if $first::present(&first) {
                    return $enum::A(first);
                }
                $(
                    let credential = $rest::decode(request);
                    if $rest::present(&credential) {
                        return $enum::$rest(credential);
                    }
                )+
                $enum::A(first)
            }
        }
    )+};
}

scheme_lists! {
    Two: A, B;
    Three: A, B, C;
    Four: A, B, C, D;
}

/// The credential a security middleware `M`'s layer receives, and what a
/// client passes to
/// [`Client::authenticate::<M>`](crate::client::Client::authenticate).
///
/// For `type Security = (Bearer<N>,)` it's [`Redacted<String>`](Redacted);
/// for [`Basic`] it's [`Credentials`]; for several schemes it's a
/// [`one_of`](crate::one_of) enum. Write it in a
/// [`SecurityLayer::authenticate`] signature instead of spelling out the
/// type.
pub type CredentialOf<M> = <<M as Middleware>::Security as SchemeList>::Credential;

/// The layer for a security middleware: [`Layer`] with the credential
/// already decoded.
///
/// Every `SecurityLayer` is a [`Layer`], so it's supplied like any other with
/// `.middleware(layer)` or [`Endpoint::handle_with`](crate::Endpoint::handle_with).
/// Its declaration's [`Security`](crate::Middleware::Security) must not be
/// `()` in practice: the credential would be `()`, and a plain [`Layer`]
/// does the same job. A type can't implement both `SecurityLayer` and
/// `Layer`.
///
/// The credential is decoded before `authenticate` runs; a missing or
/// malformed one is empty, not an error. Reject it with one of the
/// declaration's errors, typically
/// [`errors::Unauthorized`](crate::errors::Unauthorized). See the
/// [module documentation](self) for a complete example.
pub trait SecurityLayer: Send + Sync + 'static {
    /// The declaration this layer implements. Its
    /// [`Security`](crate::Middleware::Security) lists the schemes.
    type Middleware: Middleware;

    /// Handles one request with its decoded credential: fails with one of the
    /// declaration's errors, or continues with [`Next::run`].
    ///
    /// Write it as an `async fn`; the returned future must be `Send`.
    fn authenticate(
        &self,
        credential: CredentialOf<Self::Middleware>,
        request: LayerRequest,
        next: Next<Self::Middleware>,
    ) -> impl Future<
        Output = Result<HttpResponse<Body>, Errors<<Self::Middleware as Middleware>::Errors>>,
    > + Send;
}

impl<L: SecurityLayer> Layer for L {
    type Middleware = L::Middleware;

    fn call(
        &self,
        request: LayerRequest,
        next: Next<Self::Middleware>,
    ) -> impl Future<
        Output = Result<HttpResponse<Body>, Errors<<Self::Middleware as Middleware>::Errors>>,
    > + Send {
        let credential = <<L::Middleware as Middleware>::Security as SchemeList>::decode(&request);
        self.authenticate(credential, request, next)
    }
}
