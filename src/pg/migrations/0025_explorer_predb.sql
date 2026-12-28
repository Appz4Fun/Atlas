-- Stop enqueuing local late matches. Preserve existing data for backup compatibility.
drop trigger native_predb_name_insert on releases;
drop trigger native_predb_name_update on releases;
drop trigger native_predb_inner_changed on predb_inner_key;
drop trigger native_predb_inner_truncated on predb_inner_key;
drop trigger native_predb_release_evidence on releases;
drop trigger native_predb_file_evidence on files;
drop trigger native_predb_files_truncated on files;
drop trigger native_predb_archive_evidence on archive_inner_files;
drop trigger native_predb_archive_truncated on archive_inner_files;
