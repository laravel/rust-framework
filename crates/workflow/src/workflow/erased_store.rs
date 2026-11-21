//! The store as the framework holds it, without its type.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::Timestamp;

use super::RunId;
use super::store::{Claim, Entry, Filter, NewRun, Outcome, RunRecord, Store};
use crate::Result;

/// A [`Store`] behind `dyn`, as the framework holds the application's store.
pub trait ErasedStore: Send + Sync + 'static {
    fn create(&self, run: NewRun) -> BoxFuture<'_, Result<Option<RunId>>>;
    fn claim(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<Claim>>;
    fn record(&self, id: RunId, entry: Entry) -> BoxFuture<'_, Result<bool>>;
    fn wait<'a>(&'a self, id: RunId, token: &'a str, number: u32) -> BoxFuture<'a, Result<Option<String>>>;
    fn stop_waiting<'a>(&'a self, id: RunId, token: &'a str) -> BoxFuture<'a, Result<()>>;
    fn resume<'a>(&'a self, token: &'a str, value: String) -> BoxFuture<'a, Result<Vec<RunId>>>;
    fn waiting<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Vec<RunId>>>;
    fn set_attributes(&self, id: RunId, attributes: BTreeMap<String, String>) -> BoxFuture<'_, Result<()>>;
    fn renew(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<bool>>;
    fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> BoxFuture<'_, Result<bool>>;
    fn find(&self, id: RunId) -> BoxFuture<'_, Result<Option<RunRecord>>>;
    fn entries(&self, id: RunId) -> BoxFuture<'_, Result<Vec<Entry>>>;
    fn list(&self, filter: Filter) -> BoxFuture<'_, Result<Vec<RunRecord>>>;
    fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> BoxFuture<'_, Result<bool>>;
    fn retry(&self, id: RunId, now: Timestamp) -> BoxFuture<'_, Result<bool>>;
    fn overdue(&self, now: Timestamp) -> BoxFuture<'_, Result<Vec<RunRecord>>>;
    fn prune(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>>;
    fn prune_resumes(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>>;
}

impl<S: Store> ErasedStore for S {
    fn create(&self, run: NewRun) -> BoxFuture<'_, Result<Option<RunId>>> {
        Box::pin(Store::create(self, run))
    }

    fn claim(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<Claim>> {
        Box::pin(Store::claim(self, id, lease))
    }

    fn record(&self, id: RunId, entry: Entry) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::record(self, id, entry))
    }

    fn wait<'a>(&'a self, id: RunId, token: &'a str, number: u32) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Store::wait(self, id, token, number))
    }

    fn stop_waiting<'a>(&'a self, id: RunId, token: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Store::stop_waiting(self, id, token))
    }

    fn resume<'a>(&'a self, token: &'a str, value: String) -> BoxFuture<'a, Result<Vec<RunId>>> {
        Box::pin(Store::resume(self, token, value))
    }

    fn waiting<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Vec<RunId>>> {
        Box::pin(Store::waiting(self, token))
    }

    fn set_attributes(&self, id: RunId, attributes: BTreeMap<String, String>) -> BoxFuture<'_, Result<()>> {
        Box::pin(Store::set_attributes(self, id, attributes))
    }

    fn renew(&self, id: RunId, lease: Duration) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::renew(self, id, lease))
    }

    fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::release(self, id, outcome, now))
    }

    fn find(&self, id: RunId) -> BoxFuture<'_, Result<Option<RunRecord>>> {
        Box::pin(Store::find(self, id))
    }

    fn entries(&self, id: RunId) -> BoxFuture<'_, Result<Vec<Entry>>> {
        Box::pin(Store::entries(self, id))
    }

    fn list(&self, filter: Filter) -> BoxFuture<'_, Result<Vec<RunRecord>>> {
        Box::pin(Store::list(self, filter))
    }

    fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::cancel(self, id, reason, now))
    }

    fn retry(&self, id: RunId, now: Timestamp) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::retry(self, id, now))
    }

    fn overdue(&self, now: Timestamp) -> BoxFuture<'_, Result<Vec<RunRecord>>> {
        Box::pin(Store::overdue(self, now))
    }

    fn prune(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>> {
        Box::pin(Store::prune(self, before))
    }

    fn prune_resumes(&self, before: Timestamp) -> BoxFuture<'_, Result<u64>> {
        Box::pin(Store::prune_resumes(self, before))
    }
}
