//! Security schemes: credentials a middleware reads and `OpenAPI` documents.
//!
//! A security middleware is an ordinary [`Middleware`] whose
//! [`Security`](crate::Middleware::Security) lists the schemes it accepts.
//! Its layer implements [`SecurityLayer`]: it receives a credential already
//! decoded from the request and returns what the middleware provides.
//! Supported schemes:
//!
//! | Scheme                 | Sent as                                   | Credential           |
//! |------------------------|-------------------------------------------|----------------------|
//! | [`Bearer<N>`]          | `Authorization: Bearer <token>`           | `Redacted<String>`   |
//! | [`Basic<N>`]           | `Authorization: Basic <base64(user:pass)>` | [`Credentials`]     |
//! | [`ApiKey<N>`]          | a header, query parameter or cookie       | `Redacted<String>`   |
//! | [`OAuth2<N>`]          | `Authorization: Bearer <token>`           | `Redacted<String>`   |
//! | [`OpenIdConnect<N>`]   | `Authorization: Bearer <token>`           | `Redacted<String>`   |
//!
//! Anything else, such as `DPoP`, is a custom [`Scheme`].
//!
//! `N` is a marker type implementing [`Name`] (and [`ApiKeyName`],
//! [`OAuth2Name`] or [`OpenIdConnectName`] where the scheme needs more): the
//! scheme's key in `OpenAPI`'s `components.securitySchemes`.
//!
//! Security middleware differs from other middleware in two ways:
//!
//! - every endpoint behind it gets an `OpenAPI` security requirement, with
//!   the middleware's [`SCOPES`](crate::Middleware::SCOPES);
//! - a Rust [`Client`](crate::client::Client) must cover `M` before it can
//!   call those endpoints: with
//!   [`authenticate::<M>(credential)`](crate::client::Client::authenticate),
//!   [`authenticate_with::<M>(provider)`](crate::client::Client::authenticate_with),
//!   [`authenticate_scheme::<S>(provider)`](crate::client::Client::authenticate_scheme)
//!   for every middleware accepting the scheme `S`, or a
//!   [`ClientLayer`](crate::client::ClientLayer). The client then sends the
//!   credential the way the scheme says, and only to endpoints behind `M`.
//!   Forgetting it fails to compile (see [`Covers`](crate::client::Covers)).
//!   [`ClientRequired`] makes another middleware required on the client too,
//!   and [`ClientOptional`] lets a client skip a security middleware.
//!
//! As in Effect, a missing or malformed credential decodes to an empty one
//! (an empty token, or empty [`Credentials`]); the layer decides whether
//! that's a `401`. A middleware that lists several schemes accepts any of
//! them, and tries each credential the request carries in declaration order
//! until one succeeds, answering with the last failure when none does (see
//! [`SecurityLayer`]). Its layer receives a [`one_of`](crate::one_of) enum
//! holding one credential per call.
//!
//! A layer can change the response with
//! [`AuthCx::on_response`], for example to add `WWW-Authenticate` to a
//! `401`.
//!
//! # Examples
//!
//! A group behind a session token, and a client that signs in:
//!
//! ```
//! use ruse::{
//!     Endpoint, Errors, Group, GroupDef, Input, Middleware, Responses, Router,
//!     client::{Args, ClientError},
//!     errors, response,
//!     security::{AuthCx, AuthResult, Bearer, CredentialOf, Name, Redacted, SecurityLayer},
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
//!         _cx: &mut AuthCx<'_, SessionAuth>,
//!     ) -> AuthResult<SessionAuth> {
//!         // A real layer would look the token up in a session store.
//!         let Some(user) = token.expose().strip_prefix("token-") else {
//!             return Err(Errors::new(errors::Unauthorized));
//!         };
//!         Ok((Session { user: user.to_owned() },))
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
//! const ME: Endpoint<Input, response::Ok<String>, (), Users> = Endpoint::get("me", "/me");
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
use std::{any::TypeId, array, fmt, future::Future, iter, marker::PhantomData};

use base64::Engine as _;
use http::{HeaderMap, Response as HttpResponse, header};

use crate::{
    body::Body,
    codec,
    cookie::{self, Cookie},
    middleware::{
        Context, Layer, LayerRequest, Middleware, Next, ProvideValues,
        list::{Cons, Has, Here, List, There, TypeList},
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
/// use ruse::{
///     Endpoint, Errors, Input, Middleware, Responses, Router, With, client::Args, errors, response,
///     security::{
///         ApiKey, ApiKeyIn, ApiKeyName, AuthCx, AuthResult, CredentialOf, Name, Redacted,
///         SecurityLayer,
///     },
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
///         _cx: &mut AuthCx<'_, Service>,
///     ) -> AuthResult<Service> {
///         if *key.expose() != self.key {
///             return Err(Errors::new(errors::Unauthorized));
///         }
///         Ok(())
///     }
/// }
///
/// const SYNC: Endpoint<Input, response::Ok<String>, (), With<(), (Service,)>> =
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
    /// Another HTTP authentication scheme, `Authorization: <scheme> ...`,
    /// such as `DPoP`, for a custom [`Scheme`]. Documented as
    /// `{"type": "http", "scheme": <scheme>}`.
    Http {
        /// The auth scheme's name, as registered with IANA where it is.
        scheme: &'static str,
    },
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

/// A security scheme: how a credential is read from a request and sent by a
/// client.
///
/// Ruse implements it for [`Bearer`], [`Basic`], [`ApiKey`], [`OAuth2`] and
/// [`OpenIdConnect`]. Implement it for a scheme they don't cover, such as
/// `DPoP` or a signed request, rather than dressing it up as an [`ApiKey`]:
/// the custom scheme gets its own credential type, its own `OpenAPI` entry
/// and works with
/// [`Client::authenticate`](crate::client::Client::authenticate) like a
/// built-in one.
///
/// - [`decode`](Self::decode) reads the credential on the server. It never
///   fails: a missing or malformed credential decodes to an empty one, and
///   the [`SecurityLayer`] decides what that means.
/// - [`present`](Self::present) says whether the request carried it. A
///   middleware with several schemes tries only the present ones.
/// - [`apply`](Self::apply) adds it to an outgoing client request.
///
/// [`authorization`] and [`set_authorization`] read and write an
/// `Authorization: <scheme> <parameters>` header.
///
/// # Examples
///
/// A DPoP-bound access token (RFC 9449), sent as `Authorization: DPoP
/// <token>` with a `DPoP` proof header, and accepted alongside a plain bearer
/// token. The proof here is `METHOD path`, standing in for a signed JWT:
///
/// ```
/// use ruse::{
///     Body, Endpoint, Errors, Input, LayerRequest, Middleware, Responses, Router, With,
///     client::Args, errors, one_of::Two, response,
///     security::{
///         self, AuthCx, AuthResult, Bearer, CredentialOf, Name, Redacted, Scheme, SchemeKind,
///         SchemeMeta, SecurityLayer,
///     },
/// };
///
/// /// The credential: the token and its proof.
/// struct DpopToken {
///     token: Redacted<String>,
///     proof: Redacted<String>,
/// }
///
/// struct Dpop;
/// impl Scheme for Dpop {
///     const META: SchemeMeta = SchemeMeta {
///         name: "dpop",
///         description: Some("A DPoP-bound access token"),
///         // `{"type": "http", "scheme": "DPoP"}` in `OpenAPI`.
///         kind: SchemeKind::Http { scheme: "DPoP" },
///     };
///     type Credential = DpopToken;
///
///     fn decode(request: &LayerRequest) -> DpopToken {
///         let token = security::authorization(request.headers(), "dpop").unwrap_or_default();
///         let proof = request
///             .headers()
///             .get("dpop")
///             .and_then(|value| value.to_str().ok())
///             .unwrap_or_default();
///         DpopToken {
///             token: Redacted::new(token.to_owned()),
///             proof: Redacted::new(proof.to_owned()),
///         }
///     }
///
///     fn present(credential: &DpopToken) -> bool {
///         !credential.token.expose().is_empty()
///     }
///
///     fn apply(credential: &DpopToken, request: &mut http::Request<Body>) {
///         security::set_authorization(request, "DPoP", credential.token.expose());
///         if let Ok(proof) = http::HeaderValue::from_str(credential.proof.expose()) {
///             request.headers_mut().insert("dpop", proof);
///         }
///     }
/// }
///
/// struct AccessToken;
/// impl Name for AccessToken {
///     const NAME: &'static str = "accessToken";
/// }
///
/// struct DeviceAuth;
/// impl Middleware for DeviceAuth {
///     type Provides = (String,);
///     type Requires = ();
///     type Errors = response::Of<errors::Unauthorized>;
///     type Security = (Dpop, Bearer<AccessToken>);
/// }
///
/// struct DeviceAuthLayer;
/// impl SecurityLayer for DeviceAuthLayer {
///     type Middleware = DeviceAuth;
///
///     async fn authenticate(
///         &self,
///         credential: CredentialOf<DeviceAuth>,
///         cx: &mut AuthCx<'_, DeviceAuth>,
///     ) -> AuthResult<DeviceAuth> {
///         match credential {
///             // The proof must be bound to this request.
///             Two::A(dpop) if *dpop.proof.expose() == format!("{} {}", cx.method(), cx.uri().path()) => {
///                 Ok((format!("device {}", dpop.token.expose()),))
///             }
///             Two::B(token) if !token.expose().is_empty() => Ok((format!("user {}", token.expose()),)),
///             _ => Err(Errors::new(errors::Unauthorized)),
///         }
///     }
/// }
///
/// const WHOAMI: Endpoint<Input, response::Ok<String>, (), With<(), (DeviceAuth,)>> =
///     Endpoint::get("whoami", "/whoami");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(WHOAMI.handle_with((DeviceAuthLayer,), |req| async move {
///     Ok(Responses::new(req.provided.get::<String, _>().clone()))
/// }));
/// let client = ruse::test::client(router).authenticate::<DeviceAuth>(Two::A(DpopToken {
///     token: Redacted::new("t-1".to_owned()),
///     proof: Redacted::new("GET /whoami".to_owned()),
/// }));
/// let caller = WHOAMI.call(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap();
/// assert_eq!(caller.take::<String, _>().unwrap(), "device t-1");
/// # }
/// ```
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

/// Sets an outgoing request's `Authorization: {scheme} {parameters}`
/// header, for [`Scheme::apply`]. A value that isn't a valid header is
/// skipped.
pub fn set_authorization(request: &mut http::Request<Body>, scheme: &str, parameters: &str) {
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
/// use ruse::{
///     Endpoint, Errors, Input, Middleware, Responses, Router, With, client::Args, errors, response,
///     security::{
///         AuthCx, AuthResult, Basic, CredentialOf, Credentials, Name, Redacted, SecurityLayer,
///     },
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
///         _cx: &mut AuthCx<'_, AdminAuth>,
///     ) -> AuthResult<AdminAuth> {
///         if credentials.username != "admin" || credentials.password.expose() != "hunter2" {
///             return Err(Errors::new(errors::Unauthorized));
///         }
///         Ok(())
///     }
/// }
///
/// const STATS: Endpoint<Input, response::Ok<u32>, (), With<(), (AdminAuth,)>> =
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
///     Middleware, security::{Name, OAuth2, OAuth2Name, OAuthFlow, OAuthFlows}, Input,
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
/// `scheme`, matched case-insensitively (RFC 9110 §11.1), for
/// [`Scheme::decode`].
///
/// ```
/// use http::{HeaderMap, HeaderValue, header};
/// use ruse::security::authorization;
///
/// let mut headers = HeaderMap::new();
/// headers.insert(header::AUTHORIZATION, HeaderValue::from_static("DPoP  abc"));
/// assert_eq!(authorization(&headers, "dpop"), Some("abc"));
/// assert_eq!(authorization(&headers, "bearer"), None);
/// ```
pub fn authorization<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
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
            authorization(request.headers(), "bearer")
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
            authorization(request.headers(), "bearer")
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
            authorization(request.headers(), "bearer")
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
        let decoded = authorization(request.headers(), "basic")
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
/// per scheme, in order. Users never implement it; implement [`Scheme`]
/// for a custom scheme instead.
///
/// # Examples
///
/// A middleware that accepts a bearer token or an API key. The layer is
/// called once per credential the request carries, so a request with an
/// invalid token and a valid key gets in. The client picks one by
/// authenticating with the matching variant:
///
/// ```
/// use ruse::{
///     Endpoint, Errors, Input, Middleware, Responses, Router, With, client::Args, errors,
///     one_of::Two, response,
///     security::{
///         ApiKey, ApiKeyIn, ApiKeyName, AuthCx, AuthResult, Bearer, CredentialOf, Name, Redacted,
///         SecurityLayer,
///     },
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
///         _cx: &mut AuthCx<'_, Caller>,
///     ) -> AuthResult<Caller> {
///         // A request with neither is `Two::A` with an empty token.
///         match credential {
///             Two::A(token) if token.expose().starts_with("u-") => {
///                 Ok((format!("user {}", token.expose()),))
///             }
///             Two::B(key) if key.expose() == "k-1" => Ok((format!("service {}", key.expose()),)),
///             _ => Err(Errors::new(errors::Unauthorized)),
///         }
///     }
/// }
///
/// const WHOAMI: Endpoint<Input, response::Ok<String>, (), With<(), (Caller,)>> =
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
    /// The credentials [`decode`](Self::decode) yields.
    type Decoded: Iterator<Item = Self::Credential> + Send;

    /// Every credential the request carries, in declaration order, or the
    /// first scheme's empty credential when it carries none. Never empty.
    fn decode(request: &LayerRequest) -> Self::Decoded;

    /// Sends the credential with an outgoing client request.
    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>);

    /// Whether a client must cover a middleware with these schemes before
    /// calling an endpoint behind it. True for any scheme, false for `()`;
    /// [`ClientRequired`] and [`ClientOptional`] override it.
    const CLIENT_REQUIRED: bool;

    /// `Rest` with the middleware `M` in front when
    /// [`CLIENT_REQUIRED`](Self::CLIENT_REQUIRED): how
    /// [`Middlewares::ClientRequired`](crate::middleware::Middlewares::ClientRequired)
    /// keeps only the middleware a client must cover.
    type Keep<M: 'static, Rest: List>: List;

    /// Whether the scheme with the type id `scheme` is in the list, for
    /// [`Client::authenticate_scheme`](crate::client::Client::authenticate_scheme).
    #[doc(hidden)]
    fn has_scheme(scheme: TypeId) -> bool;
}

impl SchemeList for () {
    const METAS: &'static [SchemeMeta] = &[];
    type Credential = ();
    type Decoded = iter::Once<()>;
    const CLIENT_REQUIRED: bool = false;
    type Keep<M: 'static, Rest: List> = Rest;

    fn decode(_: &LayerRequest) -> Self::Decoded {
        iter::once(())
    }

    fn apply((): &(), _: &mut http::Request<Body>) {}

    fn has_scheme(_: TypeId) -> bool {
        false
    }
}

impl<A: Scheme> SchemeList for (A,) {
    const METAS: &'static [SchemeMeta] = &[A::META];
    type Credential = A::Credential;
    type Decoded = iter::Once<A::Credential>;
    const CLIENT_REQUIRED: bool = true;
    type Keep<M: 'static, Rest: List> = Cons<M, Rest>;

    fn decode(request: &LayerRequest) -> Self::Decoded {
        iter::once(A::decode(request))
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        A::apply(credential, request);
    }

    fn has_scheme(scheme: TypeId) -> bool {
        scheme == TypeId::of::<A>()
    }
}

macro_rules! scheme_lists {
    ($($enum:ident($len:literal): $first:ident $(, $rest:ident)+;)+) => {$(
        impl<$first: Scheme $(, $rest: Scheme)+> SchemeList for ($first, $($rest),+) {
            const METAS: &'static [SchemeMeta] = &[$first::META $(, $rest::META)+];
            type Credential = $enum<$first::Credential $(, $rest::Credential)+>;
            type Decoded = iter::Flatten<array::IntoIter<Option<Self::Credential>, $len>>;
            const CLIENT_REQUIRED: bool = true;
            type Keep<M: 'static, Rest: List> = Cons<M, Rest>;

            fn has_scheme(scheme: TypeId) -> bool {
                scheme == TypeId::of::<$first>() $(|| scheme == TypeId::of::<$rest>())+
            }

            fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
                match credential {
                    $enum::A(credential) => $first::apply(credential, request),
                    $($enum::$rest(credential) => $rest::apply(credential, request),)+
                }
            }

            fn decode(request: &LayerRequest) -> Self::Decoded {
                let first = $first::decode(request);
                let first_present = $first::present(&first);
                let mut decoded = [
                    Some($enum::A(first)),
                    $({
                        let credential = $rest::decode(request);
                        $rest::present(&credential).then(|| $enum::$rest(credential))
                    }),+
                ];
                // The first scheme's empty credential stands in only when
                // the request carries nothing.
                if !first_present && decoded[1..].iter().any(Option::is_some) {
                    decoded[0] = None;
                }
                decoded.into_iter().flatten()
            }
        }
    )+};
}

scheme_lists! {
    Two(2): A, B;
    Three(3): A, B, C;
    Four(4): A, B, C, D;
}

/// Marks a middleware as one a client must cover, whatever its schemes.
///
/// A security middleware is required on the client by default: calling an
/// endpoint behind it doesn't compile until the client
/// [`authenticate`](crate::client::Client::authenticate)s for it. Wrap the
/// schemes of any other middleware the server can't do without, such as
/// request signing or idempotency keys, so the client must supply a
/// [`ClientLayer`](crate::client::ClientLayer) for it:
///
/// ```
/// use ruse::{Middleware, security::ClientRequired};
///
/// /// Every request must carry an `Idempotency-Key` header.
/// struct Idempotent;
/// impl Middleware for Idempotent {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     // `ClientRequired` alone is `ClientRequired<()>`: no schemes.
///     type Security = ClientRequired;
/// }
/// ```
///
/// `S` is the list of schemes, `()` by default. The wrapper changes
/// nothing else: `OpenAPI`, decoding and the credential are those of `S`.
pub struct ClientRequired<S = ()>(PhantomData<fn() -> S>);

/// Marks a security middleware as one a client may call without covering.
///
/// Use it for a middleware whose endpoints also work anonymously, so the
/// client compiles without credentials for it. A client that covers it
/// anyway, with [`authenticate`](crate::client::Client::authenticate) or a
/// [`ClientLayer`](crate::client::ClientLayer), still sends them:
///
/// ```
/// use ruse::{Middleware, security::{Bearer, ClientOptional, Name}};
///
/// struct Token;
/// impl Name for Token {
///     const NAME: &'static str = "token";
/// }
///
/// /// Personalises a public page when a token is present.
/// struct MaybeSignedIn;
/// impl Middleware for MaybeSignedIn {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ClientOptional<(Bearer<Token>,)>;
/// }
/// ```
pub struct ClientOptional<S>(PhantomData<fn() -> S>);

macro_rules! client_requirement {
    ($($wrapper:ident$(<$default:ident>)?: $required:literal, $keep:ty;)+) => {$(
        impl<S: SchemeList> SchemeList for $wrapper<S> {
            const METAS: &'static [SchemeMeta] = S::METAS;
            type Credential = S::Credential;
            type Decoded = S::Decoded;
            const CLIENT_REQUIRED: bool = $required;
            type Keep<M: 'static, Rest: List> = $keep;

            fn decode(request: &LayerRequest) -> Self::Decoded {
                S::decode(request)
            }

            fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
                S::apply(credential, request);
            }

            fn has_scheme(scheme: TypeId) -> bool {
                S::has_scheme(scheme)
            }
        }

        impl<S, Target, I> HasScheme<Target, I> for $wrapper<S> where S: HasScheme<Target, I> {}

        impl<S> fmt::Debug for $wrapper<S> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(stringify!($wrapper))
            }
        }
    )+};
}

client_requirement! {
    ClientRequired: true, Cons<M, Rest>;
    ClientOptional: false, Rest;
}

/// The scheme list contains the scheme `S`, at the inferred index `I`.
///
/// It's how [`Client::authenticate_scheme::<S>`](crate::client::Client::authenticate_scheme)
/// covers every middleware whose [`Security`](crate::Middleware::Security)
/// lists `S`. Implemented for scheme tuples of up to four and the
/// [`ClientRequired`] and [`ClientOptional`] wrappers; users never
/// implement it.
pub trait HasScheme<S, I> {}

impl<S> HasScheme<S, Here> for (S,) {}
impl<S, B> HasScheme<S, Here> for (S, B) {}
impl<A, S> HasScheme<S, There<Here>> for (A, S) {}
impl<S, B, C> HasScheme<S, Here> for (S, B, C) {}
impl<A, S, C> HasScheme<S, There<Here>> for (A, S, C) {}
impl<A, B, S> HasScheme<S, There<There<Here>>> for (A, B, S) {}
impl<S, B, C, D> HasScheme<S, Here> for (S, B, C, D) {}
impl<A, S, C, D> HasScheme<S, There<Here>> for (A, S, C, D) {}
impl<A, B, S, D> HasScheme<S, There<There<Here>>> for (A, B, S, D) {}
impl<A, B, C, S> HasScheme<S, There<There<There<Here>>>> for (A, B, C, S) {}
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

/// What a [`SecurityLayer`] can see and do while it checks one credential.
///
/// It reads the request (method, URI, headers, path parameters, cookies),
/// the values the middleware [`Requires`](crate::Middleware::Requires), and
/// registers [response hooks](Self::on_response). It can't change the
/// request or read its body: the same request is checked once per credential
/// it carries.
pub struct AuthCx<'a, M> {
    request: &'a mut LayerRequest,
    cx: &'a Context,
    _marker: PhantomData<fn() -> M>,
}

impl<M: Middleware> AuthCx<'_, M> {
    /// The request.
    pub fn request(&self) -> &LayerRequest {
        self.request
    }

    /// The request's method.
    pub fn method(&self) -> &http::Method {
        self.request.method()
    }

    /// The request's URI.
    pub fn uri(&self) -> &http::Uri {
        self.request.uri()
    }

    /// The request's headers.
    pub fn headers(&self) -> &HeaderMap {
        self.request.headers()
    }

    /// The matched path parameter `name`, percent-decoded. See
    /// [`LayerRequest::path_param`].
    pub fn path_param(&self, name: &str) -> Option<&str> {
        self.request.path_param(name)
    }

    /// The value of the request's `name` cookie. See
    /// [`LayerRequest::cookie`].
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.request.cookie(name)
    }

    /// A value provided by a middleware outside this one, like
    /// [`Next::get`]: `T` must be in the declaration's `Requires`.
    pub fn get<T: 'static, I>(&self) -> &T
    where
        <M::Requires as TypeList>::List: Has<T, I>,
    {
        self.cx
            .get::<T>()
            .expect("a required value is provided by outer middleware; the stack checks it")
    }

    /// Changes the response once the stack has produced it. See
    /// [`LayerRequest::on_response`].
    ///
    /// A hook registered while checking a credential that then fails is
    /// dropped when the next credential is tried. The returned failure, the
    /// last one, keeps its hooks, so a `401` can carry a `WWW-Authenticate`
    /// header.
    pub fn on_response(&mut self, hook: impl FnOnce(&mut http::response::Parts) + Send + 'static) {
        self.request.on_response(hook);
    }
}

impl<M> fmt::Debug for AuthCx<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthCx")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}
/// The layer for a security middleware: checks one credential at a time and
/// returns what the middleware provides.
///
/// Every `SecurityLayer` is a [`Layer`], so it's supplied like any other with
/// `.middleware(layer)` or [`Endpoint::handle_with`](crate::Endpoint::handle_with).
/// A type can't implement both `SecurityLayer` and `Layer`.
///
/// For each request, the [`Layer`] that ruse builds from it:
///
/// 1. decodes every credential the request carries, in the order of the
///    declaration's [`Security`](crate::Middleware::Security);
/// 2. calls `authenticate` with each in turn until one succeeds, then runs
///    the rest of the stack once with what it provided;
/// 3. if every credential fails, answers with the last failure;
/// 4. if the request carries none, calls `authenticate` once with the first
///    scheme's empty credential (an empty token, or empty
///    [`Credentials`]), so the layer decides what a missing credential
///    means, typically a `401`.
///
/// This is Effect's `HttpApiBuilder` security loop: a request with an expired
/// session cookie and a valid bearer token is let in by the token.
///
/// With one scheme the credential is that scheme's; with several it's a
/// [`one_of`](crate::one_of) enum holding one variant per call. See the
/// [module documentation](self) for a complete example.
pub trait SecurityLayer: Send + Sync + 'static {
    /// The declaration this layer implements. Its
    /// [`Security`](crate::Middleware::Security) lists the schemes.
    type Middleware: Middleware;

    /// Checks one credential: returns the values the declaration provides,
    /// or fails with one of its errors.
    ///
    /// It may be called more than once for one request, once per credential
    /// the request carries, so it shouldn't consume anything it needs for a
    /// later call. Write it as an `async fn`; the returned future must be
    /// `Send`.
    fn authenticate(
        &self,
        credential: CredentialOf<Self::Middleware>,
        cx: &mut AuthCx<'_, Self::Middleware>,
    ) -> impl Future<Output = AuthResult<Self::Middleware>> + Send;
}

/// What [`SecurityLayer::authenticate`] returns for the middleware `M`: the
/// values it provides, or one of its errors.
pub type AuthResult<M> = Result<<M as Middleware>::Provides, Errors<<M as Middleware>::Errors>>;

impl<L: SecurityLayer> Layer for L
where
    <<L::Middleware as Middleware>::Provides as TypeList>::List: ProvideValues,
{
    type Middleware = L::Middleware;

    async fn call(
        &self,
        mut request: LayerRequest,
        next: Next<Self::Middleware>,
    ) -> Result<HttpResponse<Body>, Errors<<Self::Middleware as Middleware>::Errors>> {
        let mut credentials =
            <<L::Middleware as Middleware>::Security as SchemeList>::decode(&request).peekable();
        let hooks = request.hook_count();
        loop {
            let credential = credentials
                .next()
                .expect("a scheme list decodes at least one credential");
            let mut cx = AuthCx {
                request: &mut request,
                cx: next.context(),
                _marker: PhantomData,
            };
            // Only the last failure is returned, so an earlier one is dropped
            // here rather than kept across the next attempt.
            let provided = match self.authenticate(credential, &mut cx).await {
                Ok(provided) => provided,
                Err(errors) if credentials.peek().is_none() => return Err(errors),
                Err(_) => {
                    // A failed credential's hooks go with it.
                    request.truncate_hooks(hooks);
                    continue;
                }
            };
            let response = next.run(request, provided);
            return Ok(response.await);
        }
    }
}
