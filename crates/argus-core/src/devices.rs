//! On-demand peripheral snapshots. Keep the source on a background worker,
//! separate from Collector; readers never do device I/O.
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::{WindowsDevices, monitor::Monitor};
#[cfg(any(windows, test))]
mod receiver;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum Kind {
    Mouse,
    Keyboard,
    Headset,
    Speaker,
    Gamepad,
    Audio,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum Transport {
    Bluetooth,
    Usb,
    Receiver,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum Connection {
    Connected,
    Disconnected,
    Unresponsive,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: Option<bool>,
    pub millivolts: Option<u16>,
    pub measured: Instant,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Device {
    /// Opaque, local identity. Never log or display.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub transport: Transport,
    pub connection: Connection,
    pub battery: Option<Battery>,
}

pub trait DeviceSource {
    /// Enumerate on the calling worker. An empty result replaces the previous list.
    fn scan(&mut self) -> std::io::Result<Vec<Device>>;
}

#[derive(Clone, Default)]
pub struct Devices(Arc<RwLock<Arc<[Device]>>>);
impl Devices {
    pub fn snapshot(&self) -> Arc<[Device]> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct Tracker<S> {
    source: S,
    cache: Devices,
    last: Option<Instant>,
}

impl<S: DeviceSource> Tracker<S> {
    pub fn new(source: S) -> Self {
        Self {
            source,
            cache: Devices::default(),
            last: None,
        }
    }
    pub fn reader(&self) -> Devices {
        self.cache.clone()
    }
    /// Pass true after plug/unplug or resume. The receiver has its own rate limit.
    pub fn refresh(&mut self, changed: bool) -> std::io::Result<bool> {
        if !changed
            && self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return Ok(false);
        }
        let result = self.source.scan();
        self.last = Some(Instant::now());
        let mut rows = match result {
            Ok(rows) => rows,
            Err(error) => {
                *self.cache.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::default();
                return Err(error);
            }
        };
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        rows.dedup_by(|a, b| a.id == b.id);
        for row in &mut rows {
            if row.connection != Connection::Connected
                || row.battery.is_some_and(|b| b.percent > 100)
            {
                row.battery = None;
            }
        }
        let next: Arc<[Device]> = rows.into();
        *self.cache.0.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fake(Vec<Device>);
    impl DeviceSource for Fake {
        fn scan(&mut self) -> std::io::Result<Vec<Device>> {
            Ok(std::mem::take(&mut self.0))
        }
    }
    #[test]
    fn a_slow_or_failed_source_does_not_block_readers_or_leave_stale_data() {
        use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
        struct Blocking {
            started: SyncSender<()>,
            resume: Receiver<()>,
        }
        impl DeviceSource for Blocking {
            fn scan(&mut self) -> std::io::Result<Vec<Device>> {
                self.started.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(std::io::Error::other("enumeration failed"))
            }
        }
        let (started, ready) = sync_channel(1);
        let (finish, resume) = sync_channel(1);
        let mut tracker = Tracker::new(Blocking { started, resume });
        let reader = tracker.reader();
        *reader.0.write().unwrap() = Arc::from([Device {
            id: "demo".into(),
            name: "Demo".into(),
            kind: Kind::Keyboard,
            transport: Transport::Usb,
            connection: Connection::Connected,
            battery: None,
        }]);
        let thread = std::thread::spawn(move || tracker.refresh(true));
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reader.snapshot().len(), 1);
        finish.send(()).unwrap();
        assert!(thread.join().unwrap().is_err());
        assert!(reader.snapshot().is_empty());
    }
    #[test]
    fn paired_is_not_connected_and_unplug_evicts() {
        let row = Device {
            id: "a".into(),
            name: "Demo".into(),
            kind: Kind::Headset,
            transport: Transport::Bluetooth,
            connection: Connection::Disconnected,
            battery: Some(Battery {
                percent: 80,
                charging: None,
                millivolts: None,
                measured: Instant::now(),
            }),
        };
        let mut other = row.clone();
        other.id = "b".into();
        other.connection = Connection::Connected;
        let mut t = Tracker::new(Fake(vec![row.clone(), row, other]));
        let view = t.reader();
        assert!(t.refresh(false).unwrap());
        let first = view.snapshot();
        assert_eq!(first.len(), 2);
        assert!(first[0].battery.is_none());
        assert_eq!(first[1].battery.unwrap().percent, 80);
        assert!(!t.refresh(false).unwrap());
        assert!(Arc::ptr_eq(&first, &view.snapshot()));
        assert!(t.refresh(true).unwrap());
        assert!(view.snapshot().is_empty());
    }
}
