//! The contract every workflow store keeps, which the stores' tests run. The database store's test
//! needs an application, so it lives in the `laravel-rust` package and reaches the contract
//! through the `testing` feature.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;

use super::store::{PURGED_INPUT, *};
use super::{ErasedStore, RunId, Status};

fn new_run(id: RunId, now: Timestamp) -> NewRun {
    NewRun {
        id,
        workflow: "orders.checkout".into(),
        input: "{\"order_id\":1}".into(),
        context: "{}".into(),
        connection: "sync".into(),
        queue: "default".into(),
        created_at: now,
        wake_at: now,
        attributes: BTreeMap::from([("tenant".into(), "acme".into())]),
        unique: None,
        purge: false,
        tokens: Vec::new(),
    }
}

/// What every store must do: hand a run's lease to one claimer at a time, let one unfinished run
/// own a token, give a resume to the token's owner and nothing to a token without one, and number
/// a run's values in order.
pub async fn contract(store: &dyn ErasedStore) {
    let now = Timestamp::from_second(1_800_000_000).unwrap();
    let id = RunId::generate();
    assert_eq!(store.create(new_run(id, now)).await.unwrap(), Created::Saved);

    let Claim::Claimed(run, entries) = store.claim(id, Duration::from_secs(60)).await.unwrap() else {
        panic!("the first claim takes the lease");
    };
    assert_eq!(
        (run.status, run.input.as_str(), entries.len()),
        (Status::Running, "{\"order_id\":1}", 0)
    );
    assert_eq!(store.claim(id, Duration::from_secs(60)).await.unwrap(), Claim::Held);
    assert_eq!(run.attributes["tenant"], "acme");

    let entry = Entry {
        kind: Kind::Step,
        name: "charge card".into(),
        status: EntryStatus::Pending,
        tries: 1,
        output: None,
        error: Some("declined".into()),
        wake_at: Some(now),
        started_at: now,
        finished_at: None,
    };
    assert!(store.record(id, entry.clone()).await.unwrap());
    let completed = Entry {
        status: EntryStatus::Completed,
        tries: 2,
        output: Some("\"re_1\"".into()),
        error: None,
        finished_at: Some(now),
        ..entry
    };
    assert!(store.record(id, completed.clone()).await.unwrap());
    assert_eq!(
        store.entries(id).await.unwrap(),
        [completed],
        "an entry replaces its namesake"
    );

    // A resume for a token that no run owns keeps nothing, and a wait claims the token...
    assert_eq!(store.resume("late", "1".into()).await.unwrap(), Delivery::NotFound);
    assert_eq!(store.wait(id, "late", 1).await.unwrap(), Waited::Waiting);
    assert_eq!(store.waiting("late").await.unwrap(), Some(id));
    assert_eq!(store.resume("late", "2".into()).await.unwrap(), Delivery::Due(id));
    assert_eq!(store.wait(id, "late", 1).await.unwrap(), Waited::Value("2".into()));
    assert_eq!(
        store.waiting("late").await.unwrap(),
        None,
        "a run that took its value doesn't wait"
    );

    // The run still owns the token, so a value that arrives while it doesn't wait queues on it...
    assert_eq!(store.resume("late", "3".into()).await.unwrap(), Delivery::Queued(id));
    assert_eq!(store.wait(id, "late", 2).await.unwrap(), Waited::Value("3".into()));
    assert_eq!(store.wait(id, "late", 3).await.unwrap(), Waited::Waiting);
    assert_eq!(store.resume("late", "4".into()).await.unwrap(), Delivery::Due(id));
    assert_eq!(store.wait(id, "timeout", 1).await.unwrap(), Waited::Waiting);
    store.stop_waiting(id, "timeout").await.unwrap();
    assert_eq!(store.resume("timeout", "5".into()).await.unwrap(), Delivery::Queued(id));

    assert!(
        store
            .release(id, Outcome::Waiting { wake_at: None }, now)
            .await
            .unwrap()
    );
    assert!(
        !store
            .release(id, Outcome::Waiting { wake_at: None }, now)
            .await
            .unwrap()
    );
    let overdue: Vec<RunId> = store.overdue(now).await.unwrap().iter().map(|run| run.id).collect();
    assert_eq!(overdue, [id], "a value the run waits for and hasn't read is due");

    // Reading the value ends the wait, so the run is no longer due...
    assert!(matches!(
        store.claim(id, Duration::ZERO).await.unwrap(),
        Claim::Claimed(..)
    ));
    assert_eq!(store.wait(id, "late", 3).await.unwrap(), Waited::Value("4".into()));
    assert!(
        store
            .release(id, Outcome::Waiting { wake_at: None }, now)
            .await
            .unwrap()
    );
    assert!(store.overdue(now).await.unwrap().is_empty(), "taken values aren't due");
    assert!(matches!(
        store.claim(id, Duration::ZERO).await.unwrap(),
        Claim::Claimed(..)
    ));
    let failed = Outcome::Failed {
        error: "the step `charge card` failed".into(),
    };
    assert!(store.release(id, failed, now).await.unwrap());
    assert_eq!(store.claim(id, Duration::from_secs(60)).await.unwrap(), Claim::Ended);
    assert_eq!(
        store.resume("late", "6".into()).await.unwrap(),
        Delivery::NotFound,
        "a failed run gives up its tokens"
    );

    let labels = BTreeMap::from([("tenant".into(), "acme".into()), ("phase".into(), "billing".into())]);
    store.set_attributes(id, labels).await.unwrap();
    let mut filter = Filter {
        status: Some(Status::Failed),
        workflow: None,
        attributes: BTreeMap::from([("phase".into(), "billing".into())]),
        limit: 10,
    };
    let listed = store.list(filter.clone()).await.unwrap();
    assert_eq!(listed.iter().map(|run| run.id).collect::<Vec<_>>(), [id]);
    assert_eq!(listed[0].attributes.len(), 2);
    filter.attributes.insert("tenant".into(), "other".into());
    assert!(
        store.list(filter).await.unwrap().is_empty(),
        "every attribute must match"
    );
    assert!(store.retry(id, now).await.unwrap());
    assert_eq!(store.find(id).await.unwrap().unwrap().status, Status::Pending);
    assert_eq!(store.overdue(now).await.unwrap().len(), 1);
    assert_eq!(
        store.wait(id, "late", 1).await.unwrap(),
        Waited::Value("2".into()),
        "a retried run claims its token again and reads its values again"
    );
    assert!(store.cancel(id, Some("closed".into()), now).await.unwrap());
    assert!(!store.cancel(id, None, now).await.unwrap());
    let cancelled = store.find(id).await.unwrap().unwrap();
    assert_eq!(
        (cancelled.status, cancelled.error.as_deref()),
        (Status::Cancelled, Some("closed"))
    );
    assert_eq!(
        store.resume("late", "7".into()).await.unwrap(),
        Delivery::NotFound,
        "a cancelled run gives up its tokens"
    );
    assert_eq!(
        store.prune(now).await.unwrap(),
        0,
        "a run that finished at `now` isn't before it"
    );
    assert_eq!(store.prune(now + jiff::SignedDuration::from_secs(1)).await.unwrap(), 1);
    assert_eq!(store.find(id).await.unwrap(), None);

    // One unfinished run owns a token at a time, from its start when it claims the token there...
    let token = "expenses.5.decision";
    let (owner, rival, later) = (RunId::generate(), RunId::generate(), RunId::generate());
    let claiming = |id| NewRun {
        tokens: vec![token.into()],
        ..new_run(id, now)
    };
    assert_eq!(store.create(claiming(owner)).await.unwrap(), Created::Saved);
    assert_eq!(
        store.resume(token, "\"early\"".into()).await.unwrap(),
        Delivery::Queued(owner),
        "a run that claims a token at its start keeps the values sent before it waits"
    );
    assert_eq!(
        store.create(claiming(rival)).await.unwrap(),
        Created::Taken {
            token: token.into(),
            owner
        }
    );
    assert_eq!(store.find(rival).await.unwrap(), None);
    assert_eq!(store.create(new_run(later, now)).await.unwrap(), Created::Saved);
    assert_eq!(store.wait(later, token, 1).await.unwrap(), Waited::Taken(owner));
    assert!(matches!(
        store.claim(owner, Duration::ZERO).await.unwrap(),
        Claim::Claimed(..)
    ));
    assert_eq!(
        store.wait(owner, token, 1).await.unwrap(),
        Waited::Value("\"early\"".into())
    );
    let completed = Outcome::Completed { output: "null".into() };
    assert!(store.release(owner, completed, now).await.unwrap());

    // ...and a finished run gives the token up, so a stale value reaches no later run...
    assert_eq!(
        store.resume(token, "\"stale\"".into()).await.unwrap(),
        Delivery::NotFound
    );
    assert_eq!(
        store.wait(later, token, 1).await.unwrap(),
        Waited::Waiting,
        "a later run claims the token and reads none of the old values"
    );
    assert_eq!(store.waiting(token).await.unwrap(), Some(later));
    assert!(store.cancel(later, None, now).await.unwrap());

    // An unfinished run holds its unique key, and a finished one gives it up...
    let (first, second, third) = (RunId::generate(), RunId::generate(), RunId::generate());
    let unique = |id| NewRun {
        unique: Some("orders.42".into()),
        ..new_run(id, now)
    };
    assert_eq!(store.create(unique(first)).await.unwrap(), Created::Saved);
    assert_eq!(store.create(unique(second)).await.unwrap(), Created::Existing(first));
    assert_eq!(store.find(second).await.unwrap(), None);
    assert!(store.cancel(first, None, now).await.unwrap());
    assert_eq!(store.create(unique(third)).await.unwrap(), Created::Saved);

    // A purged run loses its data when it finishes, and can't be retried...
    let purged = RunId::generate();
    let run = NewRun {
        purge: true,
        ..new_run(purged, now)
    };
    store.create(run).await.unwrap();
    assert!(matches!(
        store.claim(purged, Duration::ZERO).await.unwrap(),
        Claim::Claimed(..)
    ));
    let step = Entry {
        kind: Kind::Step,
        name: "read bank details".into(),
        status: EntryStatus::Completed,
        tries: 1,
        output: Some("\"DE89\"".into()),
        error: None,
        wake_at: None,
        started_at: now,
        finished_at: Some(now),
    };
    assert!(store.record(purged, step).await.unwrap());
    let failed = Outcome::Failed { error: "secret".into() };
    assert!(store.release(purged, failed, now).await.unwrap());
    let record = store.find(purged).await.unwrap().unwrap();
    assert_eq!(
        (
            record.status,
            record.input.as_str(),
            record.error,
            record.attributes.len()
        ),
        (Status::Failed, PURGED_INPUT, None, 1)
    );
    let entries = store.entries(purged).await.unwrap();
    assert_eq!(
        (entries[0].name.as_str(), entries[0].output.as_deref()),
        ("read bank details", None)
    );
    assert!(!store.retry(purged, now).await.unwrap());
}
