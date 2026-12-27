//! The turns of a harness that starts one child per turn (codex, goose, opencode): one turn at a
//! time, stopped by abort and release, with one terminal event.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, mpsc};

use crate::harness::{HarnessError, HarnessEvent, HarnessEventStream};

/// Stops the child of the running turn.
type KillSwitch = Box<dyn FnOnce() + Send>;

/// The running turn's [`KillSwitch`], if it has not been used.
#[derive(Clone, Default)]
pub(crate) struct KillSlot(Arc<Mutex<Option<KillSwitch>>>);

impl KillSlot {
    pub fn kill(&self) {
        if let Ok(mut k) = self.0.lock()
            && let Some(k) = k.take()
        {
            k();
        }
    }
}

#[derive(Default)]
pub(crate) struct Turns {
    running: Arc<AtomicBool>,
    abort: Option<Arc<Notify>>,
    pub kill: KillSlot,
}

impl Turns {
    /// Claims the session for a turn. A caller that then fails to start it calls [`Turns::failed`].
    pub fn begin(&self) -> Result<(), HarnessError> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(HarnessError::new(
                "harness_failed",
                "a turn is already running",
            ));
        }
        Ok(())
    }

    pub fn failed(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Runs the started child's turn: `drive` sends the events and returns the terminal one, which
    /// is sent once the child is stopped and the session is free again.
    pub fn run<F, Fut>(&mut self, kill: KillSwitch, drive: F) -> HarnessEventStream
    where
        F: FnOnce(mpsc::Sender<HarnessEvent>, Arc<Notify>) -> Fut,
        Fut: Future<Output = HarnessEvent> + Send + 'static,
    {
        if let Ok(mut k) = self.kill.0.lock() {
            *k = Some(kill);
        }
        let (tx, rx) = mpsc::channel(64);
        let abort = Arc::new(Notify::new());
        self.abort = Some(abort.clone());
        let turn = drive(tx.clone(), abort);
        let running = self.running.clone();
        let kill = self.kill.clone();
        tokio::spawn(async move {
            let end = turn.await;
            // The child is done (or being abandoned): make sure nothing lingers.
            kill.kill();
            running.store(false, Ordering::SeqCst);
            let _ = tx.send(end).await;
        });
        rx
    }

    pub fn abort(&self) {
        if self.running.load(Ordering::SeqCst) {
            if let Some(a) = &self.abort {
                a.notify_one();
            }
            self.kill.kill();
        }
    }

    pub fn release(&self) {
        if let Some(a) = &self.abort
            && self.running.load(Ordering::SeqCst)
        {
            a.notify_one();
        }
        self.kill.kill();
    }
}

pub(crate) fn err(code: &str, message: &str) -> HarnessEvent {
    HarnessEvent::Error {
        code: code.into(),
        message: message.into(),
    }
}
