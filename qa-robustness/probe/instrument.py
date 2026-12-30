#!/usr/bin/env python3
"""Adds timers to a SCRATCH worktree of strate (never commit the result).
usage: instrument.py <worktree>"""
import pathlib, re, sys
src = pathlib.Path(sys.argv[1]) / "crates/strate-core/src"
(src / "probe.rs").write_text('''//! scratch-only timers
use std::{cell::RefCell, time::{Duration, Instant}};
thread_local! { pub static SPANS: RefCell<Vec<(&'static str, Duration)>> = const { RefCell::new(Vec::new()) }; }
pub struct T(&'static str, Instant);
impl T { pub fn new(n: &'static str) -> Self { T(n, Instant::now()) } }
impl Drop for T { fn drop(&mut self) { let d = self.1.elapsed(); SPANS.with(|s| s.borrow_mut().push((self.0, d))); } }
pub fn take() -> Vec<(&'static str, Duration)> { SPANS.with(|s| std::mem::take(&mut *s.borrow_mut())) }
''')
lib = src / "lib.rs"
lib.write_text(lib.read_text() + "\npub mod probe;\n")
views = src / "store/views.rs"
code, tests, rest = views.read_text().partition("#[cfg(test)]")
calls = {  # label: call text, wrapped wherever it is not the definition
    "listings": "listings(conn)", "chain_index": "chain_index(conn)",
    "tree": "tree(conn, &index, &listings)", "chain_costs": "chain_costs(conn, &index)",
    "names": "Names::load(conn)", "waits": "waits(conn, &index)",
    "tab_name": "tab_name(conn, link, &names)", "process_of(tab)": "process_of(conn, &link.session_id)",
    "cloud_tabs": "super::cloud::tabs(conn)", "session_totals": "session_totals(conn, &links)",
    "chain_agents": "chain_agents(conn, &shown.session_id, &listings, &names)",
    "chain_agents(unit)": "chain_agents(conn, &unit.link.session_id, &listings, &names)",
    "units": "units(&index, &tree, chain, &listings)", "spawn_parents": "spawn_parents(conn)",
    "idle_notices(inside chain_agents)": "idle_notices(conn, session_id)",
    "effective_charge": "effective_charge(conn, agent.id)",
    "process_of(graph)": "process_of(conn, &shown.session_id)",
}
for label, call in calls.items():
    pat = r"(?<!fn )(?<![\w:])" + re.escape(call)
    code, n = re.subn(pat, lambda m: '{ let _t = crate::probe::T::new("%s"); %s }' % (label, call), code)
    print(label, n)
views.write_text(code + tests + rest)
