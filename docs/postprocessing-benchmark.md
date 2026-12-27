# Measuring database post-processing under ingest load

Use this ignored library test to compare two revisions on the same Linux host. Apply only
the benchmark and its fixture changes to the baseline. Keep the Rust toolchain, build
profile, hardware, PostgreSQL settings, connection budget and other load fixed. Use
a disposable PostgreSQL 18 database with schema creation rights. Set `ATLAS_PG_TEST_URL`
privately and point `ATLAS_HOME` at a disposable directory.

```sh
cargo test --release --locked --lib native_db_throughput -- --ignored --nocapture --test-threads=1
```

Require one passing parent test and two JSON reports per run. Each child uses a fresh
schema and home, four database workers, production queue claims, database steps and
settlement. No NET worker runs. This measures database capacity and NET eligibility
only. The synthetic catalogue has no live provider, external service or populated
production cache.

## Input and timing

After 100 warmup releases drain, the release writer commits 500 tied backlog entries.
One in five gains its last part in a second save in that transaction. The timer starts
after commit. Another 1,000 releases arrive in batches of ten. The saturated case
writes continuously. The paced case targets ten every 200 ms for 20 seconds.
Input timestamps are backdated to make work immediately due. The mix includes
complete named releases, incomplete multipart files, opaque single segments and
large recovery candidates. Sizes are header metadata.

A test-only trigger records queue entry and deletion inside their respective
transactions. Latency includes time before the insert commits and ends at the delete
statement. It includes initial backlog formation. Apply this instrumentation equally
to both revisions. The throughput timer includes waiting for the queue to drain,
with a 10 ms polling interval. Each final deletion must match a distinct committed
operation receipt. Extra receipts count additional visits in this fixed workload,
which has no expiry or competing consumer.

## Reading the results

- Compare all 1,500 settlements, the final state checksum, incomplete and recovery
  counts, step outcomes, NET demand and NET readiness before comparing speed.
  Step counts can overlap. Inspect any mismatch.
- Check actual admissions per second and cumulative save time. At the end of ingest,
  compare pending count and queue slope against the initial 500. Oldest pending and
  ready ages use observed entry time. Ready age excludes leased or otherwise blocked
  rows and is zero if none qualify.
- Compare p50 and p95 latency and unique settlements per elapsed second. The paced
  rate includes idle time. Use saturation for capacity. Require sustained capacity
  above 50 per second, a stable or draining paced queue and no material ingest
  regression. To measure service during ingest alone, divide the initial backlog plus
  admissions minus pending entries by the measured ingest time. The target is 100 per second. Repeat with a longer stream for
  sustained-load investigations.
- Alternate revisions for at least three paired trials. Save raw reports privately
  and report medians and spread by case. For CPU time and peak RSS, use GNU
  `time -v` on the prebuilt test binary with the same filter and test flags.
  Measure PostgreSQL separately. When available, compare per-database
  `pg_stat_statements` counter deltas on an otherwise idle database for calls,
  execution time and block reads per settlement. Keep connection details and query
  text out of reports.
