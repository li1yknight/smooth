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

#[cfg(test)]
mod tests {
    use super::*;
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
