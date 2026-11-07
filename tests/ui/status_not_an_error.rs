#[derive(laravel::exceptions::Status)]
#[status(409)]
pub struct BookingConflict;

fn main() {}
