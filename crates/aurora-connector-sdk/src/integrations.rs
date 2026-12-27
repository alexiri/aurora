//! The integrations a connector has open, by id.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use uuid::Uuid;

use crate::connector::IntegrationHandle;

/// A shared map of the open integrations; an entry leaves when its handle closes.
#[derive(Debug)]
pub struct Integrations<I>(RwLock<BTreeMap<Uuid, Arc<I>>>);

impl<I> Default for Integrations<I> {
    fn default() -> Self {
        Self(RwLock::new(BTreeMap::new()))
    }
}

impl<I> From<BTreeMap<Uuid, Arc<I>>> for Integrations<I> {
    fn from(map: BTreeMap<Uuid, Arc<I>>) -> Self {
        Self(RwLock::new(map))
    }
}

impl<I> Integrations<I> {
    fn read(&self) -> RwLockReadGuard<'_, BTreeMap<Uuid, Arc<I>>> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, BTreeMap<Uuid, Arc<I>>> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, id: Uuid) -> Option<Arc<I>> {
        self.read().get(&id).cloned()
    }

    pub fn values(&self) -> Vec<Arc<I>> {
        self.read().values().cloned().collect()
    }

    /// The first answer `f` gives for an open integration.
    pub fn find_map<T>(&self, f: impl FnMut(&Arc<I>) -> Option<T>) -> Option<T> {
        self.read().values().find_map(f)
    }

    /// [`Self::get`], giving an integration that is being opened a few seconds: an operation
    /// can be claimed in the moment the configuration hands over its integration.
    pub async fn wait(&self, id: Uuid) -> Option<Arc<I>> {
        let mut found = self.get(id);
        for _ in 0..100 {
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            found = self.get(id);
        }
        found
    }

    /// Puts `value` under the handle's id. Once the handle closes, `stop` runs and the entry
    /// is removed, unless a newer open of the same integration replaced it.
    pub fn insert_until_closed(
        self: &Arc<Self>,
        handle: IntegrationHandle,
        value: Arc<I>,
        stop: impl FnOnce(&I) + Send + 'static,
    ) where
        I: Send + Sync + 'static,
    {
        let id = handle.id();
        self.write().insert(id, value.clone());
        let all = self.clone();
        tokio::spawn(async move {
            handle.closed().await;
            stop(&value);
            let mut all = all.write();
            if all.get(&id).is_some_and(|i| Arc::ptr_eq(i, &value)) {
                all.remove(&id);
            }
        });
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn closing_a_replaced_handle_keeps_the_newer_entry() {
        let all = Arc::new(Integrations::<u8>::default());
        let id = Uuid::from_u128(1);
        let (old, new) = (IntegrationHandle::new(id), IntegrationHandle::new(id));
        let (old_stopped, old_done) = oneshot::channel();
        let (new_stopped, new_done) = oneshot::channel();
        all.insert_until_closed(old.clone(), Arc::new(1), move |v| {
            old_stopped.send(*v).unwrap();
        });
        all.insert_until_closed(new.clone(), Arc::new(2), move |v| {
            new_stopped.send(*v).unwrap();
        });

        old.close();
        assert_eq!(old_done.await.unwrap(), 1);
        // The close task removes the entry without yielding after `stop`.
        assert_eq!(all.get(id).as_deref(), Some(&2));

        new.close();
        assert_eq!(new_done.await.unwrap(), 2);
        assert!(all.get(id).is_none());
    }

    #[tokio::test]
    async fn wait_finds_an_integration_that_opens_later() {
        let all = Arc::new(Integrations::<u8>::default());
        let id = Uuid::from_u128(1);
        let handle = IntegrationHandle::new(id);
        let (later, keep) = (all.clone(), handle.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            later.insert_until_closed(keep, Arc::new(7), |_| {});
        });
        assert_eq!(all.wait(id).await.as_deref(), Some(&7));
    }
}
