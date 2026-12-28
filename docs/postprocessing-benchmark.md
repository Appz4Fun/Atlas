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

## Large queue claim benchmark

Set `ATLAS_PG_TEST_URL` to an isolated, disposable PostgreSQL 18 database
with space for several million releases and their indexes. Run the following
command on an otherwise idle host.

```sh
cargo test --release --locked --lib native_large_claim_throughput -- --ignored --nocapture --test-threads=1
```

The fixture starts with 5.2 million DB entries and 356,000 state rows, of
which 217,000 need NET work. It includes 20,000 overlapping release IDs and
active leases in each lane. The test prints execution plans with buffer counts
for the actual locking queries, then alternates the original and optimized
queries in three pairs (AB, BA, AB). Each trial restores touched rows before
the next run. Cache contents and dead tuples can vary between trials.

Four DB workers claim batches of eight and two NET workers claim one at a
time through the same owner. An independent connection admits eight existing
releases every 100 ms for ten seconds. Workers finish outstanding claims at
the end of that window. DB outcomes preserve existing NET demand and request
NET work for one in twenty other IDs. Claims, NET starts and settlements run
against PostgreSQL. The test checks for duplicate settlements within each
lane, verifies receipt counts and reconciles both queue depths.

Compare the median and spread of settlements per second, claim p50 and p95
per call, cumulative admission time and queue depth changes. Negative deltas
indicate backlog reduction. These rates measure queue capacity with synthetic
outcomes. They exclude catalogue ingestion, stage computation and provider
traffic. Use the full pipeline benchmark and live observations to assess
sustained processing capacity.

## Concurrent DB and NET processing

Use the same disposable PostgreSQL 18 setup as above with room for seven
million releases plus indexes, queues and WAL. Copy the test modules, fixture
changes and test-only linker module registration to the baseline. Alternate
revisions on one host with the same build profile and database settings.

```sh
cargo test --release --locked --lib native_load_throughput -- --ignored --nocapture --test-threads=1
ATLAS_BENCH_NET_WORKERS=6 cargo test --release --locked --lib native_load_throughput -- --ignored --nocapture --test-threads=1
```

Require one passing test and one JSON report per command. Set
`ATLAS_BENCH_SMALL=1` for a ten-second smoke test with reduced queues.
Use full runs for performance comparisons.

- Four DB workers and either two NET workers at 120 requests per minute or
  six at 300 share a native owner. Remux scheduling is active. Before timing,
  DB workers' processing path creates 256 NET candidates. The test adds
  6,000 real DB candidates and pads the middle of the queues with 6.7 million
  DB and 270,000 NET entries including sparse leases. Padding has no recovery
  priority. Any processing of padding invalidates the run.
- For 30 seconds the release writer targets 100 releases every two seconds.
  Backdated timestamps allow immediate processing. One in fifty includes an
  opaque file and PAR2 metadata. Large sizes are header values. In parallel
  the linker stages 950 retained tokens per 9,500 generated headers at a target
  of one page per 350 ms.
- Foreground XOVER tasks saturate two loopback providers sharing their
  connection pools with BODY requests. The providers have six and four
  connections and XOVER delays of 150 and 30 ms respectively. Both serve
  small yEnc PAR2 packets with a 150 ms BODY delay. Every seventeenth ID is
  missing on both. The overview, linker and release streams are independent.
  This measures shared resource contention and excludes live provider
  variability, bulk media transfers and external enrichment.

Compare rates using elapsed time including worker shutdown. Check DB removals
against distinct committed receipts, categories and recovery processing.
NET settlements can include retries. Count PAR2 outcomes only for releases
with a committed NET operation, since DB visits can also set completion bits.
Compare both queue depth changes, sealed PAR2 inventories and bodies served
alongside settlement throughput.
A falling backlog requires final pending counts below initial counts while
sustaining admission, staging and overview rates. Inspect XOVER errors,
connection refusals, cumulative save time and p95 ingest owner wait when
comparing revisions. The short window and synthetic mix cannot establish
sustained production capacity.
