-- Only release-owned tables. An unexpected FK must block the reset.
set local lock_timeout = '10s';
truncate table
    archive_inner_files, archive_release, beside_files, file_parts, files,
    file_timing, freeze_exempt, freeze_pending, media_release, nzb_pointed,
    par2_files, picture_requests, pp_queue, pp_state, predb_inner_key,
    predb_late_matches, predb_match, predb_name_keys, predb_name_pending,
    release_audio_anchor, release_audio_print, release_category, release_cover,
    release_fingerprint, release_images, release_indexed, release_keys, release_nfo,
    release_nfo_password, release_opensubtitles, release_probe, releases,
    release_stills, rev_volumes, segment_crc, segment_nzb_metadata, segments,
    spots, upload_link, upload_link_tried, upload_routes, word_queue,
    junk_collections, junk_releases, release_writer_junk, repair_older, repair_tried;
