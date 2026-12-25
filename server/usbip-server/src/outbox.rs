//! Writes queued messages to a socket from whichever thread has them.
//!
//! Handing a reply to a writer task costs a wakeup: the task has to be
//! scheduled before the first byte moves. For an 8-byte HID report that takes
//! longer than everything else the server does. So the thread that queued a
//! message sends it itself, without blocking, if nobody else is writing. Only
//! what the socket does not accept at once is left to the task in [`Outbox::run`].
//!
//! ## Why nothing is lost or reordered
//!
//! Messages are taken from the [`Source`] and written only while holding the
//! `wire` lock, in the order they were queued. A thread that finds the lock
//! taken returns at once: the holder looks at the queue again after releasing
//! it, so it sees everything queued before that attempt.

use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::Notify;

use usbip_core::error::{UsbIpError, UsbIpResult};
use usbip_core::secure::{WireEncoder, WireWriter};

use crate::bandwidth::TokenBucket;

/// Buffers larger than this are given back after use.
const KEEP_CAPACITY: usize = 256 * 1024;

/// A socket that can be written to without waiting.
pub trait WireSink: Send + Sync + 'static {
    /// Write some of `data`, or fail with `WouldBlock`.
    fn try_write(&self, data: &[u8]) -> io::Result<usize>;
    /// Wait until `try_write` is worth another attempt.
    fn writable(&self) -> impl Future<Output = io::Result<()>> + Send;
}

impl WireSink for OwnedWriteHalf {
    fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        OwnedWriteHalf::try_write(self, data)
    }

    async fn writable(&self) -> io::Result<()> {
        OwnedWriteHalf::writable(self).await
    }
}

/// Where an [`Outbox`] gets its messages.
pub(crate) trait Source {
    /// Move queued messages into `buf`, which is empty.
    fn next_batch(&self, buf: &mut Vec<u8>) -> Batch;
    /// Everything in `batch` has been written.
    fn sent(&self, batch: Batch);
    fn is_empty(&self) -> bool;
}

/// What a write contains.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Batch {
    pub replies: usize,
    pub urbs: usize,
    pub bytes: usize,
    /// End the session once this has been written.
    pub last: bool,
}

pub(crate) struct Outbox<W> {
    wire: Mutex<Wire<W>>,
    /// Asks the task to take over.
    wake: Notify,
}

struct Wire<W> {
    /// `None` once closed.
    sink: Option<Arc<W>>,
    encoder: WireEncoder,
    plain: Vec<u8>,
    /// The current batch in wire form, of which `written` bytes are sent.
    out: Vec<u8>,
    written: usize,
    batch: Batch,
    end: Option<UsbIpResult<()>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Progress {
    /// Nothing left to write.
    Idle,
    /// The socket is full.
    Blocked,
    /// `Wire::end` is set.
    Ended,
}

impl<W: WireSink> Outbox<W> {
    pub fn new(writer: WireWriter<W>) -> Self {
        let (encoder, sink) = writer.into_parts();
        let wire = Wire {
            sink: Some(Arc::new(sink)),
            encoder,
            plain: Vec::new(),
            out: Vec::new(),
            written: 0,
            batch: Batch::default(),
            end: None,
        };
        Self { wire: Mutex::new(wire), wake: Notify::new() }
    }

    /// Send what `source` has queued, as far as possible without waiting.
    pub fn flush(&self, source: &impl Source) {
        if self.advance(source) != Progress::Idle {
            self.wake();
        }
    }

    /// Let the task send what is queued.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Drop the socket. Later calls do nothing.
    pub fn close(&self) {
        self.lock().sink = None;
    }

    /// Write what other threads could not, until the connection fails or the
    /// last message has been sent.
    pub async fn run(
        &self,
        source: &impl Source,
        mut limit: Option<TokenBucket>,
    ) -> UsbIpResult<()> {
        let Some(sink) = self.lock().sink.clone() else { return Ok(()) };
        loop {
            let progress = match &mut limit {
                Some(bucket) => {
                    let size = self.lock().load(source)?;
                    bucket.throttle(size as u64).await;
                    self.lock().write(source)
                },
                None => self.advance(source),
            };
            match progress {
                // A limited session writes one batch at a time.
                Progress::Idle if limit.is_some() && !source.is_empty() => {},
                Progress::Idle => self.wake.notified().await,
                Progress::Blocked => sink.writable().await?,
                Progress::Ended => {
                    let mut wire = self.lock();
                    wire.sink = None;
                    return wire.end.take().unwrap_or(Ok(()));
                },
            }
        }
    }

    fn advance(&self, source: &impl Source) -> Progress {
        loop {
            let progress = match self.wire.try_lock() {
                Ok(mut wire) => wire.write(source),
                Err(TryLockError::Poisoned(wire)) => wire.into_inner().write(source),
                Err(TryLockError::WouldBlock) => return Progress::Idle,
            };
            if progress != Progress::Idle || source.is_empty() {
                return progress;
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Wire<W>> {
        self.wire.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<W: WireSink> Wire<W> {
    /// Prepare the next batch if the current one is done. Returns the size of
    /// what was prepared.
    fn load(&mut self, source: &impl Source) -> UsbIpResult<usize> {
        if !self.out.is_empty() {
            return Ok(0);
        }
        self.plain.clear();
        self.batch = source.next_batch(&mut self.plain);
        self.encoder.encode(&self.plain, &mut self.out)?;
        Ok(self.out.len())
    }

    fn write(&mut self, source: &impl Source) -> Progress {
        let Some(sink) = self.sink.clone() else { return Progress::Ended };
        if self.end.is_some() {
            return Progress::Ended;
        }
        if let Err(e) = self.load(source) {
            return self.ended(Err(e));
        }
        while self.written < self.out.len() {
            match sink.try_write(&self.out[self.written..]) {
                Ok(0) => return self.ended(Err(io::Error::from(io::ErrorKind::WriteZero).into())),
                Ok(n) => self.written += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Progress::Blocked,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
                Err(e) => return self.ended(Err(UsbIpError::from(e))),
            }
        }
        self.written = 0;
        self.out.clear();
        for buf in [&mut self.out, &mut self.plain] {
            if buf.capacity() > KEEP_CAPACITY {
                *buf = Vec::new();
            }
        }
        let batch = std::mem::take(&mut self.batch);
        if batch.replies > 0 {
            source.sent(batch);
        }
        if batch.last {
            return self.ended(Ok(()));
        }
        Progress::Idle
    }

    fn ended(&mut self, end: UsbIpResult<()>) -> Progress {
        self.end = Some(end);
        Progress::Ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    /// Accepts a few bytes at a time and is full every now and then.
    #[derive(Default)]
    struct SlowSink {
        written: Mutex<Vec<u8>>,
        calls: AtomicUsize,
        fail: AtomicBool,
    }

    impl WireSink for Arc<SlowSink> {
        fn try_write(&self, data: &[u8]) -> io::Result<usize> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if self.calls.fetch_add(1, Ordering::Relaxed) % 3 == 2 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = data.len().min(7);
            self.written.lock().unwrap().extend_from_slice(&data[..n]);
            Ok(n)
        }

        async fn writable(&self) -> io::Result<()> {
            tokio::task::yield_now().await;
            Ok(())
        }
    }

    /// Hands out numbered messages, two per batch.
    #[derive(Default)]
    struct Numbers {
        queue: Mutex<Vec<u32>>,
        next: AtomicUsize,
        sent: AtomicUsize,
        last: Option<u32>,
    }

    impl Numbers {
        fn push(&self) {
            let mut queue = self.queue.lock().unwrap();
            queue.push(self.next.fetch_add(1, Ordering::Relaxed) as u32);
        }
    }

    impl Source for Numbers {
        fn next_batch(&self, buf: &mut Vec<u8>) -> Batch {
            let mut queue = self.queue.lock().unwrap();
            let count = queue.len().min(2);
            let mut batch = Batch::default();
            for n in queue.drain(..count) {
                buf.extend_from_slice(&n.to_be_bytes());
                batch.replies += 1;
                batch.last |= self.last == Some(n);
            }
            batch
        }
        fn sent(&self, batch: Batch) {
            self.sent.fetch_add(batch.replies, Ordering::Relaxed);
        }
        fn is_empty(&self) -> bool {
            self.queue.lock().unwrap().is_empty()
        }
    }

    fn outbox() -> (Arc<SlowSink>, Outbox<Arc<SlowSink>>) {
        let sink = Arc::new(SlowSink::default());
        (sink.clone(), Outbox::new(WireWriter::Plain(sink)))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_flushes_lose_and_reorder_nothing() {
        const THREADS: usize = 4;
        const EACH: usize = 5000;
        let (sink, outbox) = outbox();
        let source = Numbers::default();
        let done = async {
            while source.sent.load(Ordering::Relaxed) < THREADS * EACH {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    for _ in 0..EACH {
                        source.push();
                        outbox.flush(&source);
                    }
                });
            }
        });
        tokio::time::timeout(Duration::from_secs(20), async {
            tokio::select! {
                _ = outbox.run(&source, None) => panic!("ended"),
                _ = done => {},
            }
        })
        .await
        .expect("a message was left behind");
        let written = sink.written.lock().unwrap();
        let numbers = written.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap()));
        assert!(numbers.eq(0..(THREADS * EACH) as u32));
    }

    #[tokio::test]
    async fn ends_after_the_last_message_and_on_write_errors() {
        let (sink, outbox) = outbox();
        let source = Numbers { last: Some(2), ..Numbers::default() };
        for _ in 0..3 {
            source.push();
        }
        outbox.run(&source, None).await.unwrap();
        assert_eq!(sink.written.lock().unwrap().len(), 12);

        let (sink, outbox) = self::outbox();
        sink.fail.store(true, Ordering::Relaxed);
        let source = Numbers::default();
        source.push();
        // The failure happens outside the task, which still has to report it.
        outbox.flush(&source);
        assert!(outbox.run(&source, None).await.is_err());
    }

    #[test]
    fn a_closed_outbox_releases_the_socket() {
        let (sink, outbox) = outbox();
        outbox.close();
        assert_eq!(Arc::strong_count(&sink), 1);
        let source = Numbers::default();
        source.push();
        // `flush` must not spin on a queue that nobody will ever empty.
        assert_eq!(outbox.advance(&source), Progress::Ended);
    }
}
