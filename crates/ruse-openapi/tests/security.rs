//! Security schemes and middleware errors in the document.

use http::Response as HttpResponse;
use ruse::{
    Body, Endpoint, Errors, Group, GroupDef, Input, LayerRequest, Middleware, Next, Responses,
    Router, With,
    errors::{Forbidden, Unauthorized},
    response,
    security::{ApiKey, ApiKeyIn, ApiKeyName, Basic, Bearer, CredentialOf, Name, SecurityLayer},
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
    ($layer:ident, $middleware:ident, $errors:ty) => {
        struct $layer;
        impl SecurityLayer for $layer {
            type Middleware = $middleware;

            async fn authenticate(
                &self,
                _credential: CredentialOf<$middleware>,
                request: LayerRequest,
                next: Next<$middleware>,
            ) -> Result<HttpResponse<Body>, Errors<$errors>> {
                Ok(next.run(request, ()).await)
            }
        }
    };
}

pass_through!(UserLayer, UserAuth, response::Of<Unauthorized>);
pass_through!(AdminLayer, AdminAuth, response::Of<Forbidden>);
pass_through!(ClashLayer, Clash, ());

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
        request: LayerRequest,
        next: Next<ReadScope>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, ()).await)
    }
}

struct OidcLayer;
impl SecurityLayer for OidcLayer {
    type Middleware = OidcAuth;
    async fn authenticate(
        &self,
        _credential: CredentialOf<OidcAuth>,
        request: LayerRequest,
        next: Next<OidcAuth>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, ()).await)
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
