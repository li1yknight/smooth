//! What Discord says on its local RPC pipe about voice: the channel one is in, muted, deafened.
//! Discord lets an application of one's own read and change that once one has allowed it, so the
//! user registers one and puts its id and secret in `discord.json`.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

pub const SCOPES: [&str; 3] = ["rpc", "rpc.voice.read", "rpc.voice.write"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Voice {
    pub channel: String,
    pub mute: bool,
    pub deaf: bool,
}

/// The application the user registered for this.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub id: String,
    pub secret: String,
}
fn one(v: &Value) -> Option<App> {
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    Some(App { id: text("client_id")?, secret: text("client_secret")? })
}
/// Discord lets only the owner of an application allow it, so each account may need its own:
/// `{"client_id", "client_secret"}`, or `{"apps": [{…}, {…}]}`, or both.
pub fn apps(json: &str) -> Vec<App> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let mut all: Vec<App> = one(&v).into_iter().collect();
    all.extend(v.get("apps").and_then(Value::as_array).into_iter().flatten().filter_map(one));
    // The same application twice is tried once, where it first came.
    let mut seen = std::collections::HashSet::new();
    all.retain(|a| seen.insert(a.id.clone()));
    all
}

pub fn handshake(id: &str) -> String {
    json!({ "v": 1, "client_id": id }).to_string()
}
fn command(cmd: &str, args: Value, evt: Option<&str>) -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    let mut v = json!({ "cmd": cmd, "args": args, "nonce": N.fetch_add(1, Ordering::Relaxed).to_string() });
    if let Some(e) = evt {
        v["evt"] = e.into();
    }
    v.to_string()
}
pub fn authorize(id: &str) -> String {
    command("AUTHORIZE", json!({ "client_id": id, "scopes": SCOPES }), None)
}
pub fn authenticate(token: &str) -> String {
    command("AUTHENTICATE", json!({ "access_token": token }), None)
}
pub fn subscribe(evt: &str) -> String {
    command("SUBSCRIBE", json!({}), Some(evt))
}
/// A question without arguments, such as `GET_SELECTED_VOICE_CHANNEL`.
pub fn ask(cmd: &str) -> String {
    command(cmd, json!({}), None)
}
pub fn channel(id: &str) -> String {
    command("GET_CHANNEL", json!({ "channel_id": id }), None)
}
pub fn set(mute: Option<bool>, deaf: Option<bool>) -> String {
    let mut a = json!({});
    if let Some(m) = mute {
        a["mute"] = m.into();
    }
    if let Some(d) = deaf {
        a["deaf"] = d.into();
    }
    command("SET_VOICE_SETTINGS", a, None)
}

/// One message of Discord, as far as it matters here.
#[derive(Debug, PartialEq)]
pub enum Said {
    /// Connected; the id of the user signed in there.
    Ready(String),
    /// The user allowed it; trade this for a token.
    Code(String),
    Authenticated,
    /// An answer of `cmd` that is an error.
    Error(String),
    /// The voice channel one is in, by name; `None` when in none.
    Channel(Option<String>),
    /// One went to another voice channel, by id, or left.
    Moved(Option<String>),
    Settings {
        mute: bool,
        deaf: bool,
    },
    Other,
}
pub fn read(json: &str) -> Said {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return Said::Other };
    let cmd = v.get("cmd").and_then(Value::as_str).unwrap_or("");
    let evt = v.get("evt").and_then(Value::as_str).unwrap_or("");
    let data = v.get("data").unwrap_or(&Value::Null);
    let text = |k: &str| data.get(k).and_then(Value::as_str).map(String::from);
    let flag = |k: &str| data.get(k).and_then(Value::as_bool).unwrap_or(false);
    match (cmd, evt) {
        (c, "ERROR") => Said::Error(c.into()),
        ("DISPATCH", "READY") => data.pointer("/user/id").and_then(Value::as_str).map_or(Said::Other, |id| Said::Ready(id.into())),
        ("AUTHORIZE", _) => text("code").map_or(Said::Error("AUTHORIZE".into()), Said::Code),
        ("AUTHENTICATE", _) => Said::Authenticated,
        ("GET_SELECTED_VOICE_CHANNEL" | "GET_CHANNEL", _) => Said::Channel(text("name")),
        ("DISPATCH", "VOICE_CHANNEL_SELECT") => Said::Moved(text("channel_id")),
        ("DISPATCH", "VOICE_SETTINGS_UPDATE") | ("GET_VOICE_SETTINGS" | "SET_VOICE_SETTINGS", _) => Said::Settings { mute: flag("mute"), deaf: flag("deaf") },
        _ => Said::Other,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub access: String,
    pub refresh: String,
    /// Unix seconds.
    pub expires: i64,
    /// The client id of the application it was given to; a token works only with that one.
    pub app: String,
}
/// The answer of Discord's token endpoint.
pub fn token(json: &str, now: i64, app: &str) -> Option<Token> {
    let v: Value = serde_json::from_str(json).ok()?;
    Some(Token {
        access: v.get("access_token")?.as_str()?.into(),
        refresh: v.get("refresh_token").and_then(Value::as_str).unwrap_or("").into(),
        expires: now + v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600),
        app: app.into(),
    })
}
/// Tokens by the id of the user they are for, as kept on disk.
pub fn tokens(json: &str) -> BTreeMap<String, Token> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return BTreeMap::new() };
    let Some(all) = v.as_object() else { return BTreeMap::new() };
    all.iter()
        .filter_map(|(user, t)| {
            let s = |k: &str| t.get(k).and_then(Value::as_str).map(String::from);
            Some((user.clone(), Token { access: s("access")?, refresh: s("refresh").unwrap_or_default(), expires: t.get("expires")?.as_i64()?, app: s("app").unwrap_or_default() }))
        })
        .collect()
}
pub fn tokens_json(all: &BTreeMap<String, Token>) -> String {
    let m: serde_json::Map<String, Value> = all.iter().map(|(u, t)| (u.clone(), json!({ "access": t.access, "refresh": t.refresh, "expires": t.expires, "app": t.app }))).collect();
    Value::Object(m).to_string()
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
/// What trades the code of an authorization for a token.
pub fn code_form(app: &App, code: &str) -> String {
    format!("grant_type=authorization_code&code={}&client_id={}&client_secret={}", encode(code), encode(&app.id), encode(&app.secret))
}
pub fn refresh_form(app: &App, refresh: &str) -> String {
    format!("grant_type=refresh_token&refresh_token={}&client_id={}&client_secret={}", encode(refresh), encode(&app.id), encode(&app.secret))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speaks_discord_rpc() {
        assert_eq!(apps(r#"{"client_id":"123","client_secret":" s3 "}"#), [App { id: "123".into(), secret: "s3".into() }]);
        assert!(apps(r#"{"client_id":"123","client_secret":""}"#).is_empty());
        let two = apps(r#"{"client_id":"1","client_secret":"a","apps":[{"client_id":"2","client_secret":"b"},{"client_id":"1","client_secret":"a"}]}"#);
        assert_eq!(two.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
        assert!(authorize("123").contains(r#""scopes":["rpc","rpc.voice.read","rpc.voice.write"]"#));
        assert!(set(Some(true), None).contains(r#""args":{"mute":true}"#));
        assert_eq!(read(r#"{"cmd":"DISPATCH","evt":"READY","data":{"user":{"id":"42"}}}"#), Said::Ready("42".into()));
        assert_eq!(read(r#"{"cmd":"AUTHORIZE","data":{"code":"abc"}}"#), Said::Code("abc".into()));
        assert_eq!(read(r#"{"cmd":"AUTHORIZE","evt":"ERROR","data":{"code":5000}}"#), Said::Error("AUTHORIZE".into()));
        assert_eq!(read(r#"{"cmd":"GET_SELECTED_VOICE_CHANNEL","data":null}"#), Said::Channel(None));
        assert_eq!(read(r#"{"cmd":"GET_CHANNEL","data":{"name":"雑談"}}"#), Said::Channel(Some("雑談".into())));
        assert_eq!(read(r#"{"cmd":"DISPATCH","evt":"VOICE_CHANNEL_SELECT","data":{"channel_id":null}}"#), Said::Moved(None));
        assert_eq!(read(r#"{"cmd":"DISPATCH","evt":"VOICE_SETTINGS_UPDATE","data":{"mute":true,"deaf":false}}"#), Said::Settings { mute: true, deaf: false });
        let t = token(r#"{"access_token":"a","refresh_token":"r","expires_in":604800}"#, 10, "1").unwrap();
        assert_eq!(t.expires, 604810);
        let mut all = BTreeMap::new();
        all.insert("42".to_string(), t.clone());
        assert_eq!(tokens(&tokens_json(&all)).get("42"), Some(&t));
        assert!(code_form(&App { id: "1".into(), secret: "a b".into() }, "c").ends_with("client_secret=a%20b"));
    }
}
