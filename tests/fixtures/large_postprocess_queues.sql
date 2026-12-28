-- Register the admission connection beside the live owner before seeding or writing.
select set_config('atlas.helper_epoch',encode(epoch,'hex'),false) from native_runtime_current where singleton;
-- Only for an empty, disposable migrated benchmark schema.
alter table releases disable trigger user;
insert into releases (id,group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated)
select i,'bench.example',false,int8send(i),'Benchmark.'||i,'poster','',true
from generate_series(1::bigint,5536000) i;
alter table releases enable trigger user;
select setval(pg_get_serial_sequence('releases','id'),5536000);
insert into pp_queue(release_id,due_at,recovery_candidate)
select i,1+i/50,i%100=0 from generate_series(1::bigint,5200000) i;
insert into pp_state(release_id,net_wanted,net_rank,net_left)
select i,i<=5397000,(i%100=0)::int,8 from generate_series(5180001::bigint,5536000) i;
update pp_queue set lease_token=nextval('pp_queue_lease_token_seq'),lease_until=2000000000
where release_id in (5180001,5180002,5180003,5180004);
update pp_state set native_net_token=nextval('pp_queue_lease_token_seq'),native_net_until=2000000000
where release_id in (5199999,5200000);
analyze releases;
analyze pp_queue;
analyze pp_state;
