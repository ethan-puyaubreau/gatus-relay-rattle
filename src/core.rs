// The relay's pure core: incidents, grouping, flapping and message rendering.
// No I/O and no clock: every function takes `now` (unix seconds) explicitly.

use crate::conf::Config;
use std::collections::{BTreeMap, BTreeSet};

/// One Gatus alert, already parsed and sanitized.
pub struct Event {
    pub triggered: bool,
    pub group: String,
    pub name: String,
    pub url: String,
    pub errors: String,
}

impl Event {
    pub fn key(&self) -> String {
        format!("{}/{}", self.group, self.name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IncState {
    Pending,
    Active,
    Resolved,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Incident {
    pub key: String,
    pub url: String,
    pub errors: String,
    pub state: IncState,
    pub opened_at: u64,
    pub resolved_at: u64,
    /// The message that lists this incident (0 = none yet).
    pub msg: u64,
    /// The message created when this incident was a root (0 = none).
    pub own_msg: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Incident,
    Flap,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub id: u64,
    pub kind: Kind,
    /// Root incident key (Incident) or endpoint key (Flap).
    pub root: String,
    /// Telegram message id; 0 = not sent yet; -1 = sending failed for good.
    pub tg: i64,
    pub sent_hash: u64,
    pub created: u64,
    pub last_edit: u64,
    pub closed_at: u64,
    /// Final text once the message is closed; empty while it is live.
    pub frozen: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flap {
    pub key: String,
    pub flapping: bool,
    pub down: bool,
    pub count: u32,
    pub last_event: u64,
    pub opens: Vec<u64>,
    pub msg: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u64,
    pub msg: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub incidents: BTreeMap<String, Incident>,
    pub msgs: BTreeMap<u64, Msg>,
    pub flaps: BTreeMap<String, Flap>,
    pub pings: Vec<Ping>,
    pub next_id: u64,
    pub dirty: bool,
}

/// What the shell must do next against Telegram.
pub enum Action {
    Send { msg: u64, text: String },
    Edit { msg: u64, tg: i64, text: String },
    Reply { ping: u64, tg: i64, text: String },
}

pub fn fnv(text: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn html(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// "HH:MM:SS" of a unix time, UTC.
pub fn clock(t: u64) -> String {
    let s = t % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

pub fn dur(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

impl State {
    pub fn new() -> State {
        State {
            incidents: BTreeMap::new(),
            msgs: BTreeMap::new(),
            flaps: BTreeMap::new(),
            pings: Vec::new(),
            next_id: 1,
            dirty: false,
        }
    }

    fn fresh_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    // ---------------------------------------------------------------- events

    pub fn event(&mut self, ev: &Event, now: u64, cfg: &Config) {
        let key = ev.key();
        if ev.triggered {
            self.trigger(&key, ev, now, cfg);
        } else {
            self.resolve(&key, now);
        }
        self.settle(now, cfg);
        self.dirty = true;
    }

    fn trigger(&mut self, key: &str, ev: &Event, now: u64, cfg: &Config) {
        if let Some(inc) = self.incidents.get_mut(key) {
            if inc.state != IncState::Resolved {
                // Duplicate TRIGGERED: refresh the details, never a second message.
                inc.errors = ev.errors.clone();
                inc.url = ev.url.clone();
                return;
            }
        }
        // A new episode for this key. Count it for flap detection first.
        let window = cfg.settings.flap_window;
        let mut flapping_now = false;
        {
            let f = self.flaps.entry(key.to_string()).or_insert(Flap {
                key: key.to_string(),
                flapping: false,
                down: false,
                count: 0,
                last_event: now,
                opens: Vec::new(),
                msg: 0,
            });
            f.opens.retain(|t| now.saturating_sub(*t) <= window);
            f.opens.push(now);
            f.last_event = now;
            if f.flapping {
                f.down = true;
                f.count += 1;
                return;
            }
            if f.opens.len() >= cfg.settings.flap_count {
                f.flapping = true;
                f.down = true;
                f.count = f.opens.len() as u32;
                flapping_now = true;
            }
        }
        if flapping_now {
            let id = self.fresh_id();
            self.msgs.insert(
                id,
                Msg {
                    id,
                    kind: Kind::Flap,
                    root: key.to_string(),
                    tg: 0,
                    sent_hash: 0,
                    created: now,
                    last_edit: 0,
                    closed_at: 0,
                    frozen: String::new(),
                },
            );
            if let Some(f) = self.flaps.get_mut(key) {
                f.msg = id;
            }
            self.incidents.remove(key);
            return;
        }
        self.incidents.insert(
            key.to_string(),
            Incident {
                key: key.to_string(),
                url: ev.url.clone(),
                errors: ev.errors.clone(),
                state: IncState::Pending,
                opened_at: now,
                resolved_at: 0,
                msg: 0,
                own_msg: 0,
            },
        );
    }

    fn resolve(&mut self, key: &str, now: u64) {
        if let Some(f) = self.flaps.get_mut(key) {
            if f.flapping {
                f.down = false;
                f.last_event = now;
                return;
            }
        }
        let state = match self.incidents.get(key) {
            None => return, // nothing open: idempotent no-op
            Some(i) => i.state,
        };
        match state {
            IncState::Resolved => {}
            IncState::Pending => {
                // Recovered within `hold`: it never alerted, so it leaves no trace.
                if let Some(inc) = self.incidents.remove(key) {
                    self.drop_unsent(inc.own_msg);
                }
            }
            IncState::Active => {
                if let Some(inc) = self.incidents.get_mut(key) {
                    inc.state = IncState::Resolved;
                    inc.resolved_at = now;
                }
            }
        }
    }

    fn drop_unsent(&mut self, msg: u64) {
        if msg == 0 {
            return;
        }
        let unsent = match self.msgs.get(&msg) {
            Some(m) => m.tg == 0 && m.frozen.is_empty(),
            None => false,
        };
        if unsent {
            self.msgs.remove(&msg);
        }
    }

    // ------------------------------------------------------------------ tick

    pub fn tick(&mut self, now: u64, cfg: &Config) {
        let before = self.clone_light();
        self.settle(now, cfg);
        if before != self.clone_light() {
            self.dirty = true;
        }
    }

    fn clone_light(&self) -> (usize, usize, usize, usize, u64) {
        let active = self
            .incidents
            .values()
            .filter(|i| i.state == IncState::Active)
            .count();
        let resolved = self
            .incidents
            .values()
            .filter(|i| i.state == IncState::Resolved)
            .count();
        let frozen = self.msgs.values().filter(|m| !m.frozen.is_empty()).count();
        (active, resolved, frozen, self.msgs.len() + self.pings.len(), self.next_id)
    }

    /// Everything that follows from the passing of time or from a state change.
    fn settle(&mut self, now: u64, cfg: &Config) {
        for inc in self.incidents.values_mut() {
            if inc.state == IncState::Pending && now >= inc.opened_at + cfg.settings.hold {
                inc.state = IncState::Active;
            }
        }
        self.reroot(now, cfg);
        self.finalize(now, cfg);
        self.flap_quiet(now, cfg);
        self.gc(now);
    }

    /// Assign every open incident to exactly one root message.
    fn reroot(&mut self, now: u64, cfg: &Config) {
        let mut open: Vec<(u64, String)> = self
            .incidents
            .values()
            .filter(|i| i.state != IncState::Resolved)
            .map(|i| (i.opened_at, i.key.clone()))
            .collect();
        open.sort();
        let open_set: BTreeSet<String> = open.iter().map(|(_, k)| k.clone()).collect();

        let mut anc: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (_, k) in &open {
            let a: BTreeSet<String> = cfg
                .deps
                .ancestors(k)
                .into_iter()
                .filter(|x| open_set.contains(x))
                .collect();
            anc.insert(k.clone(), a);
        }
        let roots: Vec<(u64, String)> = open
            .iter()
            .filter(|(_, k)| anc[k].is_empty())
            .cloned()
            .collect();

        // 1. every root owns a live message
        for (_, r) in &roots {
            let own = self.incidents[r].own_msg;
            let usable = match self.msgs.get(&own) {
                Some(m) => m.frozen.is_empty(),
                None => false,
            };
            let id = if usable { own } else { self.new_incident_msg(r, now) };
            if let Some(inc) = self.incidents.get_mut(r) {
                inc.own_msg = id;
                inc.msg = id;
            }
        }
        // 2. every other open incident joins the earliest-opened root among its ancestors
        for (_, k) in &open {
            let a = &anc[k];
            if a.is_empty() {
                continue;
            }
            let target = roots.iter().find(|(_, r)| a.contains(r)).map(|(_, r)| r.clone());
            let target = match target {
                Some(t) => t,
                None => continue,
            };
            let msg = self.incidents[&target].own_msg;
            let old_own = self.incidents[k].own_msg;
            if let Some(inc) = self.incidents.get_mut(k) {
                inc.msg = msg;
                inc.own_msg = 0;
            }
            // A former root: its message is replaced by a pointer to the new root.
            if old_own != 0 {
                let sent = match self.msgs.get(&old_own) {
                    Some(m) => m.tg != 0,
                    None => false,
                };
                if sent {
                    if let Some(m) = self.msgs.get_mut(&old_own) {
                        m.frozen = format!(
                            "\u{21b3} <b>{}</b> is now tracked under <b>{}</b>",
                            html(k),
                            html(&target)
                        );
                        m.closed_at = now;
                    }
                } else {
                    self.msgs.remove(&old_own);
                }
            }
        }
    }

    fn new_incident_msg(&mut self, root: &str, now: u64) -> u64 {
        let id = self.fresh_id();
        self.msgs.insert(
            id,
            Msg {
                id,
                kind: Kind::Incident,
                root: root.to_string(),
                tg: 0,
                sent_hash: 0,
                created: now,
                last_edit: 0,
                closed_at: 0,
                frozen: String::new(),
            },
        );
        id
    }

    /// Freeze messages whose incidents have all recovered.
    fn finalize(&mut self, now: u64, cfg: &Config) {
        let live: Vec<u64> = self
            .msgs
            .values()
            .filter(|m| m.kind == Kind::Incident && m.frozen.is_empty())
            .map(|m| m.id)
            .collect();
        for id in live {
            let members: Vec<Incident> = self
                .incidents
                .values()
                .filter(|i| i.msg == id)
                .cloned()
                .collect();
            if members.iter().any(|i| i.state != IncState::Resolved) {
                continue;
            }
            let root = self.msgs[&id].root.clone();
            if members.is_empty() {
                // Nothing left to say; if it was sent, close it quietly.
                if self.msgs[&id].tg > 0 {
                    if let Some(m) = self.msgs.get_mut(&id) {
                        m.frozen = format!("\u{2705} <b>RESOLVED</b> \u{b7} {}", html(&root));
                        m.closed_at = now;
                    }
                } else {
                    self.msgs.remove(&id);
                }
                continue;
            }
            let start = members
                .iter()
                .find(|i| i.key == root)
                .map(|i| i.opened_at)
                .unwrap_or(now);
            let end = members.iter().map(|i| i.resolved_at).max().unwrap_or(now);
            let d = dur(end.saturating_sub(start));
            let others = members.len() - 1;
            let mut text = format!(
                "\u{2705} <b>RESOLVED</b> \u{b7} {} \u{b7} after {}",
                html(&root),
                d
            );
            if others > 0 {
                text.push_str(&format!("\nImpacted ({}), all recovered", others));
            }
            if let Some(m) = self.msgs.get_mut(&id) {
                m.frozen = text;
                m.closed_at = now;
            }
            for i in &members {
                self.incidents.remove(&i.key);
            }
            if cfg.settings.resolve_ping {
                let pid = self.fresh_id();
                self.pings.push(Ping {
                    id: pid,
                    msg: id,
                    text: format!("\u{2705} <b>{}</b> recovered after {}", html(&root), d),
                });
            }
        }
    }

    fn flap_quiet(&mut self, now: u64, cfg: &Config) {
        let quiet = cfg.settings.flap_quiet;
        let due: Vec<String> = self
            .flaps
            .values()
            .filter(|f| f.flapping && !f.down && now >= f.last_event + quiet)
            .map(|f| f.key.clone())
            .collect();
        for key in due {
            let (count, msg) = match self.flaps.get(&key) {
                Some(f) => (f.count, f.msg),
                None => continue,
            };
            if let Some(m) = self.msgs.get_mut(&msg) {
                m.frozen = format!(
                    "\u{2705} <b>STABLE</b> \u{b7} {} \u{b7} stable again after {} flaps",
                    html(&key),
                    count
                );
                m.closed_at = now;
            }
            if let Some(f) = self.flaps.get_mut(&key) {
                f.flapping = false;
                f.opens.clear();
                f.msg = 0;
            }
        }
    }

    fn gc(&mut self, now: u64) {
        let dead: Vec<u64> = self
            .msgs
            .values()
            .filter(|m| {
                m.closed_at != 0
                    && now.saturating_sub(m.closed_at) > 86400
                    && (m.tg <= 0 || m.sent_hash == fnv(&m.frozen))
            })
            .map(|m| m.id)
            .collect();
        for id in dead {
            self.msgs.remove(&id);
        }
        let msgs = &self.msgs;
        self.pings.retain(|p| msgs.contains_key(&p.msg));
        let stale: Vec<String> = self
            .flaps
            .values()
            .filter(|f| !f.flapping && f.opens.iter().all(|t| now.saturating_sub(*t) > 86400))
            .map(|f| f.key.clone())
            .collect();
        for k in stale {
            self.flaps.remove(&k);
        }
    }

    // -------------------------------------------------------------- rendering

    /// The text a message should currently show, or None if it must not exist yet.
    pub fn desired(&self, m: &Msg) -> Option<String> {
        if !m.frozen.is_empty() {
            return Some(m.frozen.clone());
        }
        match m.kind {
            Kind::Flap => {
                let f = self.flaps.get(&m.root)?;
                Some(format!(
                    "\u{1f501} <b>FLAPPING</b> \u{b7} {}\n{} flaps, currently {}",
                    html(&m.root),
                    f.count,
                    if f.down { "DOWN" } else { "UP" }
                ))
            }
            Kind::Incident => {
                let root = self.incidents.get(&m.root)?;
                if root.state == IncState::Pending {
                    return None;
                }
                let mut head = format!(
                    "\u{1f534} <b>DOWN</b> \u{b7} {}\nsince {} UTC",
                    html(&root.key),
                    clock(root.opened_at)
                );
                if !root.errors.is_empty() {
                    head.push_str(&format!("\n<code>{}</code>", html(&root.errors)));
                }
                let members: Vec<&Incident> = self
                    .incidents
                    .values()
                    .filter(|i| i.msg == m.id && i.key != root.key && i.state != IncState::Pending)
                    .collect();
                if members.is_empty() {
                    return Some(head);
                }
                head.push_str(&format!("\n\nImpacted ({})", members.len()));
                let mut shown = 0;
                for i in &members {
                    let line = format!(
                        "\n\u{2022} {}{}",
                        html(&i.key),
                        if i.state == IncState::Resolved { " \u{2705}" } else { "" }
                    );
                    if head.len() + line.len() > 3800 {
                        break;
                    }
                    head.push_str(&line);
                    shown += 1;
                }
                if shown < members.len() {
                    head.push_str(&format!("\n+{} more", members.len() - shown));
                }
                Some(head)
            }
        }
    }

    /// The next Telegram call to make, if any. Respects `edit_spacing`.
    pub fn next_action(&self, now: u64, cfg: &Config) -> Option<Action> {
        for m in self.msgs.values() {
            if m.tg < 0 {
                continue;
            }
            let text = match self.desired(m) {
                Some(t) => t,
                None => continue,
            };
            if m.tg == 0 {
                return Some(Action::Send { msg: m.id, text });
            }
            if fnv(&text) != m.sent_hash && now >= m.last_edit + cfg.settings.edit_spacing {
                return Some(Action::Edit { msg: m.id, tg: m.tg, text });
            }
        }
        for p in &self.pings {
            if let Some(m) = self.msgs.get(&p.msg) {
                if m.tg > 0 && !m.frozen.is_empty() && m.sent_hash == fnv(&m.frozen) {
                    return Some(Action::Reply { ping: p.id, tg: m.tg, text: p.text.clone() });
                }
            }
        }
        None
    }

    /// True if some message or reply is waiting for Telegram (ignoring spacing).
    pub fn has_pending(&self) -> bool {
        for m in self.msgs.values() {
            if m.tg < 0 {
                continue;
            }
            if let Some(t) = self.desired(m) {
                if m.tg == 0 || fnv(&t) != m.sent_hash {
                    return true;
                }
            }
        }
        self.pings.iter().any(|p| match self.msgs.get(&p.msg) {
            Some(m) => m.tg > 0 && !m.frozen.is_empty() && m.sent_hash == fnv(&m.frozen),
            None => false,
        })
    }

    pub fn sent(&mut self, msg: u64, tg: i64, text: &str, now: u64) {
        if let Some(m) = self.msgs.get_mut(&msg) {
            m.tg = tg;
            m.sent_hash = fnv(text);
            m.last_edit = now;
            self.dirty = true;
        }
    }

    pub fn edited(&mut self, msg: u64, text: &str, now: u64) {
        if let Some(m) = self.msgs.get_mut(&msg) {
            m.sent_hash = fnv(text);
            m.last_edit = now;
            self.dirty = true;
        }
    }

    pub fn reply_done(&mut self, ping: u64) {
        self.pings.retain(|p| p.id != ping);
        self.dirty = true;
    }

    /// Telegram refused for good (a 4xx that retrying cannot fix).
    pub fn give_up(&mut self, msg: u64, was_send: bool, text: &str) {
        if let Some(m) = self.msgs.get_mut(&msg) {
            if was_send {
                m.tg = -1;
            } else {
                m.sent_hash = fnv(text);
            }
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conf::parse;

    fn cfg(extra: &str) -> Config {
        let text = format!(
            "hold = 20s\nflap_count = 3\nflap_window = 30m\nflap_quiet = 15m\nedit_spacing = 2s\nresolve_ping = true\n{}",
            extra
        );
        parse(&text).unwrap()
    }

    fn ev(up: bool, group: &str, name: &str) -> Event {
        Event {
            triggered: !up,
            group: group.to_string(),
            name: name.to_string(),
            url: String::new(),
            errors: "boom <1>".to_string(),
        }
    }

    fn drain(s: &mut State, now: u64, c: &Config) -> Vec<String> {
        let mut out = Vec::new();
        let mut t = now;
        while let Some(a) = s.next_action(t, c) {
            match a {
                Action::Send { msg, text } => {
                    out.push(format!("send {}", text.lines().next().unwrap()));
                    s.sent(msg, 100 + msg as i64, &text, t);
                }
                Action::Edit { msg, text, .. } => {
                    out.push(format!("edit {}", text.lines().next().unwrap()));
                    s.edited(msg, &text, t);
                }
                Action::Reply { ping, text, .. } => {
                    out.push(format!("reply {}", text));
                    s.reply_done(ping);
                }
            }
            t += 0; // spacing is checked by the caller advancing time
        }
        out
    }

    #[test]
    fn single_failure_then_recovery() {
        let c = cfg("");
        let mut s = State::new();
        s.event(&ev(false, "Web", "blog"), 1000, &c);
        s.tick(1010, &c);
        assert!(drain(&mut s, 1010, &c).is_empty(), "held during hold");
        s.tick(1021, &c);
        let o = drain(&mut s, 1021, &c);
        assert_eq!(o.len(), 1);
        assert!(o[0].starts_with("send \u{1f534}"));
        s.event(&ev(true, "Web", "blog"), 1300, &c);
        let o = drain(&mut s, 1300, &c);
        assert!(o[0].starts_with("edit \u{2705}"), "{:?}", o);
        assert!(o[1].starts_with("reply"), "{:?}", o);
        assert!(s.incidents.is_empty());
    }

    #[test]
    fn recovery_within_hold_is_silent() {
        let c = cfg("");
        let mut s = State::new();
        s.event(&ev(false, "Web", "blog"), 1000, &c);
        s.event(&ev(true, "Web", "blog"), 1005, &c);
        s.tick(1100, &c);
        assert!(drain(&mut s, 1100, &c).is_empty());
        assert!(s.incidents.is_empty() && s.msgs.is_empty());
    }

    #[test]
    fn duplicate_and_orphan_resolve() {
        let c = cfg("");
        let mut s = State::new();
        s.event(&ev(true, "Web", "blog"), 1000, &c); // RESOLVED with nothing open
        assert!(s.incidents.is_empty());
        s.event(&ev(false, "Web", "blog"), 1000, &c);
        s.event(&ev(false, "Web", "blog"), 1001, &c);
        assert_eq!(s.incidents.len(), 1);
        assert_eq!(s.msgs.len(), 1);
    }

    #[test]
    fn storm_groups_under_the_root() {
        let c = cfg("depends Web/* -> Core/ingress\n");
        let mut s = State::new();
        s.event(&ev(false, "Web", "a"), 1000, &c);
        s.event(&ev(false, "Web", "b"), 1002, &c);
        s.event(&ev(false, "Core", "ingress"), 1005, &c);
        s.tick(1030, &c);
        let o = drain(&mut s, 1030, &c);
        assert_eq!(o.len(), 1, "{:?}", o);
        let m = s.msgs.values().next().unwrap();
        let text = s.desired(m).unwrap();
        assert!(text.contains("Core/ingress") && text.contains("Impacted (2)"), "{}", text);
    }

    #[test]
    fn late_cause_supersedes_the_first_message() {
        let c = cfg("depends Web/* -> Core/ingress\n");
        let mut s = State::new();
        s.event(&ev(false, "Web", "a"), 1000, &c);
        s.tick(1021, &c);
        assert_eq!(drain(&mut s, 1021, &c).len(), 1);
        s.event(&ev(false, "Core", "ingress"), 1040, &c);
        s.tick(1061, &c);
        let o = drain(&mut s, 1061, &c);
        assert_eq!(o.len(), 2, "{:?}", o);
        assert!(o.iter().any(|l| l.contains("is now tracked under")), "{:?}", o);
    }

    #[test]
    fn root_recovers_before_children() {
        let c = cfg("depends Web/* -> Core/ingress\n");
        let mut s = State::new();
        s.event(&ev(false, "Web", "a"), 1000, &c);
        s.event(&ev(false, "Core", "ingress"), 1001, &c);
        s.tick(1030, &c);
        drain(&mut s, 1030, &c);
        s.event(&ev(true, "Core", "ingress"), 1100, &c);
        // `a` is still down: it must get a message of its own, the old one is closed.
        let o = drain(&mut s, 1100, &c);
        assert!(o.iter().any(|l| l.starts_with("send")), "{:?}", o);
    }

    #[test]
    fn flapping_collapses_into_one_message() {
        let c = cfg("");
        let mut s = State::new();
        let mut t = 1000;
        for _ in 0..4 {
            s.event(&ev(false, "Web", "blog"), t, &c);
            t += 30;
            s.tick(t, &c);
            s.event(&ev(true, "Web", "blog"), t, &c);
            t += 30;
        }
        let flaps: Vec<&Msg> = s.msgs.values().filter(|m| m.kind == Kind::Flap).collect();
        assert_eq!(flaps.len(), 1);
        s.tick(t + 16 * 60, &c);
        assert!(!s.flaps.get("Web/blog").map(|f| f.flapping).unwrap_or(false));
    }

    #[test]
    fn telegram_down_converges_without_duplicates() {
        let c = cfg("");
        let mut s = State::new();
        s.event(&ev(false, "Web", "blog"), 1000, &c);
        s.tick(1030, &c);
        // Telegram unreachable: nothing acknowledged, same action offered again.
        assert!(matches!(s.next_action(1030, &c), Some(Action::Send { .. })));
        assert!(matches!(s.next_action(1090, &c), Some(Action::Send { .. })));
        s.event(&ev(true, "Web", "blog"), 1100, &c);
        // Still unsent: the only message to send is the final one.
        let o = drain(&mut s, 1100, &c);
        assert_eq!(o.len() >= 1, true);
        assert!(o[0].starts_with("send \u{2705}"), "{:?}", o);
    }
}
