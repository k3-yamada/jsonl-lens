use std::fmt::Write as _;
use std::time::Instant;

use jsonl_lens::domain::parser::parse_jsonl_bytes;
use jsonl_lens::usecase::session::{LogSession, PreparedEntries};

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
    for query in [
        "zzz",
        "latency_ms:500",
        "service:checkout region:ap",
        "localhost:8080",
    ] {
        let start = Instant::now();
        session.set_query(query);
        let elapsed = start.elapsed();
        println!(
            "Search `{query}`: {:.1}ms (matched {})",
            elapsed.as_secs_f64() * 1000.0,
            session.filtered_len()
        );
    }

    session.reset_filters();
    let batch_bytes = generate_synthetic_jsonl(20);
    let batch_normal = parse_jsonl_bytes(&batch_bytes);
    let t0 = Instant::now();
    session.append_entries(batch_normal, true);
    println!(
        "Append 20 lines (normal): {:.3}ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );

    // Hold a background search snapshot while appending 20 lines
    let _snap = session.snapshot_for_search();
    let batch_overlap = parse_jsonl_bytes(&batch_bytes);
    let t1 = Instant::now();
    session.append_entries_with_search_state(batch_overlap, true, true);
    println!(
        "Append 20 lines (overlapping background search): {:.3}ms",
        t1.elapsed().as_secs_f64() * 1000.0
    );
    drop(_snap);

    // Trigger cap eviction at current size (evict_slack = 4,096 for large caps)
    let cap = session.total_len();
    let mut capped = LogSession::new().with_max_entries(cap);
    capped.replace_entries(parse_jsonl_bytes(&generate_synthetic_jsonl(cap)));
    let slack = if cap >= 4_096 { 4_096 } else { 0 };
    if slack > 0 {
        capped.append_entries(parse_jsonl_bytes(&generate_synthetic_jsonl(slack)), true);
    }
    let batch_evict = parse_jsonl_bytes(&batch_bytes);
    let t2 = Instant::now();
    capped.append_entries(batch_evict, true);
    println!(
        "Append 20 lines (triggering cap eviction of ~{} lines): {:.3}ms (dropped {})",
        slack + 20,
        t2.elapsed().as_secs_f64() * 1000.0,
        capped.dropped_count()
    );

    // Measure UI-thread reload swap time with an active complex filter (Issue #37.1).
    let reload_prepared =
        PreparedEntries::from_vec(parse_jsonl_bytes(&generate_synthetic_jsonl(lines)));
    capped.set_query_state("Request handled order -zzz");
    let t3 = Instant::now();
    let displaced = capped.replace_prepared_entries_without_filter(reload_prepared);
    let swap_ms = t3.elapsed().as_secs_f64() * 1000.0;
    println!("Reload swap UI-thread ({lines} lines, active filter): {swap_ms:.3}ms");
    drop(displaced);
}
