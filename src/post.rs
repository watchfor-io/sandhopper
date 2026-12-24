//! The second thread. It owns the connection and nothing else: a request goes in, an answer comes out.
//!
//! A name lookup or a dead network may keep it busy for as long as they like;
//! the main thread goes on measuring.

use crate::net::{Answer, Client, Parcel, Timing, Trouble};
use crate::sys;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};

/// Enough for a TLS handshake several times over. Only what is touched costs memory.
const STACK: usize = 256 * 1024;

struct Job {
    parcel: Parcel,
    /// The old connection died with the restore: do not even try it.
    fresh: bool,
}

struct Done {
    result: Result<Answer, Trouble>,
    timing: Timing,
}

/// The main thread's end.
pub struct Post {
    jobs: SyncSender<Job>,
    done: Receiver<Done>,
    /// Rings when an answer is there.
    bell: File,
    /// Rung by the main thread to break off a request.
    cancel: Arc<File>,
    busy: bool,
    /// The answer to the request on its way is of no interest any more.
    outdated: bool,
    fresh: bool,
}

fn ring(bell: &File) {
    let _ = (&mut &*bell).write(&1_u64.to_ne_bytes()); // full means that it rings already
}

fn silence(bell: &File) {
    let _ = (&mut &*bell).read(&mut [0; 8]); // empty means that it is silent already
}

impl Post {
    /// Starts the thread.
    pub fn start(mut client: Client) -> io::Result<Self> {
        let (jobs, todo) = sync_channel::<Job>(1);
        let (finished, done) = sync_channel::<Done>(1);
        let bell = sys::bell()?;
        let cancel = Arc::new(sys::bell()?);
        client.cancel_with(cancel.clone());
        let door = bell.try_clone()?;
        std::thread::Builder::new().name("sandhopper-post".into()).stack_size(STACK).spawn(move || {
            while let Ok(mut job) = todo.recv() {
                if job.fresh {
                    client.forget();
                }
                let mut timing = Timing::default();
                let result = client.send(&mut job.parcel, &mut timing);
                drop(job);
                if finished.send(Done { result, timing }).is_err() {
                    break;
                }
                ring(&door);
            }
        })?;
        Ok(Self { jobs, done, bell, cancel, busy: false, outdated: false, fresh: false })
    }

    /// What to wait on.
    pub fn bell(&self) -> BorrowedFd<'_> {
        self.bell.as_fd()
    }

    /// Whether a request is on its way.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Sends a request. Only when not busy.
    pub fn send(&mut self, parcel: Parcel) {
        // The thread waits for work now, so an old ring of the bell can be meant for nobody.
        silence(&self.cancel);
        let job = Job { parcel, fresh: std::mem::take(&mut self.fresh) };
        self.busy = self.jobs.try_send(job).is_ok();
    }

    /// Breaks off what is on its way and drops the connection: after a restore both are of the past.
    pub fn start_over(&mut self) {
        self.fresh = true;
        if self.busy {
            self.outdated = true;
            ring(&self.cancel);
        }
    }

    /// The answer, if there is one that still matters.
    pub fn answer(&mut self) -> Option<(Result<Answer, Trouble>, Timing)> {
        silence(&self.bell);
        match self.done.try_recv() {
            Ok(done) => {
                self.busy = false;
                (!std::mem::take(&mut self.outdated)).then_some((done.result, done.timing))
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }
}
