use ruse::{Endpoint, Input, ReplyOf, RequestOf, Responses, Sse, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct Tick {
    n: u32,
}

type TicksApi = Endpoint<Input, (response::Ok<Sse<Tick>>,)>;

async fn ticks(_: RequestOf<TicksApi>) -> ReplyOf<TicksApi> {
    let items = futures_util::stream::iter(["not a tick"]);
    Ok(Responses::new(Sse::new(items)))
}

fn main() {
    let _ = TicksApi::get("ticks", "/ticks").handle(ticks);
}
