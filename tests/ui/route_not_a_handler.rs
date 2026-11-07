use laravel::prelude::*;

async fn update(request: Request, session: Session) -> Redirect {
    let _ = (request, session);
    Redirect::back()
}

fn routes(route: &mut Router) {
    route.post("/profile", update);
}

fn main() {
    let _ = routes;
}
