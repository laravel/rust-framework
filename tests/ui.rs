//! The compile errors for common handler, route parameter, and error status mistakes.
//!
//! Compiler output changes between Rust releases and with the dependency graph, so the snapshots
//! match the stable toolchain with every feature enabled, and only run there. After a toolchain
//! update, review and refresh them with `TRYBUILD=overwrite cargo test --all-features --test ui`.

#[rustversion::attr(not(stable), ignore = "the snapshots match the stable compiler's output")]
#[test]
fn compile_errors_name_the_mistake() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
