-- Sub-day header store segments: track segment span (`seg_span` in seconds)
-- alongside bucket index (`day`: UTC day when `seg_span = 86400`, or
-- `start_ts / seg_span` when `seg_span < 86400`).

alter table linker_epoch_inventory
    add column seg_span integer not null default 86400 check (seg_span > 0);
alter table linker_epoch_inventory drop constraint linker_epoch_inventory_pkey cascade;
alter table linker_epoch_inventory add primary key (epoch, group_name, day, seg_span);
drop index if exists linker_unstaged_inventory;
create index linker_unstaged_inventory
    on linker_epoch_inventory(epoch, group_name, day, seg_span)
    where scanned_blocks < blocks;

alter table linker_inventory_blocks
    add column seg_span integer not null default 86400 check (seg_span > 0);
alter table linker_inventory_blocks drop constraint linker_inventory_blocks_pkey;
alter table linker_inventory_blocks add primary key (epoch, group_name, day, seg_span, seq);
alter table linker_inventory_blocks
    add foreign key (epoch, group_name, day, seg_span)
    references linker_epoch_inventory(epoch, group_name, day, seg_span) on delete cascade;

do $$
declare
    cname text;
begin
    select conname into cname
    from pg_constraint
    where conrelid = 'linker_source_blocks'::regclass and contype = 'u';
    if cname is not null then
        execute format('alter table linker_source_blocks drop constraint %I', cname);
    end if;
end $$;
alter table linker_source_blocks
    add column seg_span integer not null default 86400 check (seg_span > 0);
alter table linker_source_blocks
    add unique (group_name, day, seg_span, generation, seq, digest);
drop index if exists linker_complete_manifest;
create index linker_complete_manifest
    on linker_source_blocks(group_name, day, seg_span, generation, seq, manifest)
    where complete;
create index linker_source_blocks_coverage
    on linker_source_blocks(group_name, day, seg_span, generation, seq, complete);

alter table linker_coverage
    add column seg_span integer not null default 86400 check (seg_span > 0);
alter table linker_coverage drop constraint linker_coverage_pkey;
alter table linker_coverage add primary key (group_name, day, seg_span, generation);

alter table linker_scope_sources
    add column seg_span integer not null default 86400 check (seg_span > 0);

alter table linker_scope_days
    add column seg_span integer not null default 86400 check (seg_span > 0);
alter table linker_scope_days drop constraint linker_scope_days_pkey;
alter table linker_scope_days add primary key (epoch, day, seg_span);

alter table linker_selection_sources
    add column start_ts bigint not null default 0,
    add column seg_span integer not null default 86400 check (seg_span > 0);
update linker_selection_sources set start_ts = day * seg_span::bigint;
drop index if exists linker_selection_encounter;
create index linker_selection_encounter
    on linker_selection_sources(epoch, priority, group_name collate "C", start_ts, seg_span, seq, source)
    where not consumed;

alter table linker_epochs
    add column inventory_after_span integer;

alter table header_blocks
    add column seg_span integer not null default 86400 check (seg_span > 0);
alter table header_blocks drop constraint header_blocks_pkey;
alter table header_blocks add primary key (source, group_name, day, seg_span, sequence);
