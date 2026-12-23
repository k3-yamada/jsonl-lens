use std::fmt::Write as _;
use std::time::Instant;

use jsonl_lens::domain::parser::parse_jsonl_bytes;
use jsonl_lens::usecase::session::LogSession;

fn generate_synthetic_jsonl(lines: usize) -> Vec<u8> {
    let mut out = String::with_capacity(lines * 200);
    let services = [
        "api-gateway",
        "checkout",
        "payment-stripe",
        "auth-worker",
        "pino-edge",
    ];
    let regions = ["ap-northeast-1", "us-east-1", "eu-west-1"];
    let levels = ["INFO", "INFO", "DEBUG", "WARN", "ERROR"];

    for i in 0..lines {
        let svc = services[i % services.len()];
        let reg = regions[i % regions.len()];
        let lvl = levels[i % levels.len()];
        let latency = (i % 1000) + 1;
        let status = if lvl == "ERROR" { 504 } else { 200 };
        let _ = writeln!(
            out,
            r#"{{"timestamp":"2026-12-22T04:{:02}:{:02}.{:03}Z","level":"{lvl}","service":"{svc}","message":"Request handled for order ord_{i}","order_id":"ord_{i}","region":"{reg}","status":{status},"latency_ms":{latency}}}"#,
            (i / 60_000) % 60,
            (i / 1_000) % 60,
            i % 1_000,
        );
    }
    out.into_bytes()
}

fn current_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse::<u64>().ok();
        }
    }
    None
}

fn main() {
    let lines: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(500_000);

    let input = generate_synthetic_jsonl(lines);
    let input_mib = input.len() as f64 / (1024.0 * 1024.0);
    println!("Input: {lines} lines ({input_mib:.1} MiB)");

    let rss_before = current_rss_kib();
    let parse_start = Instant::now();
    let entries = parse_jsonl_bytes(&input);
    let parse_elapsed = parse_start.elapsed();
    let rss_after = current_rss_kib();

    // Drop raw input buffer before measuring session search to reflect retained entries.
    drop(input);

    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let delta_mib = after.saturating_sub(before) as f64 / 1024.0;
        let ratio = delta_mib / input_mib;
        println!(
            "Parse: {:.2}s | RSS delta: {delta_mib:.1} MiB ({ratio:.2}x input) | entries: {}",
            parse_elapsed.as_secs_f64(),
            entries.len()
        );
    } else {
        println!(
            "Parse: {:.2}s | entries: {}",
            parse_elapsed.as_secs_f64(),
            entries.len()
        );
    }

    let mut session = LogSession::from_entries(entries);
    for query in ["zzz", "latency_ms:500", "service:checkout region:ap"] {
        let start = Instant::now();
        session.set_query(query);
        let elapsed = start.elapsed();
        println!(
            "Search `{query}`: {:.1}ms (matched {})",
            elapsed.as_secs_f64() * 1000.0,
            session.filtered_len()
        );
    }
}
