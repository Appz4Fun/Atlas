-- Keep the claim timestamp immutable for fencing while a durable checkpoint renews the lease.
alter table backfill_chunks add column heartbeat_at bigint;
