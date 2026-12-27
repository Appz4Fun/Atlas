## Back up and verify a restore

1. Quiesce indexing and stop other writers. Take a PostgreSQL backup and a copy of the corresponding Atlas data directory as a pair.
2. Record the Atlas version and schema used. Restrict access to the backups because the configuration holds API and provider credentials.
3. Restore to a disposable database and data directory first. Start the Web service there and verify that a known release opens and that a sample NZB can be generated.
4. Verify local header and article stores are present before resuming indexing against the restored catalogue.

PostgreSQL contains the catalogue and metadata. The local stores cover additional headers and article records, including headers that may not yet belong to a release. Keep both sides during a move. `--dump-ext` is useful for selected enrichment tables. A recoverable installation still needs a full backup.
