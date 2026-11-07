use laravel::prelude::*;

struct Post {
    id: u64,
}

async fn show(Params(id): Params<u64>) -> String {
    id.to_string()
}

async fn store() -> Redirect {
    let post = Post { id: 1 };
    Redirect::route(show, post)
}

fn main() {
    let _ = (store, Post { id: 1 }.id);
}
