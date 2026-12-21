// Turns src/lib.rt into plain Rust for Cargo: it drops `ghost`, `requires` and `ensures` clauses and the
// marks that only Rattle knows. Those are each on one line, and anything else that Rust can't read fails
// to compile, so nothing is lost silently.
use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=src/lib.rt");
    let source = fs::read_to_string("src/lib.rt").unwrap();
    let mut out = String::new();
    for line in source.lines() {
        let t = line.trim_start();
        let clause = ["ghost {", "requires ", "ensures "].iter().any(|word| t.starts_with(word));
        if clause || t == "#[total]" || t.starts_with("#[keyed_by(") || t.starts_with("//!") {
            continue;
        }
        // In Rattle a type says that it may go out of scope. In Rust they all may.
        out.push_str(&line.replace("(Drop, ", "(").replace(" + Drop", "").replace(": Drop", ""));
        out.push('\n');
    }
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("ledger.rs"), out).unwrap();
}
