//! Unit tests of the framework's internal crates that need an application, which only this crate can build.

#[cfg(unix)]
mod console_console_signals;
mod http_auth_pages;
mod http_http_sse;
mod notifications_mail_attachment;
mod notifications_mail_pending;
mod notifications_slack_channel;
mod notifications_sms_pending;
mod queue_broadcast_reverb;
mod queue_event;
mod queue_queue_delivery;
mod workflow_workflow_store;
