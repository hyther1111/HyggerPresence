//! Single-owner work queues. No application mutex is held during a job.
//! Only call downwards (engine -> config, hook session -> storage). Never
//! synchronously call the same queue or send a request back up the chain.
use std::sync::mpsc;

type Job<T> = Box<dyn FnOnce(&mut T) + Send>;

pub(crate) struct Serial<T>(mpsc::Sender<Job<T>>);

impl<T: Send + 'static> Serial<T> {
    pub fn new(name: &str, mut value: T) -> Self {
        let (tx, rx) = mpsc::channel::<Job<T>>();
        std::thread::Builder::new().name(name.into()).spawn(move || {
            for job in rx {
                // A failed request disconnects only its own reply channel.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut value)));
            }
        }).expect("start service queue");
        Self(tx)
    }

    pub fn post(&self, job: impl FnOnce(&mut T) + Send + 'static) {
        self.0.send(Box::new(job)).expect("service queue closed");
    }

    pub fn call<R: Send + 'static>(&self, job: impl FnOnce(&mut T) -> R + Send + 'static) -> R {
        let (reply, result) = mpsc::sync_channel(1);
        self.post(move |value| { let _ = reply.send(job(value)); });
        result.recv().expect("service request failed")
    }
}
