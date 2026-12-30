//! usage: first-read <claude-config-dir> <db> — the engine's first read with no reader; prints db and -wal sizes.
use std::time::{Duration, Instant};
use strate_core::engine::{Config, Engine};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let engine = Engine::start(Config::new((&args[1]).into(), (&args[2]).into()), || {}).expect("start");
    let start = Instant::now();
    let size = |p: String| std::fs::metadata(p).map_or(0, |m| m.len());
    let (mut last, mut same) = (0, 0);
    while same < 6 {
        std::thread::sleep(Duration::from_secs(5));
        let (db, wal) = (size(args[2].clone()), size(format!("{}-wal", args[2])));
        println!("{}s db={db} wal={wal}", start.elapsed().as_secs());
        same = if db == last { same + 1 } else { 0 };
        last = db;
    }
    engine.stop();
    println!("after stop wal={}", size(format!("{}-wal", args[2])));
}
