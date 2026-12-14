//! Run with cargo run --release --example stats_bench -- <closed stats.db copy>
//! Prints timings and query results for local comparison. Keep the JSON private.
use hygger_presence_lib::stats::StatsStore;
use serde::Serialize;
use serde_json::{json, Value};
use std::time::Instant;

fn sample<T: Serialize>(name: &str, mut call: impl FnMut() -> T) -> Value {
    let result = call();
    let mut ms = Vec::new();
    for _ in 0..40 {
        let start = Instant::now();
        let data = call();
        ms.push(start.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(data);
    }
    json!({"name":name, "ms":ms, "result":result})
}

fn main() {
    let source = std::env::args_os().nth(1).expect("provide a closed database copy");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench.db");
    std::fs::copy(source, &path).unwrap();
    let s = StatsStore::open(path);
    assert!(s.is_open());
    let (a, b) = ("0001-01-01", "9999-12-31");
    let results = [
        sample("total", || s.total(a, b)),
        sample("by_day", || s.by_day(a, b)),
        sample("by_day_game", || s.by_day_game(a, b)),
        sample("by_month", || s.by_month(a, b)),
        sample("by_game", || s.by_game(a, b, 1000)),
        sample("sessions", || s.sessions(a, b, Some(100), None, None, 0)),
        sample("count_sessions", || s.count_sessions(a, b, None, None)),
        sample("first_day", || s.first_day()),
        sample("seconds_by_game", || s.seconds_by_game()),
    ];
    println!("{}", serde_json::to_string(&results).unwrap());
}
