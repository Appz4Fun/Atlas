-- Only release-owned tables. An unexpected FK must block the reset.
set local lock_timeout = '10s';
-- TRUNCATE skips row delete triggers. Preserve outstanding receipts and
-- invalidate every previously published document before releasing the lock.
lock table releases in access exclusive mode;
insert into word_queue(release_id) select id from releases order by id
    on conflict(release_id) do update set n=word_queue.n+1;
update meta set value=0 where key in ('archive_name_bytes','archive_names_over_quota');
truncate table
    archive_inner_files, archive_release, beside_files, file_parts, files,
    file_timing, freeze_exempt, freeze_pending, media_release, nzb_pointed,
    par2_files, picture_requests, pp_queue, pp_state, predb_inner_key,
    predb_late_matches, predb_match, predb_name_keys, predb_name_pending,
    release_audio_anchor, release_audio_print, release_category, release_cover,
    release_fingerprint, release_images, release_indexed, release_keys, release_nfo,
    release_nfo_password, release_opensubtitles, release_probe, releases,
    release_stills, rev_volumes, segment_crc, segment_nzb_metadata, segments,
    spots, upload_link, upload_link_tried, upload_routes,
    junk_collections, junk_releases, release_writer_junk, repair_older, repair_tried;
