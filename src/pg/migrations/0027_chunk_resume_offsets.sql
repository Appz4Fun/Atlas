-- Article numbers are provider-local. Preserve each provider's checkpoint on a handoff.
alter table backfill_chunks add column resume_offsets jsonb not null default '{}'::jsonb;

update backfill_chunks
set resume_offsets = jsonb_build_object(resume_host, resume_at)
where resume_host is not null and resume_at is not null;
