//! The ChatGPT accounts Codex can be signed in with. Codex keeps its sign-in in
//! `~/.codex/auth.json`; `~/.codex-accounts` keeps one copy of it per account, and its
//! `codex-account.ps1` swaps them while Codex is closed.
use crate::jobs::{Link, Msg};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub name: String,
    pub email: String,
    pub current: bool,
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}
fn root() -> Option<PathBuf> {
    Some(home()?.join(".codex-accounts"))
}
fn auth_file() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(h) => Some(PathBuf::from(h).join("auth.json")),
        None => Some(home()?.join(r".codex\auth.json")),
    }
}
pub fn script() -> Option<PathBuf> {
    root().map(|r| r.join("codex-account.ps1")).filter(|p| p.is_file())
}

fn base64url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Whose sign-in it is: the account (a workspace may have its own) and the e-mail address.
pub fn who(json: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let t = v.get("tokens")?;
    let account = t.get("account_id").and_then(|a| a.as_str()).unwrap_or("").to_string();
    let email = (|| {
        let payload = t.get("id_token")?.as_str()?.split('.').nth(1)?;
        let claims: serde_json::Value = serde_json::from_slice(&base64url(payload)?).ok()?;
        Some(claims.get("email")?.as_str()?.to_string())
    })()
    .unwrap_or_default();
    Some((account, email))
}

/// The saved accounts by name; backups the script made by itself start with `_`.
pub fn accounts() -> Vec<Account> {
    let now = auth_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| who(&t));
    let Some(dir) = root().map(|r| r.join("profiles")) else { return vec![] };
    let mut v: Vec<Account> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_stem()?.to_str()?.to_string();
            if p.extension()? != "json" || name.starts_with('_') {
                return None;
            }
            let w = who(&std::fs::read_to_string(&p).ok()?)?;
            Some(Account { name, email: w.1.clone(), current: now.as_ref() == Some(&w) })
        })
        .collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// The e-mail address Codex is signed in with now, if it is not saved yet.
pub fn unsaved() -> Option<String> {
    let now = who(&std::fs::read_to_string(auth_file()?).ok()?)?;
    (!accounts().iter().any(|a| a.current)).then_some(now.1)
}

/// A name for the account signed in now: what comes before the @, made fit for a file name.
pub fn name_for(email: &str) -> String {
    let base: String = email.split('@').next().unwrap_or("").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    let base = base.trim_start_matches('_').to_string();
    let base = if base.is_empty() { "account".to_string() } else { base };
    let taken: Vec<String> = accounts().into_iter().map(|a| a.name).collect();
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}{n}");
        n += 1;
    }
    name
}

/// Runs the script with these words, out of sight, and tells how it went.
pub fn run(link: &Link, args: Vec<String>) {
    let link = link.clone();
    smooth_platform::util::thread("codex-account", move || {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        let Some(s) = script() else {
            link.send(Msg::CodexAccount(Err("~/.codex-accounts/codex-account.ps1".into())));
            return;
        };
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&s)
            .args(&args)
            .arg("-Force")
            .creation_flags(NO_WINDOW)
            .output();
        let r = match out {
            Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).lines().rfind(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()),
            Err(e) => Err(e.to_string()),
        };
        // The limits Codex told are those of the account before.
        crate::ask::forget(crate::ask::Who::Codex);
        link.send(Msg::CodexAccount(r));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_whose_sign_in_it_is() {
        // {"email":"a@b.c"} in base64url, without padding.
        let json = r#"{"tokens":{"account_id":"acc-1","id_token":"x.eyJlbWFpbCI6ImFAYi5jIn0.y"}}"#;
        assert_eq!(who(json), Some(("acc-1".into(), "a@b.c".into())));
        assert_eq!(who("{}"), None);
    }
}
