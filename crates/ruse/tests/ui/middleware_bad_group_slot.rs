use ruse::{Endpoint, response};

struct NotAGroup;

type Api = Endpoint<(), response::Ok<()>, (), NotAGroup>;

const API: Api = Endpoint::get("x", "/x");

fn main() {}
