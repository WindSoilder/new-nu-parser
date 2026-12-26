//! Opt-in Ctrl-C ownership for executable hosts using plugins.
//!
//! Library constructors never install process-global handlers. A CLI or terminal
//! host keeps a guard alive while it owns the engine; plugins receive the shared
//! engine interrupt and the upstream plugin signal callbacks.

use nu_protocol::{
    Handlers, ShellError, SignalAction, Signals, engine::EngineState,
    shell_error::generic::GenericError,
};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Clone)]
struct Target {
    id: u64,
    signals: Signals,
    handlers: Handlers,
}

impl Target {
    fn interrupt(&self) {
        if let Some(flag) = self.signals.interrupt_flag() {
            flag.store(true, Ordering::Relaxed);
        }
        self.handlers.run(SignalAction::Interrupt);
    }
}

static TARGET: Mutex<Option<Target>> = Mutex::new(None);
static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Keeps the process Ctrl-C dispatcher attached to one engine.
pub struct SignalGuard {
    target: Target,
}

impl SignalGuard {
    /// Publish an interrupt to the engine and its plugin callbacks. This is also
    /// useful for hosts with their own terminal or shutdown signal source.
    pub fn interrupt(&self) {
        self.target.interrupt();
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        if let Ok(mut target) = TARGET.lock()
            && target
                .as_ref()
                .is_some_and(|target| target.id == self.target.id)
        {
            *target = None;
        }
    }
}

/// Attach one executable host to Ctrl-C. Call before loading plugins when
/// possible. Already registered plugins are connected as well.
///
/// Only one host can own the process Ctrl-C handler at a time. Existing library
/// applications that own their own OS signal handler should instead provide
/// engine `Signals` and `Handlers` directly.
pub fn install_ctrlc(engine: &mut EngineState) -> Result<SignalGuard, ShellError> {
    let mut target = TARGET
        .lock()
        .map_err(|_| error("Ctrl-C dispatcher was poisoned"))?;
    if target.is_some() {
        return Err(error("Another host already owns the Ctrl-C dispatcher"));
    }
    INSTALLED
        .get_or_init(|| {
            ctrlc::set_handler(|| {
                let target = TARGET.lock().ok().and_then(|target| target.clone());
                if let Some(target) = target {
                    target.interrupt();
                }
            })
            .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|message| error(message))?;
    let signals = Signals::new(Arc::new(AtomicBool::new(false)));
    let handlers = Handlers::new();
    for plugin in engine.plugins() {
        plugin.clone().configure_signal_handler(&handlers)?;
    }
    engine.set_signals(signals.clone());
    engine.signal_handlers = Some(handlers.clone());
    let current = Target {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        signals,
        handlers,
    };
    *target = Some(current.clone());
    Ok(SignalGuard { target: current })
}

fn error(message: &str) -> ShellError {
    GenericError::new_internal("Could not install Ctrl-C support", message.to_owned()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_is_forwarded_and_the_next_host_can_attach_after_drop() {
        let mut engine = EngineState::new();
        let guard = install_ctrlc(&mut engine).unwrap();
        let notified = Arc::new(AtomicBool::new(false));
        let flag = notified.clone();
        let _handler = engine
            .signal_handlers
            .as_ref()
            .unwrap()
            .register(Box::new(move |_| {
                flag.store(true, Ordering::Relaxed);
            }))
            .unwrap();
        guard.interrupt();
        assert!(engine.signals().interrupted());
        assert!(notified.load(Ordering::Relaxed));
        engine.reset_signals();
        assert!(!engine.signals().interrupted());
        assert!(install_ctrlc(&mut EngineState::new()).is_err());
        drop(guard);
        let next = install_ctrlc(&mut EngineState::new()).unwrap();
        drop(next);
    }
}
