//! Reproducer for native PostgreSQL inet decoding via the public database API.
//!
//! Laravel Rust 0.3.0 can map IpAddr to text columns, but a PostgreSQL inet
//! column is returned in binary format. Reading it as IpAddr currently routes
//! through String decoding and produces a type-mismatch error.
//!
//! This deliberately failing test is ignored until native inet decoding is
//! implemented. To reproduce:
//!
//! LARAVEL_TEST_POSTGRES_URL=postgres://... cargo test --features database-postgres \\
//!     --test postgres_inet_repro postgres_inet_decodes_as_ipaddr -- --ignored

#[cfg(feature = "database-postgres")]
use std::net::IpAddr;

#[cfg(feature = "database-postgres")]
use laravel::config::database::{ConnectionConfig, Database};
#[cfg(feature = "database-postgres")]
use laravel::db::DatabaseManager;

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "known limitation: native PostgreSQL inet is not decoded as IpAddr"]
async fn postgres_inet_decodes_as_ipaddr() -> laravel::Result<()> {
    let mut config = ConnectionConfig::new(std::env::var("LARAVEL_TEST_POSTGRES_URL")?);
    config.max_connections = 1;
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect(config)?;

    for address in ["192.0.2.1", "2001:db8::1"] {
        let ip: IpAddr = address.parse()?;

        // Confirm the supported workaround: PostgreSQL host(inet) returns text.
        let cast_sql = format!("SELECT host('{address}'::inet)");
        assert_eq!(connection.query(&cast_sql).scalar::<IpAddr>().await?, Some(ip));

        // Desired native behavior; this currently fails with:
        // Rust type `String` is not compatible with PostgreSQL type `inet`.
        let native_sql = format!("SELECT '{address}'::inet");
        assert_eq!(connection.query(&native_sql).scalar::<IpAddr>().await?, Some(ip));
    }

    connection.close().await;
    Ok(())
}
