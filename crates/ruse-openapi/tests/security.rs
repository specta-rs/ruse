//! Security schemes and middleware errors in the document.

// The pass-through layers have nothing to await.
#![allow(clippy::unused_async_trait_impl)]

use ruse::{
    Body, Endpoint, Group, GroupDef, Input, LayerRequest, Middleware, Responses, Router, With,
    errors::{Forbidden, Unauthorized},
    response,
    security::{
        ApiKey, ApiKeyIn, ApiKeyName, AuthCx, AuthResult, Basic, Bearer, CredentialOf, Name,
        Redacted, Scheme, SchemeKind, SchemeMeta, SecurityLayer,
    },
};
use ruse_openapi::{Info, generate};
use serde_json::{Value, json};

struct Session;
impl Name for Session {
    const NAME: &'static str = "session";
    const DESCRIPTION: Option<&'static str> = Some("A session token");
    const FORMAT: Option<&'static str> = Some("JWT");
}

struct Key;
impl Name for Key {
    const NAME: &'static str = "apiKey";
}
impl ApiKeyName for Key {
    const KEY: &'static str = "x-api-key";
    const LOCATION: ApiKeyIn = ApiKeyIn::Header;
}

struct Admin;
impl Name for Admin {
    const NAME: &'static str = "admin";
}

/// A session token or an API key.
struct UserAuth;
impl Middleware for UserAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
    type Security = (Bearer<Session>, ApiKey<Key>);
}

/// Basic credentials on top, for admin endpoints.
struct AdminAuth;
impl Middleware for AdminAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<Forbidden>;
    type Security = (Basic<Admin>,);
}

/// A scheme named like `UserAuth`'s bearer scheme but defined as Basic.
struct Clash;
impl Middleware for Clash {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = (Basic<Session>,);
}

macro_rules! pass_through {
    ($layer:ident, $middleware:ident) => {
        struct $layer;
        impl SecurityLayer for $layer {
            type Middleware = $middleware;

            async fn authenticate(
                &self,
                _credential: CredentialOf<$middleware>,
                _cx: &mut AuthCx<'_, $middleware>,
            ) -> AuthResult<$middleware> {
                Ok(())
            }
        }
    };
}

pass_through!(UserLayer, UserAuth);
pass_through!(AdminLayer, AdminAuth);
pass_through!(ClashLayer, Clash);

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = (UserAuth,);
}

type MeApi = Endpoint<Input, response::Ok<String>, (), Users>;
type PurgeApi = Endpoint<Input, response::NoContent, (), With<Users, (AdminAuth,)>>;
type ClashApi = Endpoint<Input, response::NoContent, (), With<(), (Clash,)>>;

fn router() -> Router {
    Router::new()
        .group(
            Group::<Users>::new()
                .middleware(UserLayer)
                .with(
                    MeApi::get("me", "/me").handle(|_| async { Ok(Responses::new(String::new())) }),
                )
                .with(
                    PurgeApi::delete("purge", "/purge")
                        .handle_with((AdminLayer,), |_| async { Ok(Responses::new(())) }),
                ),
        )
        .with(
            Endpoint::<Input>::get("health", "/health")
                .handle(|_| async { Ok(Responses::empty()) }),
        )
}

fn spec(router: &Router) -> Value {
    generate(router, Info::new("Security", "0.1.0"))
        .unwrap()
        .into_value()
}

#[test]
fn schemes_become_components() {
    let spec = spec(&router());
    assert_eq!(
        spec["components"]["securitySchemes"],
        json!({
            "admin": {"type": "http", "scheme": "basic"},
            "apiKey": {"type": "apiKey", "name": "x-api-key", "in": "header"},
            "session": {
                "type": "http",
                "scheme": "bearer",
                "bearerFormat": "JWT",
                "description": "A session token",
            },
        })
    );
}

#[test]
fn operations_list_any_of_each_middleware_and_all_middleware() {
    let spec = spec(&router());
    assert_eq!(
        spec["paths"]["/me"]["get"]["security"],
        json!([{"session": []}, {"apiKey": []}])
    );
    assert_eq!(
        spec["paths"]["/purge"]["delete"]["security"],
        json!([{"session": [], "admin": []}, {"apiKey": [], "admin": []}])
    );
    assert!(spec["paths"]["/health"]["get"]["security"].is_null());
}

#[test]
fn middleware_errors_are_documented() {
    let spec = spec(&router());
    let responses = &spec["paths"]["/purge"]["delete"]["responses"];
    assert!(responses["204"].is_object());
    assert!(responses["401"].is_object(), "{responses}");
    assert!(responses["403"].is_object(), "{responses}");
}

#[test]
fn conflicting_scheme_names_are_an_error() {
    let router = router().with(
        ClashApi::post("clash", "/clash")
            .handle_with((ClashLayer,), |_| async { Ok(Responses::new(())) }),
    );
    let error = generate(&router, Info::new("Security", "0.1.0")).unwrap_err();
    assert!(
        matches!(&error, ruse_openapi::Error::ConflictingSecurityScheme { name } if name == "session"),
        "{error}"
    );
}

#[test]
fn the_document_is_valid_openapi() {
    let schema: Value = serde_json::from_str(include_str!("schemas/openapi-3.1.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let document = spec(&router());
    let errors: Vec<String> = validator
        .iter_errors(&document)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

// The fields generators read --------------------------------------------------

struct QueryKey;
impl Name for QueryKey {
    const NAME: &'static str = "queryKey";
}
impl ApiKeyName for QueryKey {
    const KEY: &'static str = "api_key";
    const LOCATION: ApiKeyIn = ApiKeyIn::Query;
}

struct CookieKey;
impl Name for CookieKey {
    const NAME: &'static str = "sessionCookie";
}
impl ApiKeyName for CookieKey {
    const KEY: &'static str = "sid";
    const LOCATION: ApiKeyIn = ApiKeyIn::Cookie;
}

/// The `Authorization` header schemes.
struct HttpAuth;
impl Middleware for HttpAuth {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = (Bearer<Session>, Basic<Admin>);
}

/// An API key in each location.
struct KeyAuth;
impl Middleware for KeyAuth {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = (ApiKey<Key>, ApiKey<QueryKey>, ApiKey<CookieKey>);
}

pass_through!(HttpLayer, HttpAuth, ());
pass_through!(KeyLayer, KeyAuth, ());

/// `docs/typescript.md` documents how generators read `type`, `scheme`, `in`
/// and `name`; keep those fields stable for every built-in scheme.
#[test]
fn every_builtin_scheme_has_the_fields_generators_read() {
    let router = Router::new().with(
        Endpoint::<Input, response::NoContent, (), With<(), (HttpAuth, KeyAuth)>>::get(
            "any", "/any",
        )
        .handle_with((HttpLayer, KeyLayer), |_| async { Ok(Responses::new(())) }),
    );
    let spec = spec(&router);
    let schemes = &spec["components"]["securitySchemes"];
    let fields = |name: &str| {
        let scheme = &schemes[name];
        ["type", "scheme", "in", "name"]
            .into_iter()
            .filter(|field| !scheme[*field].is_null())
            .map(|field| (field.to_owned(), scheme[field].clone()))
            .collect::<serde_json::Map<_, _>>()
    };
    assert_eq!(
        Value::Object(fields("session")),
        json!({"type": "http", "scheme": "bearer"})
    );
    assert_eq!(
        Value::Object(fields("admin")),
        json!({"type": "http", "scheme": "basic"})
    );
    assert_eq!(
        Value::Object(fields("apiKey")),
        json!({"type": "apiKey", "in": "header", "name": "x-api-key"})
    );
    assert_eq!(
        Value::Object(fields("queryKey")),
        json!({"type": "apiKey", "in": "query", "name": "api_key"})
    );
    assert_eq!(
        Value::Object(fields("sessionCookie")),
        json!({"type": "apiKey", "in": "cookie", "name": "sid"})
    );
    assert_eq!(
        spec["paths"]["/any"]["get"]["security"],
        json!([
            {"session": [], "apiKey": []},
            {"session": [], "queryKey": []},
            {"session": [], "sessionCookie": []},
            {"admin": [], "apiKey": []},
            {"admin": [], "queryKey": []},
            {"admin": [], "sessionCookie": []},
        ])
    );
}
// OAuth 2.0 schemes and per-middleware scopes ------------------------------

struct OAuth;
impl Name for OAuth {
    const NAME: &'static str = "oauth";
    const DESCRIPTION: Option<&'static str> = Some("Mattrax OAuth");
}
impl ruse::security::OAuth2Name for OAuth {
    const FLOWS: ruse::security::OAuthFlows = ruse::security::OAuthFlows::authorization_code(
        ruse::security::OAuthFlow::authorization_code("/oauth/authorize", "/oauth/token")
            .refresh_url("/oauth/token")
            .scopes(&[("deployments:read", "Read deployments")]),
    );
}

struct Oidc;
impl Name for Oidc {
    const NAME: &'static str = "oidc";
}
impl ruse::security::OpenIdConnectName for Oidc {
    const URL: &'static str = "https://idp.example/.well-known/openid-configuration";
}

struct ReadScope;
impl Middleware for ReadScope {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = (ruse::security::OAuth2<OAuth>,);
    const SCOPES: &'static [&'static str] = &["deployments:read"];
}

struct OidcAuth;
impl Middleware for OidcAuth {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = (ruse::security::OpenIdConnect<Oidc>,);
    const SCOPES: &'static [&'static str] = &["openid"];
}

struct ScopedLayer;
impl SecurityLayer for ScopedLayer {
    type Middleware = ReadScope;
    async fn authenticate(
        &self,
        _credential: CredentialOf<ReadScope>,
        _cx: &mut AuthCx<'_, ReadScope>,
    ) -> AuthResult<ReadScope> {
        Ok(())
    }
}

struct OidcLayer;
impl SecurityLayer for OidcLayer {
    type Middleware = OidcAuth;
    async fn authenticate(
        &self,
        _credential: CredentialOf<OidcAuth>,
        _cx: &mut AuthCx<'_, OidcAuth>,
    ) -> AuthResult<OidcAuth> {
        Ok(())
    }
}

#[test]
fn oauth2_and_openid_schemes_and_scopes_are_documented() {
    let router = Router::new()
        .with(
            Endpoint::<Input, response::Ok<String>, (), With<(), (ReadScope,)>>::get(
                "deployments",
                "/deployments",
            )
            .handle_with((ScopedLayer,), |_| async {
                Ok(Responses::new(String::new()))
            }),
        )
        .with(
            Endpoint::<Input, response::Ok<String>, (), With<(), (OidcAuth,)>>::get(
                "oidc", "/oidc",
            )
            .handle_with((OidcLayer,), |_| async {
                Ok(Responses::new(String::new()))
            }),
        );
    let spec = spec(&router);
    assert_eq!(
        spec["components"]["securitySchemes"]["oauth"],
        json!({
            "type": "oauth2",
            "description": "Mattrax OAuth",
            "flows": {
                "authorizationCode": {
                    "authorizationUrl": "/oauth/authorize",
                    "tokenUrl": "/oauth/token",
                    "refreshUrl": "/oauth/token",
                    "scopes": {"deployments:read": "Read deployments"},
                }
            }
        })
    );
    assert_eq!(
        spec["components"]["securitySchemes"]["oidc"],
        json!({
            "type": "openIdConnect",
            "openIdConnectUrl": "https://idp.example/.well-known/openid-configuration",
        })
    );
    assert_eq!(
        spec["paths"]["/deployments"]["get"]["security"],
        json!([{"oauth": ["deployments:read"]}])
    );
    assert_eq!(
        spec["paths"]["/oidc"]["get"]["security"],
        json!([{"oidc": ["openid"]}])
    );
    let schema: Value = serde_json::from_str(include_str!("schemas/openapi-3.1.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&spec)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

// Custom schemes -----------------------------------------------------------

/// A DPoP-style scheme: `Authorization: DPoP <token>`.
struct Dpop;
impl Scheme for Dpop {
    const META: SchemeMeta = SchemeMeta {
        name: "dpop",
        description: Some("A DPoP-bound token"),
        kind: SchemeKind::Http { scheme: "DPoP" },
    };
    type Credential = Redacted<String>;

    fn decode(request: &LayerRequest) -> Self::Credential {
        let token = ruse::security::authorization(request.headers(), "dpop");
        Redacted::new(token.unwrap_or_default().to_owned())
    }

    fn present(credential: &Self::Credential) -> bool {
        !credential.expose().is_empty()
    }

    fn apply(credential: &Self::Credential, request: &mut http::Request<Body>) {
        ruse::security::set_authorization(request, "DPoP", credential.expose());
    }
}

/// A `DPoP` token or a session token.
struct DeviceAuth;
impl Middleware for DeviceAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
    type Security = (Dpop, Bearer<Session>);
}

pass_through!(DeviceLayer, DeviceAuth);

#[test]
fn custom_http_schemes_are_documented_and_stay_alternatives() {
    let router = Router::new().with(
        Endpoint::<Input, response::Ok<String>, (), With<(), (DeviceAuth, AdminAuth)>>::get(
            "device", "/device",
        )
        .handle_with((DeviceLayer, AdminLayer), |_| async {
            Ok(Responses::new(String::new()))
        }),
    );
    let spec = spec(&router);
    assert_eq!(
        spec["components"]["securitySchemes"]["dpop"],
        json!({"type": "http", "scheme": "DPoP", "description": "A DPoP-bound token"})
    );
    // Schemes in one middleware are alternatives; middleware are all required.
    assert_eq!(
        spec["paths"]["/device"]["get"]["security"],
        json!([{"dpop": [], "admin": []}, {"session": [], "admin": []}])
    );
    let schema: Value = serde_json::from_str(include_str!("schemas/openapi-3.1.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(validator.is_valid(&spec));
}
