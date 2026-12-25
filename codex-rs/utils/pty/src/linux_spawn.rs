//! Linux sends PDEATHSIG when the *thread* that created the child exits.
//! Tokio can replace a worker during block_in_place and retire the original
//! while the server is still running. Keep spawning threads for the life
//! of the process. Only creation runs here, never the handshake or child wait.

use std::io;
use std::panic;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::mpsc;

type Launch = Box<dyn FnOnce() + Send>;
static LAUNCHER: Mutex<Option<mpsc::Sender<Launch>>> = Mutex::new(None);

pub(crate) fn spawn<T: Send + 'static>(
    launch: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    // Register stdio and SIGCHLD with the caller's reactor.
    let runtime = tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
    let multi_thread = runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread;
    let (reply, result) = mpsc::channel();
    let sender = launcher()?;
    // Keep borrowed descriptors alive until spawn returns, without occupying
    // a scheduler worker while waiting behind another launch.
    let submit = move || {
        sender
            .send(Box::new(move || {
                // An unwinding launch must not kill every previously launched child.
                let outcome = panic::catch_unwind(panic::AssertUnwindSafe(|| {
                    let _guard = runtime.enter();
                    launch()
                }));
                let _ = reply.send(outcome);
            }))
            .map_err(|_| io::Error::other("child launcher stopped"))?;

        result.recv().map_err(io::Error::other)
    };
    let outcome = if multi_thread {
        tokio::task::block_in_place(submit)
    } else {
        submit()
    };
    match outcome? {
        Ok(child) => child,
        Err(payload) => panic::resume_unwind(payload),
    }
}

fn launcher() -> io::Result<mpsc::Sender<Launch>> {
    let mut launcher = LAUNCHER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sender) = launcher.as_ref() {
        return Ok(sender.clone());
    }
    let (sender, receiver) = mpsc::channel::<Launch>();
    let receiver = Arc::new(Mutex::new(receiver));
    // A slow exec (e.g. on a network mount) must not stop all launches.
    for _ in 0..2 {
        let receiver = Arc::clone(&receiver);
        std::thread::Builder::new()
            .name("codex-spawn".into())
            .spawn(move || {
                loop {
                    let request = receiver
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .recv();
                    let Ok(launch) = request else { return };
                    launch();
                }
            })?;
    }
    *launcher = Some(sender.clone());
    Ok(sender)
}
