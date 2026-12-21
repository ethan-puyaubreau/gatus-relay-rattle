// relay.conf: tuning knobs and the dependency graph.
//
//   hold = 20s                       # settings, one per line
//   depends Group/* -> Group/name    # child (exact key or Group/*) -> parent (exact key)
//   independent Group/name           # never has a parent
//
// Keys are "<group>/<name>" exactly as Gatus reports them; spaces are allowed.

use std::collections::{BTreeMap, BTreeSet};

pub struct Settings {
    pub hold: u64,
    pub flap_count: usize,
    pub flap_window: u64,
    pub flap_quiet: u64,
    pub edit_spacing: u64,
    pub resolve_ping: bool,
}

pub struct Deps {
    rules: Vec<(String, String)>,
    independent: BTreeSet<String>,
}

pub struct Config {
    pub settings: Settings,
    pub deps: Deps,
}

fn matches(pattern: &str, key: &str) -> bool {
    if let Some(group) = pattern.strip_suffix("/*") {
        key.starts_with(group) && key[group.len()..].starts_with('/')
    } else {
        pattern == key
    }
}

impl Deps {
    pub fn parents(&self, key: &str) -> Vec<String> {
        if self.independent.contains(key) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (child, parent) in &self.rules {
            if parent != key && matches(child, key) && !out.contains(parent) {
                out.push(parent.clone());
            }
        }
        out
    }

    /// All transitive ancestors of `key` (never includes `key` itself).
    pub fn ancestors(&self, key: &str) -> BTreeSet<String> {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut stack = self.parents(key);
        while let Some(k) = stack.pop() {
            if k == key || !seen.insert(k.clone()) {
                continue;
            }
            for p in self.parents(&k) {
                stack.push(p);
            }
        }
        seen
    }

    /// Every literal key mentioned by a rule, for validation and warnings.
    fn literals(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for (c, p) in &self.rules {
            if !c.ends_with("/*") {
                out.insert(c.clone());
            }
            out.insert(p.clone());
        }
        for k in &self.independent {
            out.insert(k.clone());
        }
        out
    }

    /// Err(key) if some literal key is its own ancestor.
    fn find_cycle(&self) -> Option<String> {
        let lits = self.literals();
        let mut nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for k in &lits {
            nodes.insert(k.clone(), self.parents(k));
        }
        // 0 = unvisited, 1 = on the stack, 2 = done
        let mut mark: BTreeMap<String, u8> = BTreeMap::new();
        for start in lits.iter() {
            if let Some(k) = self.visit(start, &nodes, &mut mark) {
                return Some(k);
            }
        }
        None
    }

    fn visit(
        &self,
        k: &str,
        nodes: &BTreeMap<String, Vec<String>>,
        mark: &mut BTreeMap<String, u8>,
    ) -> Option<String> {
        match mark.get(k) {
            Some(2) => return None,
            Some(1) => return Some(k.to_string()),
            _ => {}
        }
        mark.insert(k.to_string(), 1);
        let ps = match nodes.get(k) {
            Some(p) => p.clone(),
            None => self.parents(k),
        };
        for p in ps {
            if let Some(c) = self.visit(&p, nodes, mark) {
                return Some(c);
            }
        }
        mark.insert(k.to_string(), 2);
        None
    }
}

pub fn duration(text: &str) -> Result<u64, String> {
    let t = text.trim();
    if t.len() < 2 {
        return Err(format!("bad duration '{}'", t));
    }
    let (num, unit) = t.split_at(t.len() - 1);
    let n: u64 = num.parse().map_err(|_| format!("bad duration '{}'", t))?;
    match unit {
        "s" => Ok(n),
        "m" => Ok(n * 60),
        "h" => Ok(n * 3600),
        _ => Err(format!("bad duration unit in '{}'", t)),
    }
}

pub fn parse(text: &str) -> Result<Config, String> {
    let mut s = Settings {
        hold: 20,
        flap_count: 3,
        flap_window: 1800,
        flap_quiet: 900,
        edit_spacing: 2,
        resolve_ping: true,
    };
    let mut deps = Deps { rules: Vec::new(), independent: BTreeSet::new() };
    for (n, raw) in text.lines().enumerate() {
        let line = match raw.find('#') {
            Some(i) => &raw[..i],
            None => raw,
        }
        .trim();
        if line.is_empty() {
            continue;
        }
        let at = |m: String| format!("relay.conf line {}: {}", n + 1, m);
        if let Some(rest) = line.strip_prefix("depends ") {
            let (child, parent) = rest
                .split_once(" -> ")
                .ok_or_else(|| at("expected 'depends <child> -> <parent>'".to_string()))?;
            let (child, parent) = (child.trim(), parent.trim());
            if child.is_empty() || parent.is_empty() || parent.ends_with("/*") {
                return Err(at("empty side, or a pattern used as parent".to_string()));
            }
            deps.rules.push((child.to_string(), parent.to_string()));
        } else if let Some(rest) = line.strip_prefix("independent ") {
            deps.independent.insert(rest.trim().to_string());
        } else if let Some((k, v)) = line.split_once('=') {
            let (k, v) = (k.trim(), v.trim());
            match k {
                "hold" => s.hold = duration(v).map_err(at)?,
                "flap_window" => s.flap_window = duration(v).map_err(at)?,
                "flap_quiet" => s.flap_quiet = duration(v).map_err(at)?,
                "edit_spacing" => s.edit_spacing = duration(v).map_err(at)?,
                "flap_count" => {
                    s.flap_count = v.parse().map_err(|_| at(format!("bad number '{}'", v)))?
                }
                "resolve_ping" => {
                    s.resolve_ping = match v {
                        "true" => true,
                        "false" => false,
                        _ => return Err(at(format!("expected true or false, got '{}'", v))),
                    }
                }
                _ => return Err(at(format!("unknown setting '{}'", k))),
            }
        } else {
            return Err(at(format!("cannot parse '{}'", line)));
        }
    }
    if let Some(k) = deps.find_cycle() {
        return Err(format!("relay.conf: dependency cycle through '{}'", k));
    }
    Ok(Config { settings: s, deps })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_resolves_ancestors() {
        let c = parse(
            "hold = 5s\nflap_count=4\n# c\ndepends Core & Infra/* -> Core & Infra/ingress  # trailing\n\
             depends Apps/blog -> Core & Infra/sso\ndepends Core & Infra/sso -> Core & Infra/ingress\n\
             independent Misc/ping\n",
        )
        .unwrap();
        assert_eq!(c.settings.hold, 5);
        assert_eq!(c.settings.flap_count, 4);
        let a = c.deps.ancestors("Apps/blog");
        assert!(a.contains("Core & Infra/sso") && a.contains("Core & Infra/ingress"));
        assert!(c.deps.ancestors("Core & Infra/ingress").is_empty());
        assert!(c.deps.ancestors("Misc/ping").is_empty());
    }

    #[test]
    fn rejects_cycles_and_garbage() {
        assert!(parse("depends A/x -> B/y\ndepends B/y -> A/x\n").is_err());
        assert!(parse("depends A/* -> B/y\ndepends B/y -> A/x\ndepends A/x -> B/y\n").is_err());
        assert!(parse("hold = soon\n").is_err());
        assert!(parse("nonsense\n").is_err());
        assert!(parse("depends A/x -> B/*\n").is_err());
    }

    #[test]
    fn pattern_never_matches_its_own_parent() {
        let c = parse("depends Core/* -> Core/ingress\n").unwrap();
        assert!(c.deps.parents("Core/ingress").is_empty());
        assert_eq!(c.deps.parents("Core/sso"), vec!["Core/ingress".to_string()]);
    }
}
