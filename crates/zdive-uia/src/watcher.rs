use crate::engine::UiaEngine;
use crate::types::UiSnapshot;
use anyhow::Result;
use zdive_core::{SteerEvent, SteeringHub};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, EVENT_OBJECT_FOCUS,
    EVENT_SYSTEM_FOREGROUND, MSG, PM_REMOVE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

/// Cloneable subscribe-before-dispatch UIA screen-revision signal.
/// Callers subscribe before dispatching an action, inspect once after dispatch, and wake on
/// the exact revision bump when Windows reports a relevant foreground/focus/DOM transition.
#[derive(Clone)]
pub struct UiaChangeSignal {
    revision: Arc<AtomicU64>,
    tx: watch::Sender<u64>,
}

impl Default for UiaChangeSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl UiaChangeSignal {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(0u64);
        Self {
            revision: Arc::new(AtomicU64::new(0)),
            tx,
        }
    }

    pub fn current(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }

    pub fn notify_change(&self) -> u64 {
        let next = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(next);
        next
    }
}

#[derive(Debug, Clone)]
enum RawWinSignal {
    ForegroundChanged,
    FocusChanged,
}

static HOOK_TX: OnceLock<parking_lot::Mutex<Option<mpsc::Sender<RawWinSignal>>>> = OnceLock::new();
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

fn hook_tx_slot() -> &'static parking_lot::Mutex<Option<mpsc::Sender<RawWinSignal>>> {
    HOOK_TX.get_or_init(|| parking_lot::Mutex::new(None))
}

/// Asynchronous out-of-context WinEvent callback (`WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS`).
/// Never blocks other Windows processes, never injects DLLs, never hooks our own GUI process,
/// and never makes synchronous COM/UIA calls inside the callback!
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _event_time: u32,
) {
    if !HOOK_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let sig = if event == EVENT_SYSTEM_FOREGROUND {
        RawWinSignal::ForegroundChanged
    } else if event == EVENT_OBJECT_FOCUS {
        RawWinSignal::FocusChanged
    } else {
        return;
    };
    if let Some(guard) = hook_tx_slot().try_lock() {
        if let Some(ref tx) = *guard {
            let _ = tx.send(sig);
        }
    }
}

/// Safe, zero-hang real-time Windows DOM-change watcher.
///
/// Uses `SetWinEventHook(WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)` ONLY while an agent
/// task is actively running (hooks are unhooked when idle for 0% CPU and zero shell interference).
pub struct UiaEventWatcher {
    active_task: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    signal: UiaChangeSignal,
}

impl UiaEventWatcher {
    pub fn start(
        uia: UiaEngine,
        hub: SteeringHub,
        debounce_ms: u64,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self> {
        let active_task = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let signal = UiaChangeSignal::new();

        let (sig_tx, sig_rx) = mpsc::channel::<RawWinSignal>();
        *hook_tx_slot().lock() = Some(sig_tx);

        // Thread 1: Lightweight WinEvent hook thread. Installs out-of-context hooks ONLY when
        // `active_task` is true, pumps its own message queue, and immediately unhooks on idle!
        let active_hook = Arc::clone(&active_task);
        let shutdown_hook = Arc::clone(&shutdown);
        std::thread::Builder::new()
            .name("zdive-winevent-watcher".into())
            .spawn(move || unsafe {
                let mut hooks: Vec<HWINEVENTHOOK> = Vec::new();
                let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;

                while !shutdown_hook.load(Ordering::Relaxed) {
                    let want_active = active_hook.load(Ordering::Relaxed);
                    HOOK_ACTIVE.store(want_active, Ordering::Relaxed);

                    if want_active && hooks.is_empty() {
                        // Watch real window/focus transitions only — never hook EVENT_OBJECT_VALUECHANGE
                        // (countdown timers & our own typing fire it 10x/s and saturate Chromium's UIA thread!).
                        for &(min_ev, max_ev) in &[
                            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                            (EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS),
                        ] {
                            let h = SetWinEventHook(
                                min_ev,
                                max_ev,
                                None,
                                Some(win_event_proc),
                                0,
                                0,
                                flags,
                            );
                            if !h.is_invalid() {
                                hooks.push(h);
                            }
                        }
                    } else if !want_active && !hooks.is_empty() {
                        for h in hooks.drain(..) {
                            let _ = UnhookWinEvent(h);
                        }
                    }

                    if !hooks.is_empty() {
                        let mut msg = MSG::default();
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    } else {
                        // Completely idle: zero hooks registered, minimal sleep
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }

                HOOK_ACTIVE.store(false, Ordering::Relaxed);
                for h in hooks.drain(..) {
                    let _ = UnhookWinEvent(h);
                }
            })?;

        // Thread 2: Smart debouncer + structural UIA diff emitter (runs ONLY during active tasks)
        let active_deb = Arc::clone(&active_task);
        let shutdown_deb = Arc::clone(&shutdown);
        let signal_deb = signal.clone();
        std::thread::Builder::new()
            .name("zdive-uia-debouncer".into())
            .spawn(move || {
                let mut last_snap: Option<UiSnapshot> = None;
                let debounce = Duration::from_millis(debounce_ms.clamp(80, 350));

                while !shutdown_deb.load(Ordering::Relaxed) {
                    let _first = match sig_rx.recv_timeout(Duration::from_millis(150)) {
                        Ok(s) => s,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };

                    // Notify subscribe-before-dispatch waiters immediately on real WinEvent!
                    signal_deb.notify_change();

                    if !active_deb.load(Ordering::Relaxed) {
                        while sig_rx.try_recv().is_ok() {}
                        last_snap = None;
                        continue;
                    }

                    // Coalesce burst of WinEvents over debounce window
                    let deadline = Instant::now() + debounce;
                    while Instant::now() < deadline {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if sig_rx.recv_timeout(rem).is_err() {
                            break;
                        }
                    }

                    if !active_deb.load(Ordering::Relaxed) {
                        continue;
                    }

                    // Take a bounded foreground UIA snapshot and emit only meaningful structural diffs
                    // (ignore our own `zdive.exe` Companion UI updates so we never self-steer!)
                    if let Ok(curr) = runtime.block_on(uia.capture_foreground(55, true)) {
                        if curr.window.process_name.eq_ignore_ascii_case("zdive.exe") {
                            continue;
                        }
                        let diff = last_snap.as_ref().and_then(|prev| curr.diff_from(prev));
                        last_snap = Some(curr);
                        if let Some(d) = diff {
                            signal_deb.notify_change();
                            hub.send(SteerEvent::dom_change(d));
                        }
                    }
                }
            })?;

        Ok(Self {
            active_task,
            shutdown,
            signal,
        })
    }

    /// Enable or disable live DOM-change steering hooks (unhooks completely when idle!).
    pub fn set_task_active(&self, active: bool) {
        self.active_task.store(active, Ordering::SeqCst);
    }

    pub fn active_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.active_task)
    }

    pub fn change_signal(&self) -> UiaChangeSignal {
        self.signal.clone()
    }
}

impl Drop for UiaEventWatcher {
    fn drop(&mut self) {
        self.active_task.store(false, Ordering::SeqCst);
        self.shutdown.store(true, Ordering::SeqCst);
        HOOK_ACTIVE.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn subscribe_before_dispatch_wakes_immediately_on_change() {
        let signal = UiaChangeSignal::new();
        let mut rx = signal.subscribe();
        assert_eq!(signal.current(), 0);
        let bumped = signal.notify_change();
        assert_eq!(bumped, 1);
        rx.changed().await.unwrap();
        assert_eq!(*rx.borrow(), 1);
    }
}
