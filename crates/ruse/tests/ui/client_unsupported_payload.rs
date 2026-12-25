//! The client has no encoder for every payload kind: a `Multipart` form
//! needs a `Serialize` type, and `MultipartStream` and `OneOf` can't be sent.

use ruse::{Endpoint, Form, Json, Multipart, MultipartStream, OneOf, one_of::Two, response, Input};
use serde::Deserialize;
use specta::Type;

#[derive(Deserialize, Type)]
struct Upload {
    name: String,
}

#[derive(Deserialize, Type)]
struct JsonBody {
    name: String,
}

#[derive(Deserialize, Type)]
struct FormBody {
    name: String,
}

type UploadApi = Endpoint<Input<(), (), (), Multipart<Upload>>, response::Ok<()>>;
const UPLOAD: UploadApi = Endpoint::post("upload", "/upload");

type OneOfApi = Endpoint<Input<(), (), (), OneOf<(Json<JsonBody>, Form<FormBody>)>>, response::Ok<()>>;
const ONE_OF: OneOfApi = Endpoint::post("oneOf", "/one-of");

fn encode<P: ruse::client::ClientPayload>(value: <P as ruse::PayloadPart>::Value) {
    let _ = P::encode(value, None);
}

fn encodable<P: ruse::client::ClientPayload>() {}

fn main() {
    encode::<Multipart<Upload>>(Upload {
        name: String::new(),
    });
    encodable::<MultipartStream<Upload>>();
    encode::<OneOf<(Json<JsonBody>, Form<FormBody>)>>(Two::A(JsonBody {
        name: String::new(),
    }));

    let client = ruse::test::client(ruse::Router::new());
    let _ = UPLOAD.call(
        &client,
        ruse::client::Args::new((), (), (), Upload { name: String::new() }),
    );
    let _ = ONE_OF.call(
        &client,
        ruse::client::Args::new(
            (),
            (),
            (),
            Two::A(JsonBody {
                name: String::new(),
            }),
        ),
    );
}