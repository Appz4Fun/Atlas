# Network post-processing during indexing

A busy provider may have indexing requests waiting for every connection. Checking
only for spare connections made each background read wait up to 20 seconds before
joining the queue, even when connections were changing hands rapidly.

Atlas now gives indexing a 500 ms head start. During that time background reads
can borrow spare connections when nobody is waiting and more than a quarter of
the provider limit is free. After that grace period one background reader per
provider can join the regular FIFO connection queue. It holds its turn through
the transfer and releases it on success, failure or cancellation. No connection
is set aside. When several regular providers are busy, Atlas waits for the
first one to offer a turn and a connection permit. It cancels the other waits
before opening a socket or sending a request. Fallback providers remain last.
The grace period bounds the initial deferral only. Earlier requests, provider
response time, retries and outages still affect completion.

If several logins hit a provider limit at once, Atlas reduces the connection
count one permit at a time and keeps at least one permit available for recovery
after cooldown.

## Work per visit

A fresh NET visit can advance through up to five steps on a single lease.
It advances only after a read-only miss with no BODY use, pending retry,
hold or dependent change, and only during the first two seconds. Each step
rechecks the lease and release revision. A crash before settlement charges
one interruption for the lease. A visit can still leave work for a later one.

One fetcher can reuse a complete capped BODY response for up to 60 seconds
for the same release and message ID. It retains at most 32 responses of
up to 1 MiB each. Prefix reads, errors, missing articles and requests
with a tighter wire cap bypass reuse. A hit still checks admission and
uses one unit of the visit's BODY allowance. It needs no provider token
or connection.

## Sizing the network workers

In `[postprocess]`, `body_connections` sets the number of network workers and
concurrent fetch slots. `body_fetches_per_minute` limits fetch starts across
workers. For example, 120 per minute allows two fetch starts per second on
average. Four new releases per second requiring one fetch each would need 240
per minute just to keep up. At 300 per minute there is room for one additional
fetch per second if the queue, workers and provider can sustain that rate.
Multiple fetches per release reduce this headroom. A fetch can try multiple
providers or retry a request, so the budget does not count wire commands.

Measure actual arrivals, settlements and foreground throughput together.
Additional workers can overlap waiting but cannot bypass the provider cap or
token budget. Increasing the budget can cost foreground throughput and provider
traffic. Compare changes under steady load before tuning further.

Use the `function` label on `atlas_function_duration_seconds` to distinguish
the main sources of delay.

| Function | Time measured |
| --- | --- |
| `stage.body_token_wait` | Waiting for a fetch token |
| `stage.fetch_body` | From slot request to fetch completion, excluding token wait |
| `stage.body_slot_wait` | Waiting for a concurrent fetch slot |
| `nntp.background_defer` | Each pause between probes or retries |
| `nntp.background_lease` | Each attempt to get a turn and connection, including setup |
| `nntp.background_transfer` | Each request on the leased connection, including decoding |

NNTP metrics include other background reads. A single fetch can produce several
observations. Avoid adding nested durations or comparing percentiles as totals.

## Reproducing the contention benchmark

Use the same Linux host, build profile, PostgreSQL 18 settings and benchmark
files on both revisions. Set `ATLAS_HOME` to a disposable directory and
`ATLAS_PG_TEST_URL` privately to a disposable database with schema creation
rights. Allow space for 5,536,000 synthetic releases, indexes and WAL.

```sh
cargo test --locked --lib pg::stage_queue_tests::net_throughput::contended_net_throughput -- --ignored --exact --nocapture
```

The default is two workers, 120 fetches per minute and one arrival per second.
For higher demand set `ATLAS_BENCH_NET_ARRIVALS=4` and
`ATLAS_BENCH_NET_WORKERS=6`. Compare `ATLAS_BENCH_NET_BUDGET=120` and
`ATLAS_BENCH_NET_BUDGET=300`. These variables affect only this test.

The fixture starts with 5.2 million DB entries and 356,000 state rows including
217,000 network requests and sparse live leases. Each invocation runs three
successive 20-second claim windows on that schema. A loopback provider handles
16 continuous overview streams on eight connections with 30 ms overview and
100 ms BODY delays. Each worker claims and begins a real NET visit, fetches and
checks one 8 KiB decoded body, then settles a synthetic success. Arrivals make
existing state rows network-ready. The test checks exact pending counts, body
counts and the provider connection cap. It omits live provider traffic, actual
release analysis and concurrent DB workers.

Read all three `contended_net` reports. Rates include draining in-flight claims
after arrivals stop. Compare pending counts against the start of each window
and check that sustained settlement rate exceeds the requested arrival rate.
Fetch p50 and p95 include token waits and exclude claims and settlements.
`contended_timing` reports cumulative seconds across workers since process start.
Subtract successive values for per-window sums. The baseline lacks the detailed
wait and transfer metrics.
