// State file: line-oriented text, tab-separated, versioned, replaced atomically.

use crate::core::{Detail, Flap, Incident, Kind, Msg, Ping, State};
use ledger::Phase;
use std::fs;
use std::io::Write;

fn esc(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\t' => o.push_str("\\t"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            _ => o.push(c),
        }
    }
    o
}

fn unesc(s: &str) -> String {
    let mut o = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('t') => o.push('\t'),
            Some('n') => o.push('\n'),
            Some('r') => o.push('\r'),
            Some(x) => o.push(x),
            None => {}
        }
    }
    o
}

fn st(s: Phase) -> &'static str {
    match s {
        Phase::Pending => "pending",
        Phase::Active => "active",
        Phase::Resolved => "resolved",
    }
}

pub fn serialize(s: &State) -> String {
    let mut o = String::from("v1\n");
    o.push_str(&format!("next\t{}\n", s.next_id));
    for m in s.msgs.values() {
        o.push_str(&format!(
            "msg\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            m.id,
            if m.kind == Kind::Flap { "flap" } else { "incident" },
            esc(&m.root),
            m.tg,
            m.sent_hash,
            m.created,
            m.last_edit,
            m.closed_at,
            esc(&m.frozen)
        ));
    }
    for i in s.incidents.values() {
        o.push_str(&format!(
            "inc\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            esc(&i.detail.key),
            st(i.phase),
            i.opened_at,
            i.resolved_at,
            i.msg,
            i.own_msg,
            esc(&i.detail.url),
            esc(&i.detail.errors)
        ));
    }
    for f in s.flaps.values() {
        let opens: Vec<String> = f.opens.iter().map(|t| t.to_string()).collect();
        o.push_str(&format!(
            "flap\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            esc(&f.key),
            f.flapping as u8,
            f.down as u8,
            f.count,
            f.last_event,
            f.msg,
            opens.join(",")
        ));
    }
    for p in &s.pings {
        o.push_str(&format!("ping\t{}\t{}\t{}\n", p.id, p.msg, esc(&p.text)));
    }
    o
}

fn num<T: std::str::FromStr>(s: &str) -> Result<T, String> {
    s.parse().map_err(|_| format!("bad number '{}'", s))
}

pub fn parse(text: &str) -> Result<State, String> {
    let mut lines = text.lines();
    if lines.next() != Some("v1") {
        return Err("not a v1 state file".to_string());
    }
    let mut s = State::new();
    for line in lines {
        let f: Vec<&str> = line.split('\t').collect();
        match (f[0], f.len()) {
            ("next", 2) => s.next_id = num(f[1])?,
            ("msg", 10) => {
                let id: u64 = num(f[1])?;
                s.msgs.insert(
                    id,
                    Msg {
                        id,
                        kind: if f[2] == "flap" { Kind::Flap } else { Kind::Incident },
                        root: unesc(f[3]),
                        tg: num(f[4])?,
                        sent_hash: num(f[5])?,
                        created: num(f[6])?,
                        last_edit: num(f[7])?,
                        closed_at: num(f[8])?,
                        frozen: unesc(f[9]),
                    },
                );
            }
            ("inc", 9) => {
                let key = unesc(f[1]);
                let phase = match f[2] {
                    "pending" => Phase::Pending,
                    "active" => Phase::Active,
                    "resolved" => Phase::Resolved,
                    x => return Err(format!("bad incident state '{}'", x)),
                };
                s.incidents.restore(
                    key.clone(),
                    Incident {
                        detail: Detail { key, url: unesc(f[7]), errors: unesc(f[8]) },
                        phase,
                        opened_at: num(f[3])?,
                        resolved_at: num(f[4])?,
                        msg: num(f[5])?,
                        own_msg: num(f[6])?,
                    },
                );
            }
            ("flap", 8) => {
                let key = unesc(f[1]);
                let mut opens = Vec::new();
                for t in f[7].split(',').filter(|x| !x.is_empty()) {
                    opens.push(num(t)?);
                }
                s.flaps.insert(
                    key.clone(),
                    Flap {
                        key,
                        flapping: f[2] == "1",
                        down: f[3] == "1",
                        count: num(f[4])?,
                        last_event: num(f[5])?,
                        msg: num(f[6])?,
                        opens,
                    },
                );
            }
            ("ping", 4) => s.pings.push(Ping { id: num(f[1])?, msg: num(f[2])?, text: unesc(f[3]) }),
            _ => return Err(format!("unrecognised line '{}'", line)),
        }
    }
    Ok(s)
}

/// Write `dir/state` atomically: temp file, fsync, rename, fsync the directory.
pub fn save(dir: &str, s: &State) -> Result<(), String> {
    let tmp = format!("{}/state.tmp", dir);
    let dst = format!("{}/state", dir);
    let mut f = fs::File::create(&tmp).map_err(|e| format!("create {}: {}", tmp, e))?;
    f.write_all(serialize(s).as_bytes()).map_err(|e| format!("write: {}", e))?;
    f.sync_all().map_err(|e| format!("fsync: {}", e))?;
    drop(f);
    fs::rename(&tmp, &dst).map_err(|e| format!("rename: {}", e))?;
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Load `dir/state`. A missing file is an empty state; a corrupt one is set aside.
pub fn load(dir: &str) -> State {
    let path = format!("{}/state", dir);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return State::new(),
    };
    match parse(&text) {
        Ok(s) => s,
        Err(e) => {
            let aside = format!("{}.corrupt-{}", path, crate::unix_now());
            let _ = fs::rename(&path, &aside);
            eprintln!("WARN state file unreadable ({}); moved to {}, starting empty", e, aside);
            State::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut s = State::new();
        s.next_id = 9;
        s.msgs.insert(
            3,
            Msg {
                id: 3,
                kind: Kind::Incident,
                root: "A/b c".into(),
                tg: 77,
                sent_hash: 12345,
                created: 1,
                last_edit: 2,
                closed_at: 0,
                frozen: "x\ty\nz\\".into(),
            },
        );
        s.incidents.restore(
            "A/b c".into(),
            Incident {
                detail: Detail { key: "A/b c".into(), url: "http://u".into(), errors: "e\n2".into() },
                phase: Phase::Active,
                opened_at: 5,
                resolved_at: 0,
                msg: 3,
                own_msg: 3,
            },
        );
        s.flaps.insert(
            "A/b c".into(),
            Flap { key: "A/b c".into(), flapping: true, down: false, count: 4, last_event: 9, opens: vec![1, 2], msg: 3 },
        );
        s.pings.push(Ping { id: 4, msg: 3, text: "t\tu".into() });
        let back = parse(&serialize(&s)).unwrap();
        assert!(back.incidents == s.incidents && back.next_id == s.next_id);
        assert_eq!((back.msgs, back.flaps, back.pings), (s.msgs, s.flaps, s.pings));
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(parse("v2\n").is_err());
        assert!(parse("v1\nwhat\n").is_err());
    }
}
