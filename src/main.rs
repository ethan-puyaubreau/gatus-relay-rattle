// gatus-relay: turns Gatus alerts into one Telegram message per incident.
// The thin I/O shell around the pure core in core.rs. Single-threaded on purpose.

mod conf;
mod core;
mod store;
mod wire;

use crate::core::{Action, State};
use std::net::TcpListener;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn log(level: &str, msg: &str) {
    eprintln!("{} {} {}", unix_now(), level, msg);
}

struct Env {
    listen: String,
    token: String,
    tg_base: String,
    chat: String,
    state_dir: String,
    conf_path: String,
}

fn env_or(name: &str, default: Option<&str>) -> Result<String, String> {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => match default {
            Some(d) => Ok(d.to_string()),
            None => Err(format!("missing environment variable {}", name)),
        },
    }
}

fn read_env() -> Result<Env, String> {
    Ok(Env {
        listen: env_or("RELAY_LISTEN", Some("0.0.0.0:8080"))?,
        token: env_or("RELAY_TOKEN", None)?,
        tg_base: env_or("RELAY_TELEGRAM_URL", None)?,
        chat: env_or("RELAY_CHAT_ID", None)?,
        state_dir: env_or("RELAY_STATE_DIR", Some("/data"))?,
        conf_path: env_or("RELAY_CONF", Some("/etc/relay/relay.conf"))?,
    })
}

struct Shell {
    env: Env,
    cfg: conf::Config,
    state: State,
    backoff_until: Instant,
    backoff_step: u64,
    last_call: Instant,
    pending_since: Option<Instant>,
    persist_failed: bool,
    /// When Telegram last refused a new message for good: an alert was lost.
    lost_at: Option<Instant>,
}

impl Shell {
    fn persist(&mut self) -> bool {
        if !self.state.dirty {
            return true;
        }
        match store::save(&self.env.state_dir, &self.state) {
            Ok(()) => {
                self.state.dirty = false;
                self.persist_failed = false;
                true
            }
            Err(e) => {
                if !self.persist_failed {
                    log("ERROR", &format!("state write failed: {}", e));
                }
                self.persist_failed = true;
                false
            }
        }
    }

    fn healthy(&self) -> bool {
        if self.persist_failed {
            return false;
        }
        if let Some(t) = self.lost_at {
            if t.elapsed() < Duration::from_secs(600) {
                return false;
            }
        }
        match self.pending_since {
            Some(t) => t.elapsed() < Duration::from_secs(90),
            None => true,
        }
    }

    fn handle(&mut self, mut stream: std::net::TcpStream) {
        let _ = stream.set_nonblocking(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        let req = match wire::read_request(&mut stream, deadline) {
            Ok(r) => r,
            Err(wire::ReadError::Bad(code)) => {
                wire::respond(&mut stream, code, "");
                return;
            }
            Err(wire::ReadError::Closed) => return,
        };
        let known = req.path == "/healthz" || req.path == "/v1/event";
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/healthz") => {
                if self.healthy() {
                    wire::respond(&mut stream, 200, "ok\n");
                } else {
                    wire::respond(&mut stream, 503, "unhealthy\n");
                }
            }
            ("POST", "/v1/event") => {
                if !wire::token_ok(&req.authorization, &self.env.token) {
                    wire::respond(&mut stream, 401, "");
                    return;
                }
                let ev = match wire::parse_event(&req.body) {
                    Ok(e) => e,
                    Err(why) => {
                        wire::respond(&mut stream, 400, why);
                        return;
                    }
                };
                let now = unix_now();
                self.state.event(&ev, now, &self.cfg);
                log(
                    "INFO",
                    &format!("event {} {}", if ev.triggered { "TRIGGERED" } else { "RESOLVED" }, ev.key()),
                );
                if self.persist() {
                    wire::respond(&mut stream, 204, "");
                } else {
                    wire::respond(&mut stream, 503, "state not saved");
                }
            }
            _ if known => wire::respond(&mut stream, 405, ""),
            _ => wire::respond(&mut stream, 404, ""),
        }
    }

    fn sender(&mut self) {
        if self.state.has_pending() {
            if self.pending_since.is_none() {
                self.pending_since = Some(Instant::now());
            }
        } else {
            self.pending_since = None;
        }
        let now_i = Instant::now();
        if now_i < self.backoff_until || self.last_call.elapsed() < Duration::from_secs(1) {
            return;
        }
        let now = unix_now();
        let action = match self.state.next_action(now, &self.cfg) {
            Some(a) => a,
            None => return,
        };
        let (path, body) = match &action {
            Action::Send { text, .. } => ("/sendMessage", wire::send_body(&self.env.chat, text, 0)),
            Action::Edit { tg, text, .. } => ("/editMessageText", wire::edit_body(&self.env.chat, *tg, text)),
            Action::Reply { tg, text, .. } => ("/sendMessage", wire::send_body(&self.env.chat, text, *tg)),
        };
        let (status, resp) = wire::post_json(&self.env.tg_base, path, &body);
        self.last_call = Instant::now();
        match wire::classify(status, &resp) {
            wire::Outcome::Ok(id) => {
                self.backoff_step = 0;
                let now = unix_now();
                match action {
                    Action::Send { msg, text } => {
                        if id > 0 {
                            self.state.sent(msg, id, &text, now);
                        } else {
                            log("ERROR", "Telegram accepted a message but gave no id; giving up on it");
                            self.state.give_up(msg, true, &text);
                        }
                    }
                    Action::Edit { msg, text, .. } => self.state.edited(msg, &text, now),
                    Action::Reply { ping, .. } => self.state.reply_done(ping),
                }
            }
            wire::Outcome::Retry(wait) => {
                self.backoff_step = if wait > 0 {
                    wait
                } else {
                    (self.backoff_step.max(1) * 2).min(60)
                };
                self.backoff_until = Instant::now() + Duration::from_secs(self.backoff_step);
                log(
                    "WARN",
                    &format!("telegram unavailable (status {}); retrying in {}s", status, self.backoff_step),
                );
            }
            wire::Outcome::Refused(why) => {
                log("ERROR", &format!("telegram refused: {}", why));
                match action {
                    Action::Send { msg, text } => {
                        self.lost_at = Some(Instant::now());
                        self.state.give_up(msg, true, &text);
                    }
                    Action::Edit { msg, text, .. } => self.state.give_up(msg, false, &text),
                    Action::Reply { ping, .. } => self.state.reply_done(ping),
                }
            }
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--check-conf" {
        let text = std::fs::read_to_string(&args[2]).map_err(|e| format!("{}: {}", args[2], e))?;
        conf::parse(&text)?;
        println!("ok");
        return Ok(());
    }
    let env = read_env()?;
    let text = std::fs::read_to_string(&env.conf_path).map_err(|e| format!("{}: {}", env.conf_path, e))?;
    let cfg = conf::parse(&text)?;
    let state = store::load(&env.state_dir);
    let listener = TcpListener::bind(env.listen.as_str()).map_err(|e| format!("bind {}: {}", env.listen, e))?;
    listener.set_nonblocking(true).map_err(|e| format!("nonblocking: {}", e))?;
    log("INFO", &format!("listening on {}, telegram via {}", env.listen, env.tg_base));
    let mut sh = Shell {
        env,
        cfg,
        state,
        backoff_until: Instant::now(),
        backoff_step: 0,
        last_call: Instant::now().checked_sub(Duration::from_secs(5)).unwrap_or_else(Instant::now),
        pending_since: None,
        persist_failed: false,
        lost_at: None,
    };
    loop {
        let mut accepted = 0;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    sh.handle(stream);
                    accepted += 1;
                    if accepted >= 16 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        sh.state.tick(unix_now(), &sh.cfg);
        sh.sender();
        sh.persist();
        sleep(Duration::from_millis(25));
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("gatus-relay: {}", e);
        std::process::exit(1);
    }
}
