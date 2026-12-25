use ruse::{Accepts, Endpoint, Input, Representations, Responses, Text, codec, one_of::Two, response};

#[derive(serde::Serialize, specta::Type)]
struct Report {
    title: String,
}

// An entry has one codec; `Accepts` with two can't say which one was sent.
const REPORT: Endpoint<
    Input,
    response::Ok<Representations<(Accepts<Report, (codec::Json, codec::Form)>, Text)>>,
> = Endpoint::get("report", "/report");

fn main() {
    let _ = REPORT.handle(|_req| async { Ok(Responses::new(Two::B(String::new()))) });
}
