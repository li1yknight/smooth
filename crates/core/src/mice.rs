//! The batteries of wireless mice, keyboards and headsets, as Logitech G HUB tells them.
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub percent: u8,
    pub charging: bool,
    /// What G HUB calls critical.
    pub critical: bool,
}

/// Below this a battery is shown in the colour of trouble.
pub const LOW: u8 = 15;

impl Device {
    pub fn low(&self) -> bool {
        !self.charging && (self.critical || self.percent <= LOW)
    }
}

/// What asks G HUB for `path`.
pub fn request(path: &str) -> String {
    serde_json::json!({ "msgId": "", "verb": "GET", "path": path }).to_string()
}
/// Whether a message of G HUB is the answer about `path`.
pub fn is_about(message: &str, path: &str) -> bool {
    serde_json::from_str::<Value>(message).ok().and_then(|v| Some(v.get("path")?.as_str()? == path)).unwrap_or(false)
}

/// The devices of `/devices/list` that have a battery: their ids and names.
pub fn with_battery(json: &str) -> Vec<(String, String)> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let Some(all) = v.pointer("/payload/deviceInfos").and_then(Value::as_array) else { return vec![] };
    all.iter()
        .filter(|d| d.pointer("/capabilities/hasBatteryStatus").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|d| Some((d.get("id")?.as_str()?.to_string(), d.get("displayName").and_then(Value::as_str).unwrap_or("").to_string())))
        .collect()
}

/// The answer to `/battery/<id>/state`.
pub fn battery(json: &str, name: &str) -> Option<Device> {
    let v: Value = serde_json::from_str(json).ok()?;
    if v.pointer("/result/code").and_then(Value::as_str).is_some_and(|c| c != "SUCCESS") {
        return None;
    }
    let p = v.get("payload")?;
    let percent = p.get("percentage")?.as_f64()?.clamp(0.0, 100.0).round() as u8;
    let flag = |k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(false);
    Some(Device { name: name.into(), percent, charging: flag("charging"), critical: flag("criticalLevel") })
}

/// HID++ 2.0, which Logitech receivers speak when G HUB is not there to ask.
pub mod hidpp {
    /// Long messages: report 0x11, then device, feature index, function and our id, then 16 bytes.
    pub const LONG: u8 = 0x11;
    pub const SIZE: usize = 20;
    /// Tells our answers from what the device says by itself, which comes with 0.
    const OURS: u8 = 0x0a;

    pub const ROOT: u8 = 0;
    pub const NAME: u16 = 0x0005;
    pub const BATTERY_STATUS: u16 = 0x1000;
    pub const BATTERY_VOLTAGE: u16 = 0x1001;
    pub const UNIFIED_BATTERY: u16 = 0x1004;

    pub fn request(device: u8, feature: u8, function: u8, params: &[u8]) -> [u8; SIZE] {
        let mut r = [0u8; SIZE];
        r[..4].copy_from_slice(&[LONG, device, feature, function << 4 | OURS]);
        let n = params.len().min(SIZE - 4);
        r[4..4 + n].copy_from_slice(&params[..n]);
        r
    }
    /// What came back for a request.
    pub enum Answer<'a> {
        Params(&'a [u8]),
        /// The receiver or the device said no: nothing is paired there, or it does not do that.
        Refused,
        /// About something else; keep listening.
        Other,
    }
    pub fn answer(report: &[u8], device: u8, feature: u8, function: u8) -> Answer<'_> {
        match report {
            // HID++ 1.0 error: 0x10, device, 0x8f, the request's feature and function, error.
            [0x10, d, 0x8f, f, ..] if *d == device && *f == feature => Answer::Refused,
            // HID++ 2.0 error: feature index 0xff.
            [LONG, d, 0xff, f, ..] if *d == device && *f == feature => Answer::Refused,
            [LONG, d, f, x, rest @ ..] if *d == device && *f == feature && *x == (function << 4 | OURS) && rest.len() >= 16 => Answer::Params(rest),
            _ => Answer::Other,
        }
    }
    /// Per cent of a lithium cell from millivolts, as Logitech's own curve has it.
    pub fn from_voltage(mv: u16) -> u8 {
        const CURVE: [(u16, u8); 13] = [(4186, 100), (4067, 90), (3989, 80), (3922, 70), (3859, 60), (3811, 50), (3778, 40), (3751, 30), (3717, 20), (3671, 10), (3646, 5), (3579, 2), (3500, 0)];
        if mv >= CURVE[0].0 {
            return 100;
        }
        for w in CURVE.windows(2) {
            let ((hv, hp), (lv, lp)) = (w[0], w[1]);
            if mv >= lv {
                return lp + ((mv - lv) as u32 * (hp - lp) as u32 / (hv - lv) as u32) as u8;
            }
        }
        0
    }
    /// Per cent and whether it charges, from the answer of a battery feature.
    pub fn battery(feature: u16, p: &[u8]) -> Option<(u8, bool)> {
        match feature {
            // get_status: state of charge, level, charging status (1, 2 charging; 3 full).
            UNIFIED_BATTERY => Some((p[0].min(100), matches!(p[2], 1..=3))),
            // get_level: per cent, next level, status (1 recharging, 2 almost full, 3 full).
            BATTERY_STATUS => Some((p[0].min(100), matches!(p[2], 1..=3))),
            // get_voltage: millivolts, then flags whose highest bit is charging.
            BATTERY_VOLTAGE => Some((from_voltage(u16::from_be_bytes([p[0], p[1]])), p[2] & 0x80 != 0)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speaks_hidpp() {
        use hidpp::*;
        let r = request(1, ROOT, 0, &[0x10, 0x04]);
        assert_eq!(&r[..6], &[0x11, 1, 0, 0x0a, 0x10, 0x04]);
        let mut back = [0u8; SIZE];
        back[..5].copy_from_slice(&[0x11, 1, 0, 0x0a, 7]);
        assert!(matches!(answer(&back, 1, ROOT, 0), Answer::Params(p) if p[0] == 7));
        assert!(matches!(answer(&back, 2, ROOT, 0), Answer::Other));
        assert!(matches!(answer(&[0x10, 1, 0x8f, 0, 0x0a, 9, 0], 1, ROOT, 0), Answer::Refused));
        assert_eq!([from_voltage(4200), from_voltage(3811), from_voltage(3794), from_voltage(3400)], [100, 50, 44, 0]);
        assert_eq!(battery(UNIFIED_BATTERY, &[37, 4, 0, 0]), Some((37, false)));
        assert_eq!(battery(BATTERY_VOLTAGE, &[0x0f, 0x00, 0x80]), Some((from_voltage(3840), true)));
    }
    #[test]
    fn reads_g_hub() {
        let list = r#"{"path":"/devices/list","result":{"code":"SUCCESS"},"payload":{"deviceInfos":[
            {"id":"dev00000000","displayName":"PRO X3 SUPERSTRIKE","capabilities":{"hasBatteryStatus":true}},
            {"id":"dev00000001","displayName":"Wired keyboard","capabilities":{}}]}}"#;
        assert_eq!(with_battery(list), [("dev00000000".to_string(), "PRO X3 SUPERSTRIKE".to_string())]);
        let state = r#"{"path":"/battery/dev00000000/state","result":{"code":"SUCCESS"},"payload":{"percentage":37,"charging":false,"criticalLevel":false}}"#;
        let d = battery(state, "PRO X3 SUPERSTRIKE").unwrap();
        assert_eq!((d.percent, d.charging, d.low()), (37, false, false));
        let low = Device { percent: 12, ..d.clone() };
        assert!(low.low() && !Device { charging: true, ..low }.low());
        assert_eq!(battery(r#"{"result":{"code":"NOT_FOUND"},"payload":{}}"#, "x"), None);
        assert!(with_battery("not json").is_empty());
        assert!(is_about(list, "/devices/list") && !is_about(state, "/devices/list"));
        assert!(request("/devices/list").contains(r#""verb":"GET""#));
    }
}
