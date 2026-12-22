use crate::domain::LogEntry;
use crate::domain::parser::parse_jsonl_str;
use crate::usecase::port::LogSource;

pub struct SampleLogSource;

impl LogSource for SampleLogSource {
    fn label(&self) -> String {
        "sample.jsonl (built-in)".to_string()
    }

    fn load_entries(&self) -> Result<Vec<LogEntry>, String> {
        Ok(parse_jsonl_str(sample_jsonl()))
    }
}

pub fn sample_jsonl() -> &'static str {
    r#"{"timestamp":"2026-12-22T04:01:10.102Z","level":"INFO","service":"api-gateway","message":"HTTP server listening on 0.0.0.0:8080","port":8080,"workers":8}
{"timestamp":"2026-12-22T04:01:11.420Z","level":"DEBUG","service":"auth-worker","message":"JWKS cache refreshed","keys":3,"ttl_sec":3600}
{"timestamp":"2026-12-22T04:01:12.019Z","level":"INFO","service":"checkout","message":"Order created","order_id":"ord_9f82a","amount_jpy":12800,"region":"ap-northeast-1"}
{"timestamp":"2026-12-22T04:01:13.884Z","level":"WARN","service":"db-pool","message":"Connection pool nearing saturation","active":46,"max":50,"wait_ms":142}
{"timestamp":"2026-12-22T04:01:14.211Z","level":"ERROR","service":"payment-stripe","message":"Upstream gateway timeout after 3 retries","order_id":"ord_9f82a","status":504,"latency_ms":9012,"retryable":true}
{"timestamp":"2026-12-22T04:01:14.990Z","level":"INFO","service":"agent-runner","message":"Tool call completed","tool":"cargo_test","duration_ms":1840,"passed":24}
{"timestamp":"2026-12-22T04:01:15.302Z","level":40,"service":"pino-edge","message":"Rate limit threshold reached for tenant","tenant":"acme-jp","rpm":980}
{"timestamp":"2026-12-22T04:01:16.005Z","level":50,"service":"pino-edge","message":"Redis replica read failed; falling back to primary","shard":"ap-1","err_code":"ECONNRESET"}
{"timestamp":"2026-12-22T04:01:16.512Z","level":"DEBUG","service":"scheduler","message":"Enqueued nightly compaction job","job_id":"cmp_20261222","partitions":12}
this line is malformed raw output from stderr (not valid json)
{"timestamp":"2026-12-22T04:01:17.880Z","level":"INFO","service":"api-gateway","message":"Health check passed","status":200,"latency_ms":2}
{"timestamp":"2026-12-22T04:01:18.410Z","level":"ERROR","service":"checkout","message":"Failed to commit inventory reservation","order_id":"ord_9f82b","sku":"SKU-4410","reason":"insufficient_stock"}"#
}
