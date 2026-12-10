//! A basic Ruse application.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ruse::{Endpoint, Method, Response, Router};

pub struct PathParams;
pub struct QueryParms;
pub struct CommonRequestHeaders;
pub struct JsonRequestBody;
pub struct JsonRequestHeaders;
pub struct FormRequestBody;
pub struct FormRequestHeaders;
pub struct MultipartRequestBody;
pub struct MultipartRequestHeaders;

pub struct BodyCreated;
pub struct BodyCreatedHeaders;
pub struct BodyAccepted;
pub struct BodyAcceptedHeaders;

pub struct Unauthorized;
pub struct ValidationError;

const COMPLEX_ENDPOINT: Endpoint<
    (PathParams, QueryParms, CommonRequestHeaders),
    (A, B, C),
    (Unauthorized, ValidationError),
> = Endpoint::get("complexEndpoint", "/complex")
    .annotate(OpenAPI::Summary, "bruh")
    .annotate(OpenAPI::Deprecated, false)
    .path::<PathParams>()
    .query::<QueryParms>()
    .headers::<CommonRequestHeaders>()
    .payloads((
        Payload::json::<CreateUserJson>()
            .headers::<JsonRequestHeaders>()
            .annotate(OpenAPI::Description, "this is one of the bodies"),
        Payload::json::<FormRequestBody>().headers::<FormRequestHeaders>(),
        Payload::json::<MultipartRequestBody>().headers::<MultipartRequestHeaders>(),
    ))
    .responses((
        Response::created::<BodyCreated>().headers::<BodyCreatedHeaders>(),
        Response::accepted::<BodyAccepted>().headers::<BodyAcceptedHeaders>(),
    ))
    .errors((
        Response::unauthorized::<Unauthorized>(),
        Response::unprocessable::<ValidationError>(),
    ));

fn complex_endpoint() -> Result<Response<(A, B, C)>, Any<(Unauthorized, ValidationError)>> {
    if true {
        return Ok(UserNotFound.into_response());
    } else if false {
        fn todo() -> Result<(), Unauthorized> {
            todo!();
        }

        todo()?;
    } else if false {
        return Err(Any::from(Unauthorized));
    }

    Ok(User.into_response())
}

fn inline_endpoint() -> ErasedEndpoint {
    Endpoint::get("inlineComplexEndpoint", "/complex/inline")
        .path::<PathParams>()
        .query::<QueryParms>()
        .headers::<CommonRequestHeaders>()
        .payloads((
            Payload::json::<CreateUserJson>().headers::<JsonRequestHeaders>(),
            Payload::json::<FormRequestBody>().headers::<FormRequestHeaders>(),
            Payload::json::<MultipartRequestBody>().headers::<MultipartRequestHeaders>(),
        ))
        .responses((
            Response::created::<BodyCreated>().headers::<BodyCreatedHeaders>(),
            Response::accepted::<BodyAccepted>().headers::<BodyAcceptedHeaders>(),
        ))
        .errors((
            Response::unauthorized::<Unauthorized>(),
            Response::unprocessable::<ValidationError>(),
        ))
        .handle(complex_endpoint)
}

#[tokio::main]
async fn main() {
    println!("Hello World!");

    let router = Router::new()
        // .with(inline_endpoint()) // valid alternative to line below
        .with(COMPLEX_ENDPOINT.handle(complex_endpoint));

    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
    // All of the following should be valid too:
    // ruse_hyper::serve((Ipv4Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((Ipv6Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((IpAddr::from(Ipv4Addr::LOCALHOST), 3000), router).await.unwrap();
    // ruse_hyper::serve(
    //     tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap(),
    //     router,
    // ).await.unwrap();
}
