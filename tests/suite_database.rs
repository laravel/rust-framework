//! Database, schema, migration, model, pagination, and search integration tests.

mod support;

// The default soft limit is 8192. This suite opens a SQLite file, its journal, and a Tokio
// runtime for hundreds of tests at once, and the later ones then fail with "Too many open files"
// or SQLite's "unable to open database file". The hard limit is left as the system set it.
#[cfg(unix)]
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".init_array"))]
static RAISE_OPEN_FILE_LIMIT: unsafe extern "C" fn() = raise_open_file_limit;

#[cfg(unix)]
unsafe extern "C" fn raise_open_file_limit() {
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let desired = 65_536;
        let cap = if limit.rlim_max == libc::RLIM_INFINITY {
            desired
        } else {
            desired.min(limit.rlim_max)
        };
        if limit.rlim_cur < cap {
            limit.rlim_cur = cap;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

#[cfg(feature = "database-sqlite")]
mod database;
#[cfg(feature = "database-sqlite")]
mod database_joining;
#[cfg(feature = "database-sqlite")]
mod database_management;
#[cfg(feature = "database-sqlite")]
mod database_neutral;
#[cfg(feature = "database-sqlite")]
mod database_options;
#[cfg(feature = "database-sqlite")]
mod database_queries;
#[cfg(feature = "database-sqlite")]
mod database_query_aggregates;
#[cfg(feature = "database-sqlite")]
mod database_query_builder;
#[cfg(feature = "database-sqlite")]
mod database_schema;
#[cfg(feature = "database-sqlite")]
mod database_writes;
#[cfg(feature = "database-sqlite")]
mod migrations;
#[cfg(feature = "database-sqlite")]
mod model_columns;
#[cfg(feature = "database-sqlite")]
mod model_databases;
#[cfg(feature = "database-sqlite")]
mod model_factories;
#[cfg(feature = "database-sqlite")]
mod model_filters;
#[cfg(feature = "database-sqlite")]
mod model_lifecycle;
#[cfg(feature = "database-sqlite")]
mod model_morphs;
#[cfg(feature = "database-sqlite")]
mod model_queries;
#[cfg(feature = "database-sqlite")]
mod model_relations;
#[cfg(feature = "database-sqlite")]
mod model_through;
#[cfg(feature = "database-sqlite")]
mod models;
#[cfg(feature = "database-sqlite")]
mod pagination;
#[cfg(all(feature = "database-sqlite", feature = "database-postgres"))]
#[path = "fixtures/postgres_proxy.rs"]
mod postgres_proxy;
#[cfg(feature = "database-sqlite")]
mod refresh_database;
#[cfg(feature = "database-sqlite")]
mod schema_dump;
#[cfg(all(feature = "search", feature = "database-sqlite"))]
mod search;
#[cfg(all(feature = "search", feature = "database-sqlite"))]
mod search_engines;
#[cfg(all(feature = "search", feature = "database-sqlite"))]
mod search_semantic;
#[cfg(feature = "database-sqlite")]
mod seeders;
#[cfg(feature = "database-sqlite")]
mod testing_database;
#[cfg(feature = "database-sqlite")]
mod tinker_database;
