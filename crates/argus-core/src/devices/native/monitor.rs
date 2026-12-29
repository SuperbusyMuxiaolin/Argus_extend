//! Optional worker. No thread, timer or notifications until explicitly started.
use super::WindowsDevices;
use crate::devices::{Device, Devices, Tracker};
use std::ffi::c_void;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{RecvTimeoutError, SyncSender, sync_channel},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Devices::{
    DeviceAndDriverInstallation::*, HumanInterfaceDevice::HidD_GetHidGuid,
};
use windows::core::GUID;

pub struct Monitor {
    view: Devices,
    wake: SyncSender<()>,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Monitor {
    pub fn start() -> std::io::Result<Self> {
        Self::with_activity(true)
    }
    pub fn with_activity(foreground: bool) -> std::io::Result<Self> {
        Self::with_changes(foreground, || {})
    }
    /// Notify after publication, never while holding the snapshot lock.
    pub fn with_changes(
        foreground: bool,
        changed: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let active = Arc::new(AtomicBool::new(foreground));
        let live = active.clone();
        let mut tracker = Tracker::new(WindowsDevices::default());
        let view = tracker.reader();
        let (wake, events) = sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let notify = wake.clone();
        let worker = thread::Builder::new()
            .name("peripherals".into())
            .spawn(move || {
                // HID and KSCATEGORY_AUDIO. Missing registrations fall back to the timer.
                let _hid = Watch::new(unsafe { HidD_GetHidGuid() }, notify.clone());
                let _audio = Watch::new(
                    GUID::from_u128(0x6994ad04_93ef_11d0_a3cc_00a0c9223196),
                    notify,
                );
                let _ = tracker.refresh(true);
                changed();
                let mut published = tracker.cache.snapshot();
                let bluetooth_interval = Duration::from_secs(2);
                let mut bluetooth_at = Instant::now() + bluetooth_interval;
                while !shutdown.load(Ordering::Acquire) {
                    let fast = live.load(Ordering::Acquire);
                    let wait = if fast {
                        tracker
                            .source
                            .receivers
                            .values()
                            .map(|rx| rx.active_delay())
                            .min()
                            .unwrap_or_else(|| {
                                bluetooth_at.saturating_duration_since(Instant::now())
                            })
                    } else {
                        Duration::from_secs(120)
                    };
                    match events.recv_timeout(wait) {
                        Ok(()) if !shutdown.load(Ordering::Acquire) => {
                            // Coalesce interface changes, but start hover reads immediately.
                            let resuming = !fast && live.load(Ordering::Acquire);
                            if !resuming {
                                thread::sleep(Duration::from_millis(250));
                                let _ = events.try_recv();
                            }
                            if shutdown.load(Ordering::Acquire) {
                                break;
                            }
                            for rx in tracker.source.receivers.values_mut() {
                                if resuming {
                                    rx.resume();
                                } else {
                                    rx.invalidate();
                                }
                            }
                            let _ = tracker.refresh(true);
                            bluetooth_at = Instant::now() + bluetooth_interval;
                        }
                        Err(RecvTimeoutError::Timeout) if fast => {
                            if live.load(Ordering::Acquire) {
                                let due = Instant::now() >= bluetooth_at;
                                if due {
                                    bluetooth_at = Instant::now() + bluetooth_interval;
                                }
                                tracker.poll_links(due);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            let _ = tracker.refresh(true);
                        }
                        _ => break,
                    }
                    let next = tracker.cache.snapshot();
                    if !Arc::ptr_eq(&published, &next) {
                        published = next;
                        changed();
                    }
                }
            })?;
        Ok(Self {
            view,
            wake,
            stop,
            active,
            worker: Some(worker),
        })
    }
    pub fn reader(&self) -> Devices {
        self.view.clone()
    }
    /// A desktop tick needs a reference only when a new sample is available.
    pub fn changed_since(&self, current: &Arc<[Device]>) -> Option<Arc<[Device]>> {
        let next = self.view.0.read().unwrap_or_else(|e| e.into_inner());
        (!Arc::ptr_eq(&next, current)).then(|| next.clone())
    }
    pub fn refresh(&self) {
        let _ = self.wake.try_send(());
    }
    /// Wake on entry, but do not send a second HID request when leaving.
    pub fn set_active(&self, active: bool) {
        if self.active.load(Ordering::Relaxed) != active
            && !self.active.swap(active, Ordering::AcqRel)
            && active
        {
            self.refresh();
        }
    }
    /// Also wait for outstanding I/O, e.g. in tests. Drop alone never blocks the UI.
    pub fn shutdown(mut self) -> thread::Result<()> {
        self.request_stop();
        self.worker.take().unwrap().join()
    }
    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.refresh();
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        self.request_stop()
    }
}

struct Watch(HCMNOTIFICATION, Option<Box<SyncSender<()>>>);
impl Watch {
    fn new(class: GUID, sender: SyncSender<()>) -> Option<Self> {
        let context = Box::new(sender);
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        filter.u.DeviceInterface.ClassGuid = class;
        let mut handle = HCMNOTIFICATION::default();
        let result = unsafe {
            CM_Register_Notification(
                &filter,
                Some(std::ptr::from_ref(&*context).cast()),
                Some(changed),
                &mut handle,
            )
        };
        (result == CR_SUCCESS).then(|| Self(handle, Some(context)))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Unregister waits for callbacks. If it fails their context must remain valid.
        if unsafe { CM_Unregister_Notification(self.0) } != CR_SUCCESS
            && let Some(context) = self.1.take()
        {
            Box::leak(context);
        }
    }
}

unsafe extern "system" fn changed(
    _: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if matches!(
        action,
        CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL | CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
    ) && let Some(sender) = unsafe { context.cast::<SyncSender<()>>().as_ref() }
    {
        let _ = sender.try_send(());
    }
    0
}
