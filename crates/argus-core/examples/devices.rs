//! cargo run -p argus-core --example devices -- [--names] [--bench] [--monitor]
//! Opt in to names locally; do not attach names to public diagnostics.
#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use argus_core::devices::{Tracker, WindowsDevices};
    use std::time::Instant;
    let names = std::env::args().any(|a| a == "--names");
    let bench = std::env::args().any(|a| a == "--bench");
    if std::env::args().any(|a| a == "--monitor") {
        return monitor();
    }
    let mut tracker = Tracker::new(WindowsDevices::default());
    let view = tracker.reader();
    let start = Instant::now();
    tracker.refresh(false)?;
    println!("first scan {:?}", start.elapsed());
    let snapshot = view.snapshot();
    for row in snapshot.iter() {
        let name = if names { row.name.as_str() } else { "" };
        println!(
            "{:?} {:?} {:?} {} {:?} {:?}",
            row.transport,
            row.kind,
            row.connection,
            name,
            row.battery.map(|b| b.percent),
            row.battery.and_then(|b| b.charging)
        );
    }
    if bench {
        let start = Instant::now();
        for _ in 0..100_000 {
            std::hint::black_box(view.snapshot());
        }
        println!("cached read mean {:?}", start.elapsed() / 100_000);
        let start = Instant::now();
        for _ in 0..10 {
            tracker.refresh(true)?;
        }
        println!("rescan mean (receiver cached) {:?}", start.elapsed() / 10);
    }
    Ok(())
}
#[cfg(windows)]
fn monitor() -> std::io::Result<()> {
    use argus_core::devices::Monitor;
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };
    use windows::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };
    fn memory() -> std::io::Result<usize> {
        let mut m = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::from_mut(&mut m).cast(), m.cb)
                .ok()?;
        }
        Ok(m.PrivateUsage)
    }
    let before = memory()?;
    let start = Instant::now();
    let worker = Monitor::with_activity(!std::env::args().any(|a| a == "--background"))?;
    let reader = worker.reader();
    let mut last = reader.snapshot();
    let seconds = std::env::args()
        .find_map(|arg| arg.strip_prefix("--seconds=")?.parse::<u32>().ok())
        .unwrap_or(131);
    let ticks = if std::env::args().any(|a| a == "--trace-links") {
        40
    } else {
        1
    };
    for step in 0..seconds.saturating_mul(ticks) {
        thread::sleep(Duration::from_millis(1000 / u64::from(ticks)));
        let next = reader.snapshot();
        if step == 0 || !Arc::ptr_eq(&last, &next) {
            println!(
                "elapsed {:?}, {} rows, private delta {} KiB",
                start.elapsed(),
                next.len(),
                (memory()? as i64 - before as i64) / 1024
            );
            for row in next.iter() {
                if let Some(b) = row.battery {
                    println!(
                        "{:?} {:?} {}% age {:?}",
                        row.transport,
                        row.kind,
                        b.percent,
                        b.measured.elapsed()
                    );
                } else {
                    println!("{:?} {:?} {:?}", row.transport, row.kind, row.connection);
                }
            }
        }
        last = next;
        if step + 1 == ticks && !std::env::args().any(|a| a == "--passive") {
            worker.refresh();
        }
    }
    worker
        .shutdown()
        .map_err(|_| std::io::Error::other("worker failed"))
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}
