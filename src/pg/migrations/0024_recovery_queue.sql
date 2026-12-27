-- Scheduling hint only. No changes to deadlines, ownership or work revisions.
alter table pp_queue add column recovery_candidate boolean not null default false;
create index pp_queue_recovery on pp_queue (due_at desc, release_id) where recovery_candidate;

-- Include the pending backlog when upgrading an existing catalogue.
update pp_queue q set recovery_candidate = true
from releases r where r.id = q.release_id and r.complete and r.is_obfuscated
    and r.display_name is null and r.size >= 4294967296;
