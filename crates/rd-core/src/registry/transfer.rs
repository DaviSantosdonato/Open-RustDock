//! Várias camadas ao mesmo tempo, com uma contagem só de bytes.

use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use crate::error::Result;

const AT_ONCE: usize = 3;

#[derive(Clone, Default)]
pub struct Meter {
    bytes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Meter {
    pub fn add(&self, n: u64) {
        self.bytes.fetch_add(n, Relaxed);
    }
    pub fn undo(&self, n: u64) {
        self.bytes.fetch_sub(n, Relaxed);
    }
    /// Outra camada falhou: não adianta continuar.
    pub fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

/// Conta o que é lido, para acompanhar um envio.
pub struct Metered<R> {
    pub inner: R,
    pub meter: Meter,
    pub sent: Arc<AtomicU64>,
}

impl<R: Read> Read for Metered<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.meter.stopped() {
            return Err(io::Error::other("cancelado"));
        }
        let n = self.inner.read(buf)?;
        self.meter.add(n as u64);
        self.sent.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// Faz `work` com cada item, alguns por vez, e conta o andamento a `report`
/// aqui, na linha de execução de quem chamou. Para no primeiro erro.
pub fn in_parallel<T: Sync>(items: &[T], work: impl Fn(&T, &Meter) -> Result<()> + Sync, report: &mut dyn FnMut(u64)) -> Result<()> {
    let (meter, next) = (Meter::default(), AtomicUsize::new(0));
    let (tx, rx) = channel();
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(items.len()) {
            let (tx, meter, next, work) = (tx.clone(), &meter, &next, &work);
            scope.spawn(move || {
                while let Some(item) = items.get(next.fetch_add(1, Relaxed)).filter(|_| !meter.stopped()) {
                    let done = work(item, meter);
                    let failed = done.is_err();
                    let _ = tx.send(done);
                    if failed {
                        meter.stop.store(true, Relaxed);
                    }
                }
            });
        }
        drop(tx);
        let mut result = Ok(());
        let mut shown = None;
        loop {
            let event = rx.recv_timeout(Duration::from_millis(100));
            let bytes = meter.bytes.load(Relaxed);
            if shown != Some(bytes) {
                shown = Some(bytes);
                report(bytes);
            }
            match event {
                // O primeiro erro é a causa; os outros vêm do cancelamento.
                Ok(done) => result = result.and(done),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return result,
            }
        }
    })
}
