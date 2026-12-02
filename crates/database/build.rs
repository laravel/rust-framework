//! Sets `no_database_driver` when the `database` feature is on without a driver feature, as in a
//! package that ships migrations and leaves the driver to the application. The connection, row,
//! and transaction enums then get an uninhabited variant, so they and their matches still compile.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(no_database_driver)");

    let enabled = |feature: &str| std::env::var_os(format!("CARGO_FEATURE_{feature}")).is_some();

    if enabled("DATABASE")
        && !["DATABASE_POSTGRES", "DATABASE_MYSQL", "DATABASE_SQLITE"]
            .into_iter()
            .any(enabled)
    {
        println!("cargo::rustc-cfg=no_database_driver");
    }
}
