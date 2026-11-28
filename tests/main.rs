//! Files that need a process or crate root to themselves, such as one that
//! sets the panic hook, are test binaries of their own, listed in `Cargo.toml`.

mod support;

mod authentication;
mod authorization;
mod base_path;
mod boot;
mod broadcast;
mod broadcast_channels;
mod cache;
#[cfg(feature = "database-sqlite")]
mod cache_database;
mod cache_extensions;
mod cache_failover;
mod cache_headers;
mod cache_logging;
#[cfg(feature = "redis")]
mod cache_redis;
mod concurrency;
mod config;
mod config_sections;
mod console;
mod console_choices;
mod console_functions;
mod console_interaction;
mod console_presentation;
mod console_signals;
mod console_verbosity;
mod container;
mod container_discovery;
mod context;
mod context_values;
mod cookies;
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
mod defaults;
mod errors;
mod event_fakes;
#[cfg(feature = "database-sqlite")]
mod event_transactions;
mod events;
mod feature;
#[cfg(feature = "database-sqlite")]
mod feature_database;
mod feature_templates;
mod files;
mod hashing;
mod head;
mod head_inertia;
mod headers;
mod http;
mod http_client;
mod http_client_retries;
mod http_client_uploads;
mod inertia;
mod logging;
mod lottery;
mod mail;
mod middleware_functions;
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
mod module_layers;
mod notifications;
mod once_attribute;
#[cfg(feature = "database-sqlite")]
mod pagination;
#[cfg(all(feature = "database-sqlite", feature = "database-postgres"))]
#[path = "fixtures/postgres_proxy.rs"]
mod postgres_proxy;
mod processes;
mod queue;
#[cfg(feature = "database-sqlite")]
mod queue_batches;
mod queue_callbacks;
mod queue_chains;
mod queue_debounce;
mod queue_drivers;
mod queue_listeners;
mod queue_middleware;
#[cfg(feature = "database-sqlite")]
mod queue_models;
#[cfg(feature = "redis")]
mod queue_redis;
#[cfg(feature = "database")]
mod queue_worker;
mod rate_limiting;
#[cfg(feature = "redis")]
mod redis;
#[cfg(feature = "database-sqlite")]
mod refresh_database;
mod requests;
mod resources;
mod root_views;
mod routing;
mod schedule;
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
mod server;
#[cfg(feature = "database-sqlite")]
mod session_database;
#[cfg(feature = "redis")]
mod session_redis;
mod session_stores;
mod signed;
mod slack;
mod sms;
mod social;
mod sse;
mod storage;
mod storage_http;
mod storage_laravel_cloud;
#[cfg(feature = "s3")]
mod storage_s3;
mod streamed;
mod streaming;
mod tasks;
mod testing;
#[cfg(feature = "database-sqlite")]
mod testing_database;
mod time;
mod uploads;
mod validation;
mod validation_addresses;
mod validation_async;
mod validation_catalog;
mod validation_classic;
mod validation_comparisons;
mod validation_composition;
#[cfg(feature = "database-sqlite")]
mod validation_database;
mod validation_dates;
mod validation_datetime;
mod validation_decimals;
mod validation_membership;
mod validation_messages;
mod validation_numeric;
mod validation_patterns;
mod validation_rules;
mod validation_shapes;
mod validation_time;
mod vendor;
mod view_engines;
mod views;
mod web;
mod workflows;
mod workspace_layout;
