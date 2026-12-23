use ruse::{Endpoint, Input, Json, Representations, Router, Text, client::Args, codec, response};

#[derive(serde::Deserialize, serde::Serialize, specta::Type)]
struct Report {
    title: String,
}

const REPORT: Endpoint<Input, response::Ok<Representations<(Json<Report>, Text)>>> =
    Endpoint::get("report", "/report");

async fn call() {
    let client = ruse::test::client(Router::new());
    // The endpoint has JSON and text representations, not form.
    let _ = REPORT.call(&client, Args::default().accept::<codec::Form>()).await;
}

fn main() {
    let _ = call();
}
