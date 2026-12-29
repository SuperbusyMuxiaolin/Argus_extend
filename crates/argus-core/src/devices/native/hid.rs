//! Restrict all I/O to the validated receiver and report descriptor.
use super::{Battery, receiver};
use std::time::Instant;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::*;
use windows::core::PCWSTR;

struct File(HANDLE);
impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn supports(file: HANDLE) -> bool {
    let mut data = PHIDP_PREPARSED_DATA::default();
    let mut caps = HIDP_CAPS::default();
    // SAFETY: the file stays open and the preparsed data is freed after both calls.
    unsafe {
        if HidD_GetPreparsedData(file, &mut data) == 0 {
            return false;
        }
        // This receiver declares the vendor report as buttons, not values.
        let mut buttons = [HIDP_BUTTON_CAPS::default(); 16];
        let mut n = buttons.len() as u16;
        let ok = HidP_GetCaps(data, &mut caps) == HIDP_STATUS_SUCCESS
            && (
                caps.UsagePage,
                caps.Usage,
                caps.InputReportByteLength,
                caps.OutputReportByteLength,
            ) == (0xff02, 2, 17, 17)
            && HidP_GetButtonCaps(HidP_Output, buttons.as_mut_ptr(), &mut n, data)
                == HIDP_STATUS_SUCCESS
            && buttons[..n as usize].iter().any(|v| v.ReportID == 8);
        HidD_FreePreparsedData(data);
        ok
    }
}

fn transfer(file: HANDLE, buf: &mut [u8; 17], send: bool, timeout_ms: u32) -> bool {
    let mut op = OVERLAPPED::default();
    let mut done = 0;
    // SAFETY: one outstanding request per private handle. Drain even cancelled
    // requests before the stack buffer or OVERLAPPED can go out of scope.
    unsafe {
        let result = if send {
            WriteFile(file, Some(buf), Some(&mut done), Some(&mut op))
        } else {
            ReadFile(file, Some(buf), Some(&mut done), Some(&mut op))
        };
        if let Err(error) = result {
            if error.code() != ERROR_IO_PENDING.to_hresult() {
                return false;
            }
            if GetOverlappedResultEx(file, &op, &mut done, timeout_ms, false).is_err() {
                let _ = CancelIoEx(file, Some(&op));
                let _ = GetOverlappedResult(file, &op, &mut done, true);
                return false;
            }
        }
    }
    done == 17
}

pub(super) fn query(instance: &[u16], read_ms: u32) -> Option<Battery> {
    if instance.last() != Some(&0)
        || !String::from_utf16_lossy(instance)
            .to_ascii_uppercase()
            .starts_with(r"HID\VID_373B&PID_10C9&")
    {
        return None;
    }
    let mut paths = [0u16; 2048];
    // SAFETY: instance and each interface path are NUL terminated.
    unsafe {
        if CM_Get_Device_Interface_ListW(
            &HidD_GetHidGuid(),
            PCWSTR(instance.as_ptr()),
            &mut paths,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) != CR_SUCCESS
        {
            return None;
        }
        for path in paths
            .split_inclusive(|v| *v == 0)
            .take_while(|s| s.len() > 1)
        {
            if path.last() != Some(&0) {
                continue;
            }
            let Ok(raw) = CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            ) else {
                continue;
            };
            let file = File(raw);
            if !supports(file.0) {
                continue;
            }
            let mut data = receiver::QUERY;
            // Share a deadline across write and reads. Unrelated reports must
            // not restart the timeout and delay a disconnect by several reads.
            let started = Instant::now();
            if !transfer(file.0, &mut data, true, read_ms.min(400)) {
                return None;
            }
            for _ in 0..4 {
                let left = read_ms.saturating_sub(started.elapsed().as_millis() as u32);
                if left == 0 || !transfer(file.0, &mut data, false, left) {
                    return None;
                }
                if data.starts_with(&[8, 4]) {
                    return receiver::parse(&data, Instant::now());
                }
            }
        }
    }
    None
}
