//! usage: poll-probe <db> [iterations] — times one live poll's reads per live tab.
use std::{collections::BTreeMap, hint::black_box, time::Instant};
use strate_core::{probe, store::Store, store::views};

type Samples = BTreeMap<String, Vec<f64>>;

fn timed<T>(out: &mut Samples, name: &str, f: impl FnOnce() -> T) -> T {
    probe::take();
    let start = Instant::now();
    let v = f();
    out.entry(name.into()).or_default().push(start.elapsed().as_secs_f64() * 1e3);
    let mut parts: BTreeMap<&str, f64> = BTreeMap::new();
    for (n, d) in probe::take() {
        *parts.entry(n).or_default() += d.as_secs_f64() * 1e3;
    }
    for (n, ms) in parts {
        out.entry(format!("{name} . {n}")).or_default().push(ms);
    }
    v
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: usize = args.get(2).map_or(200, |a| a.parse().expect("iterations"));
    let conn = Store::open_reader(&args[1]).expect("open");
    let start = Instant::now();
    let tabs = views::tabs(&conn).expect("tabs");
    println!("first tabs() on the connection: {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
    let live: Vec<_> = tabs.iter().filter(|t| t.live && t.director.is_none() && !t.cloud).collect();
    println!("tabs={} strip tabs={}", tabs.len(), live.len());
    for tab in &live {
        let mut s = Samples::new();
        let mut shape = (0, 0, 0, 0);
        for i in 0..n + 5 {
            if i == 5 {
                s.clear();
            }
            // TXN=1: one read transaction round the whole poll (an experiment, not what strate does).
            if std::env::var_os("TXN").is_some() {
                conn.execute_batch("BEGIN").unwrap();
            }
            let t = timed(&mut s, "1 tabs", || views::tabs(&conn).unwrap());
            let w = timed(&mut s, "2 needs_you", || views::needs_you(&conn).unwrap());
            let g = timed(&mut s, "3 live_graph", || views::live_graph(&conn, tab.id).unwrap());
            let json = timed(&mut s, "4 serialize all three", || {
                [serde_json::to_string(&t).unwrap(), serde_json::to_string(&w).unwrap(), serde_json::to_string(&g).unwrap()]
            });
            black_box(timed(&mut s, "x spend_today (edge-deck)", || views::spend_today(&conn, 1_798_650_000_000).unwrap()));
            let total: f64 = ["1 tabs", "2 needs_you", "3 live_graph", "4 serialize all three"].iter().map(|k| *s[*k].last().unwrap()).sum();
            s.entry("0 POLL (1-4)".into()).or_default().push(total);
            if !conn.is_autocommit() {
                conn.execute_batch("COMMIT").unwrap();
            }
            let g = g.as_ref().unwrap();
            shape = (g.agents.len(), g.edges.len(), json.iter().map(String::len).sum::<usize>(), w.len());
        }
        println!("\n## tab {}: drawn agents={} edges={} payload={} B needs_you={}", tab.id, shape.0, shape.1, shape.2, shape.3);
        println!("{:<52} {:>9} {:>9}", "read (ms)", "median", "p95");
        for (k, v) in &mut s {
            println!("{k:<52} {:>9.3} {:>9.3}", pct(v, 0.5), pct(v, 0.95));
        }
    }
}
