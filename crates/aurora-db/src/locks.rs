//! One connection's credential lock (`docs/08 §8` step 2): an in-process striped mutex plus the
//! session advisory lock `aurora:refresh:<id>`. Everything that rewrites a connection's sealed
//! credential outside a person's own request takes it: the gateway's refresh and mint, and the
//! API's connector write-back (`08 §8.1`), so the two never interleave.

use crate::DbError;
use crate::repo::gateway as repo;
use sqlx::PgPool;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;
use std::time::Duration;
use uuid::Uuid;

const STRIPES: usize = 64;
const LOCK_POLL: Duration = Duration::from_millis(25);

/// The in-process half of the lock; one per process component that takes it.
pub struct RefreshLocks {
    stripes: Vec<tokio::sync::Mutex<()>>,
}

impl Default for RefreshLocks {
    fn default() -> Self {
        Self {
            stripes: (0..STRIPES).map(|_| tokio::sync::Mutex::new(())).collect(),
        }
    }
}

/// Held until [`RefreshGuard::release`]; dropping it without releasing closes its database
/// connection, which ends the session lock.
pub struct RefreshGuard<'a> {
    _local: tokio::sync::MutexGuard<'a, ()>,
    pg: Option<PoolConnection<Postgres>>,
    id: Uuid,
}

impl RefreshLocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// The lock of connection `id`; `Ok(None)` when another holder kept it for all of `wait`.
    pub async fn acquire(
        &self,
        pool: &PgPool,
        id: Uuid,
        wait: Duration,
    ) -> Result<Option<RefreshGuard<'_>>, DbError> {
        let stripe = &self.stripes[(id.as_u128() % STRIPES as u128) as usize];
        let local = stripe.lock().await;
        let mut pg = pool.acquire().await?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if repo::try_refresh_lock(&mut pg, id).await? {
                return Ok(Some(RefreshGuard {
                    _local: local,
                    pg: Some(pg),
                    id,
                }));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(LOCK_POLL).await;
        }
    }
}

impl RefreshGuard<'_> {
    /// Releases the session lock and returns the connection to the pool.
    pub async fn release(mut self) {
        if let Some(mut pg) = self.pg.take()
            && !matches!(repo::refresh_unlock(&mut pg, self.id).await, Ok(true))
        {
            // Never return a connection that may still hold the session lock to the pool.
            drop(pg.detach());
        }
    }
}

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        if let Some(pg) = self.pg.take() {
            drop(pg.detach());
        }
    }
}
