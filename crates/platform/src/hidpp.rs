//! Batteries asked of Logitech receivers directly, in HID++, for when G HUB is not running. The
//! receiver has an interface of its own for it; every paired device sits behind it at 1–6.
use smooth_core::mice::hidpp::{self, Answer};
use smooth_core::mice::Device;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::*;

const LOGITECH: u16 = 0x046d;

pub fn devices() -> Vec<Device> {
    receivers().into_iter().flat_map(|h| (1..=6).filter_map(|d| device(&h, d)).collect::<Vec<_>>()).collect()
}

struct Hid(HANDLE);
impl Drop for Hid {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The interfaces of Logitech devices that take long HID++ reports.
fn receivers() -> Vec<Hid> {
    let guid = unsafe { HidD_GetHidGuid() };
    let mut len = 0u32;
    if unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &guid, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) } != CR_SUCCESS || len == 0 {
        return vec![];
    }
    let mut list = vec![0u16; len as usize];
    if unsafe { CM_Get_Device_Interface_ListW(&guid, PCWSTR::null(), &mut list, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) } != CR_SUCCESS {
        return vec![];
    }
    list.split(|c| *c == 0).filter(|p| !p.is_empty()).filter(|p| String::from_utf16_lossy(p).to_lowercase().contains("vid_046d")).filter_map(open).collect()
}

fn open(path: &[u16]) -> Option<Hid> {
    let mut z = path.to_vec();
    z.push(0);
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let h = unsafe { CreateFileW(PCWSTR(z.as_ptr()), (GENERIC_READ | GENERIC_WRITE).0, share, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None) }.ok()?;
    let h = Hid(h);
    let mut a = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
    if !unsafe { HidD_GetAttributes(h.0, &mut a) } || a.VendorID != LOGITECH {
        return None;
    }
    let mut pp = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(h.0, &mut pp) } {
        return None;
    }
    let mut caps = HIDP_CAPS::default();
    let ok = unsafe { HidP_GetCaps(pp, &mut caps) } == HIDP_STATUS_SUCCESS;
    unsafe {
        let _ = HidD_FreePreparsedData(pp);
    }
    // A vendor page with long reports: 0xff00 on Unifying and Bolt receivers, 0xff43 on Lightspeed ones.
    (ok && caps.UsagePage >= 0xff00 && caps.OutputReportByteLength as usize == hidpp::SIZE).then_some(h)
}

/// One read or write with a time limit; the handle is overlapped so that nothing can hang.
fn io(h: &Hid, buf: &mut [u8], write: bool, wait: Duration) -> Option<usize> {
    unsafe {
        let event = CreateEventW(None, true, false, None).ok()?;
        let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
        let started = if write { WriteFile(h.0, Some(buf), None, Some(&mut ov)) } else { ReadFile(h.0, Some(buf), None, Some(&mut ov)) };
        let pending = started.is_ok() || GetLastError() == ERROR_IO_PENDING;
        let mut n = 0u32;
        let done = pending && GetOverlappedResultEx(h.0, &ov, &mut n, wait.as_millis() as u32, false).is_ok();
        if pending && !done {
            let _ = CancelIoEx(h.0, Some(&ov));
            let _ = GetOverlappedResult(h.0, &ov, &mut n, true);
        }
        let _ = CloseHandle(event);
        done.then_some(n as usize)
    }
}

/// Ask and wait for the answer, passing over what the device says by itself meanwhile.
fn call(h: &Hid, device: u8, feature: u8, function: u8, params: &[u8]) -> Option<[u8; 16]> {
    call_within(h, device, feature, function, params, Duration::from_millis(600))
}
fn call_within(h: &Hid, device: u8, feature: u8, function: u8, params: &[u8], wait: Duration) -> Option<[u8; 16]> {
    let mut req = hidpp::request(device, feature, function, params);
    io(h, &mut req, true, Duration::from_millis(300))?;
    let end = Instant::now() + wait;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let mut r = [0u8; hidpp::SIZE];
        let n = io(h, &mut r, false, left)?;
        match hidpp::answer(&r[..n], device, feature, function) {
            Answer::Params(p) => return p[..16].try_into().ok(),
            Answer::Refused => return None,
            Answer::Other => {}
        }
    }
    None
}

/// Where a feature is on the device; 0 means it has none.
fn feature(h: &Hid, device: u8, id: u16) -> Option<u8> {
    let p = call(h, device, hidpp::ROOT, 0, &id.to_be_bytes())?;
    (p[0] != 0).then_some(p[0])
}

fn device(h: &Hid, d: u8) -> Option<Device> {
    // A ping first: an empty place says so on the other interface, so it is only heard as silence.
    call_within(h, d, hidpp::ROOT, 1, &[0, 0, 0x5a], Duration::from_millis(200))?;
    let (id, at) = [hidpp::UNIFIED_BATTERY, hidpp::BATTERY_STATUS, hidpp::BATTERY_VOLTAGE].into_iter().find_map(|id| Some((id, feature(h, d, id)?)))?;
    // get_status of the unified battery is function 1; the others answer on 0.
    let p = call(h, d, at, if id == hidpp::UNIFIED_BATTERY { 1 } else { 0 }, &[])?;
    let (percent, charging) = hidpp::battery(id, &p)?;
    Some(Device { name: name(h, d).unwrap_or_else(|| "Logitech".into()), percent, charging, critical: false })
}

/// Its name, 16 letters at a time.
fn name(h: &Hid, d: u8) -> Option<String> {
    let at = feature(h, d, hidpp::NAME)?;
    let len = call(h, d, at, 0, &[])?[0] as usize;
    let mut bytes = vec![];
    while bytes.len() < len.min(64) {
        let p = call(h, d, at, 1, &[bytes.len() as u8])?;
        bytes.extend_from_slice(&p[..(len - bytes.len()).min(16)]);
    }
    let s = String::from_utf8_lossy(&bytes).trim_end_matches('\0').trim().to_string();
    (!s.is_empty()).then_some(s)
}
