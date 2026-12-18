use ruse::{Endpoint, response, Input};

struct NotAGroup;

type Api = Endpoint<Input, response::Ok<()>, (), NotAGroup>;

const API: Api = Endpoint::get("x", "/x");

fn main() {}
