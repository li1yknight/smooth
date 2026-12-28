//! The voice state of every running Discord, through its local RPC pipes `discord-ipc-0`…`3`: one
//! per Discord (Stable, Canary, PTB). Each pipe has a thread that stays connected and hears about
//! changes as they happen; clicks come back to it as commands.
use crate::util::data_dir;
use crate::Post;
use smooth_core::discord::{self as rpc, Said, Voice};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::*;

const PIPES: u8 = 4;

#[derive(Clone, Copy, Debug)]
pub enum Cmd {
    /// Turn the microphone of that Discord on or off.
    Mute(u8),
    Deaf(u8),
}

/// Who is in a voice channel, by pipe; `None` when that Discord is in none or gone.
pub fn start(post: Post<(u8, Option<Voice>)>) -> Sender<Cmd> {
    let (tx, rx) = channel::<Cmd>();
    let mut to: HashMap<u8, Sender<Cmd>> = HashMap::new();
    for n in 0..PIPES {
        let (t, r) = channel();
        to.insert(n, t);
        let post = post.clone();
        crate::util::thread("discord", move || keep(n, post, r));
    }
    crate::util::thread("discord-cmd", move || {
        for c in rx {
            let (Cmd::Mute(n) | Cmd::Deaf(n)) = c;
            if let Some(t) = to.get(&n) {
                let _ = t.send(c);
            }
        }
    });
    tx
}

fn keep(n: u8, post: Post<(u8, Option<Voice>)>, cmds: Receiver<Cmd>) {
    loop {
        let apps = std::fs::read_to_string(data_dir().join("discord.json")).map(|j| rpc::apps(&j)).unwrap_or_default();
        let mut i = 0;
        // Each try is a new connection: an application is chosen once, at the handshake.
        for _ in 0..apps.len() * 2 {
            let Some(p) = Pipe::open(n) else { break };
            match session(n, &p, &apps, i, &post, &cmds) {
                Some(Next::App(j)) => i = j,
                Some(Next::Done) => break,
                None => {
                    note(n, "ended");
                    break;
                }
            }
        }
        post((n, None));
        // Clicks while it is gone mean nothing.
        while cmds.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// Users that said no in this run: they are not asked again until Smooth starts anew.
static DECLINED: Mutex<Vec<String>> = Mutex::new(vec![]);
static TOKENS: Mutex<()> = Mutex::new(());

/// Steps of the connections, so that one that does not show can be understood. Never a code or a token.
fn note(n: u8, what: &str) {
    use std::io::Write;
    let line = format!("{} pipe {n}: {what}\n", crate::util::now());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("discord.log")) {
        let _ = f.write_all(line.as_bytes());
    }
}
fn tail(id: &str) -> &str {
    &id[id.len().saturating_sub(4)..]
}

/// How a connection ended.
enum Next {
    /// Connect again with this application: the user belongs to it, or the one tried was refused.
    App(usize),
    Done,
}

fn session(n: u8, p: &Pipe, apps: &[rpc::App], i: usize, post: &Post<(u8, Option<Voice>)>, cmds: &Receiver<Cmd>) -> Option<Next> {
    let app = &apps[i];
    p.send(0, &rpc::handshake(&app.id))?;
    let first = p.wait(Duration::from_secs(5))?;
    let Said::Ready(user) = rpc::read(&first) else {
        note(n, &format!("no READY: {}", first.chars().take(300).collect::<String>()));
        return None;
    };
    note(n, &format!("ready with app {}, account …{}", i + 1, tail(&user)));
    let mut have = kept(apps, &user);
    if let Some(t) = &have {
        match apps.iter().position(|a| a.id == t.app) {
            Some(j) if j != i => return Some(Next::App(j)),
            Some(_) => {}
            // Its application was taken out of discord.json.
            None => {
                forget(&user);
                have = None;
            }
        }
    }
    let token = match have.and_then(|t| fresh(app, &user, t)) {
        Some(t) => t,
        None => {
            let key = format!("{user}/{}", app.id);
            let after = (i + 1 < apps.len()).then_some(Next::App(i + 1));
            if DECLINED.lock().unwrap().contains(&key) {
                return match after {
                    Some(next) => Some(next),
                    None => {
                        note(n, "no application is allowed for this account; waiting");
                        idle(p).map(|_| Next::Done)
                    }
                };
            }
            p.send(1, &rpc::authorize(&app.id))?;
            // The user has to answer in Discord; give them time.
            let answer = p.wait(Duration::from_secs(300))?;
            let code = match rpc::read(&answer) {
                Said::Code(c) => c,
                _ => {
                    note(n, &format!("app {} refused: {}", i + 1, answer.chars().take(300).collect::<String>()));
                    DECLINED.lock().unwrap().push(key);
                    return Some(after.unwrap_or(Next::Done));
                }
            };
            let t = match crate::web::post_form("https://discord.com/api/oauth2/token", &rpc::code_form(app, &code)) {
                Ok(j) => rpc::token(&j, crate::util::now(), &app.id),
                Err(e) => {
                    note(n, &format!("token exchange failed: {e}"));
                    None
                }
            }?;
            save(&user, &t);
            note(n, &format!("authorized app {}, token kept", i + 1));
            t.access
        }
    };
    p.send(1, &rpc::authenticate(&token))?;
    let answer = p.wait(Duration::from_secs(5))?;
    if rpc::read(&answer) != Said::Authenticated {
        note(n, &format!("authenticate failed: {}", answer.chars().take(300).collect::<String>()));
        forget(&user);
        return None;
    }
    note(n, "connected");
    for m in [rpc::subscribe("VOICE_SETTINGS_UPDATE"), rpc::subscribe("VOICE_CHANNEL_SELECT"), rpc::ask("GET_SELECTED_VOICE_CHANNEL"), rpc::ask("GET_VOICE_SETTINGS")] {
        p.send(1, &m)?;
    }
    let mut v = Voice::default();
    let mut told: Option<Option<Voice>> = None;
    loop {
        while let Ok(c) = cmds.try_recv() {
            let m = match c {
                Cmd::Mute(_) => rpc::set(Some(!v.mute), None),
                Cmd::Deaf(_) => rpc::set(None, Some(!v.deaf)),
            };
            p.send(1, &m)?;
        }
        if let Some(m) = p.next(Duration::from_millis(250))? {
            match rpc::read(&m) {
                Said::Channel(name) => v.channel = name.unwrap_or_default(),
                Said::Moved(None) => v.channel.clear(),
                Said::Moved(Some(id)) => p.send(1, &rpc::channel(&id))?,
                Said::Settings { mute, deaf } => (v.mute, v.deaf) = (mute, deaf),
                _ => {}
            }
        }
        let now = (!v.channel.is_empty()).then(|| v.clone());
        if told.as_ref() != Some(&now) {
            post((n, now.clone()));
            told = Some(now);
        }
    }
}
/// Connected but not allowed: keep the pipe until Discord goes, without asking again.
fn idle(p: &Pipe) -> Option<()> {
    loop {
        p.next(Duration::from_secs(60))?;
    }
}

fn tokens_file() -> std::path::PathBuf {
    data_dir().join("discord-tokens.json")
}
/// The kept token of a user, with the application it is for; one kept before there could be several
/// is for the first.
fn kept(apps: &[rpc::App], user: &str) -> Option<rpc::Token> {
    let _held = TOKENS.lock().unwrap();
    let mut t = rpc::tokens(&std::fs::read_to_string(tokens_file()).unwrap_or_default()).remove(user)?;
    if t.app.is_empty() {
        t.app = apps.first()?.id.clone();
    }
    Some(t)
}
/// A token that still works, renewed when it is about to run out.
fn fresh(app: &rpc::App, user: &str, t: rpc::Token) -> Option<String> {
    if t.expires > crate::util::now() + 3600 {
        return Some(t.access);
    }
    let renewed = crate::web::post_form("https://discord.com/api/oauth2/token", &rpc::refresh_form(app, &t.refresh)).ok().and_then(|j| rpc::token(&j, crate::util::now(), &app.id))?;
    save(user, &renewed);
    Some(renewed.access)
}
fn save(user: &str, t: &rpc::Token) {
    let _held = TOKENS.lock().unwrap();
    let mut all = rpc::tokens(&std::fs::read_to_string(tokens_file()).unwrap_or_default());
    all.insert(user.into(), t.clone());
    let _ = std::fs::write(tokens_file(), rpc::tokens_json(&all));
}
fn forget(user: &str) {
    let _held = TOKENS.lock().unwrap();
    let mut all = rpc::tokens(&std::fs::read_to_string(tokens_file()).unwrap_or_default());
    all.remove(user);
    let _ = std::fs::write(tokens_file(), rpc::tokens_json(&all));
}

/// The pipe, overlapped so that waiting for Discord never blocks a click.
struct Pipe(HANDLE);
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
enum Io {
    Done(usize),
    Late,
    Broken,
}
impl Pipe {
    fn open(n: u8) -> Option<Pipe> {
        let name = HSTRING::from(format!(r"\\.\pipe\discord-ipc-{n}"));
        let h = unsafe { CreateFileW(&name, (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None) }.ok()?;
        Some(Pipe(h))
    }
    fn io(&self, buf: &mut [u8], write: bool, wait: Duration) -> Io {
        unsafe {
            let Ok(event) = CreateEventW(None, true, false, None) else { return Io::Broken };
            let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
            let started = if write { WriteFile(self.0, Some(buf), None, Some(&mut ov)) } else { ReadFile(self.0, Some(buf), None, Some(&mut ov)) };
            let out = if started.is_err() && GetLastError() != ERROR_IO_PENDING {
                Io::Broken
            } else {
                let mut n = 0u32;
                match GetOverlappedResultEx(self.0, &ov, &mut n, wait.as_millis() as u32, false) {
                    Ok(()) if n > 0 || buf.is_empty() => Io::Done(n as usize),
                    Ok(()) => Io::Broken,
                    Err(e) if e.code() == HRESULT::from_win32(WAIT_TIMEOUT.0) || e.code() == ERROR_IO_INCOMPLETE.to_hresult() => {
                        let _ = CancelIoEx(self.0, Some(&ov));
                        // A read that got bytes before it was cancelled still counts.
                        match GetOverlappedResult(self.0, &ov, &mut n, true) {
                            Ok(()) if n > 0 => Io::Done(n as usize),
                            _ => Io::Late,
                        }
                    }
                    Err(_) => Io::Broken,
                }
            };
            let _ = CloseHandle(event);
            out
        }
    }
    fn send(&self, op: u32, json: &str) -> Option<()> {
        let mut f = Vec::with_capacity(8 + json.len());
        f.extend(op.to_le_bytes());
        f.extend((json.len() as u32).to_le_bytes());
        f.extend(json.as_bytes());
        let mut at = 0;
        while at < f.len() {
            match self.io(&mut f[at..], true, Duration::from_secs(2)) {
                Io::Done(n) => at += n,
                _ => return None,
            }
        }
        Some(())
    }
    /// Fill `buf`; a pipe gives what it has.
    fn fill(&self, buf: &mut [u8], wait: Duration) -> Option<()> {
        let mut at = 0;
        while at < buf.len() {
            match self.io(&mut buf[at..], false, wait) {
                Io::Done(n) => at += n,
                _ => return None,
            }
        }
        Some(())
    }
    /// The next message if one comes within `wait`; `Some(None)` when none came, `None` when gone.
    fn next(&self, wait: Duration) -> Option<Option<String>> {
        let mut head = [0u8; 8];
        let first = match self.io(&mut head, false, wait) {
            Io::Done(n) => n,
            Io::Late => return Some(None),
            Io::Broken => return None,
        };
        self.fill(&mut head[first..], Duration::from_secs(5))?;
        let op = u32::from_le_bytes(head[..4].try_into().ok()?);
        let len = u32::from_le_bytes(head[4..].try_into().ok()?) as usize;
        if len > 1 << 20 {
            return None;
        }
        let mut body = vec![0u8; len];
        self.fill(&mut body, Duration::from_secs(5))?;
        // Ping: answer with pong. Close: it is over.
        match op {
            3 => {
                self.send(4, &String::from_utf8_lossy(&body))?;
                Some(None)
            }
            2 => None,
            _ => Some(Some(String::from_utf8_lossy(&body).into_owned())),
        }
    }
    /// The next message, waiting at most `wait` in all.
    fn wait(&self, wait: Duration) -> Option<String> {
        let end = Instant::now() + wait;
        loop {
            let left = end.checked_duration_since(Instant::now())?;
            if let Some(m) = self.next(left.min(Duration::from_secs(1)))? {
                return Some(m);
            }
        }
    }
}
