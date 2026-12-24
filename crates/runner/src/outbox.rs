//! What Dar has not stored yet. A newer version of an entry replaces the older one, and
//! everything is sent again on a new connection.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use dar_agent_protocol::{ThreadChange, Update};
use tokio::sync::Notify;
use tokio::time::Instant;

const BATCH_BYTES: usize = 2 * 1024 * 1024;

struct Waiting {
    update: Update,
    sent: bool,
}

struct Inner {
    version: u64,
    updates: HashMap<String, Waiting>,
}

#[derive(Clone)]
pub struct Outbox {
    inner: Arc<Mutex<Inner>>,
    pub more: Arc<Notify>,
}

impl Outbox {
    pub fn new() -> Self {
        // Larger than any version of an earlier run.
        let version = (crate::state::now_ms() as u64) << 10;
        Self {
            inner: Arc::new(Mutex::new(Inner {
                version,
                updates: HashMap::new(),
            })),
            more: Arc::new(Notify::new()),
        }
    }

    /// Until there is more to send, but not before `next`. It can be given up at any time: the
    /// signal is taken last, or it would be lost with whoever stopped waiting.
    pub async fn wait(&self, next: Instant) {
        tokio::time::sleep_until(next).await;
        self.more.notified().await;
    }

    pub fn put(&self, thread_id: &str, change: ThreadChange) {
        let mut inner = self.inner.lock().expect("outbox");
        inner.version += 1;
        let update = Update {
            thread_id: thread_id.to_owned(),
            version: inner.version,
            change,
        };
        let waiting = Waiting {
            sent: false,
            update,
        };
        inner.updates.insert(waiting.update.key(), waiting);
        drop(inner);
        self.more.notify_one();
    }

    pub fn stored(&self, versions: &BTreeMap<String, u64>) {
        let mut inner = self.inner.lock().expect("outbox");
        for (key, version) in versions {
            if inner
                .updates
                .get(key)
                .is_some_and(|w| w.update.version <= *version)
            {
                inner.updates.remove(key);
            }
        }
    }

    /// A new connection starts from what is not stored.
    pub fn again(&self) {
        let mut inner = self.inner.lock().expect("outbox");
        for waiting in inner.updates.values_mut() {
            waiting.sent = false;
        }
        drop(inner);
        self.more.notify_one();
    }

    /// The next updates to send, oldest first. Empty when there are none.
    pub fn take(&self) -> Vec<Update> {
        let mut inner = self.inner.lock().expect("outbox");
        let mut open: Vec<&mut Waiting> = inner.updates.values_mut().filter(|w| !w.sent).collect();
        open.sort_by_key(|w| w.update.version);
        let mut bytes = 0;
        let mut batch = Vec::new();
        for waiting in open {
            bytes += serde_json::to_string(&waiting.update).map_or(0, |s| s.len());
            if !batch.is_empty() && bytes > BATCH_BYTES {
                break;
            }
            waiting.sent = true;
            batch.push(waiting.update.clone());
        }
        batch
    }

    pub fn threads(&self) -> HashSet<String> {
        let inner = self.inner.lock().expect("outbox");
        inner
            .updates
            .values()
            .map(|w| w.update.thread_id.clone())
            .collect()
    }

    pub fn forget(&self, thread_id: &str) {
        let mut inner = self.inner.lock().expect("outbox");
        inner.updates.retain(|_, w| w.update.thread_id != thread_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dar_agent_protocol::{RunnerState, ThreadStatus};

    fn state(status: ThreadStatus) -> ThreadChange {
        ThreadChange::State(RunnerState {
            status,
            ..RunnerState::default()
        })
    }

    #[tokio::test]
    async fn an_interrupted_wait_loses_nothing() {
        use std::time::Duration;
        let outbox = Outbox::new();
        outbox.put("t", state(ThreadStatus::Idle));
        let next = Instant::now() + Duration::from_millis(60);
        let short = tokio::time::timeout(Duration::from_millis(5), outbox.wait(next));
        assert!(short.await.is_err());
        let rest = tokio::time::timeout(Duration::from_secs(5), outbox.wait(next));
        assert!(rest.await.is_ok());
    }

    #[test]
    fn the_last_version_stays_until_it_is_stored() {
        let outbox = Outbox::new();
        outbox.put("t", state(ThreadStatus::Running));
        let first = outbox.take();
        outbox.put("t", state(ThreadStatus::Idle));
        // The answer to the first version says nothing about the second.
        outbox.stored(&[("t".to_owned(), first[0].version)].into());
        let second = outbox.take();
        assert_eq!(second.len(), 1);
        assert!(outbox.take().is_empty());
        outbox.again();
        assert_eq!(outbox.take(), second);
        outbox.stored(&[("t".to_owned(), second[0].version)].into());
        outbox.again();
        assert!(outbox.take().is_empty() && outbox.threads().is_empty());
    }
}
