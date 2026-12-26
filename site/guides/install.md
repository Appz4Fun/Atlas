## Set up your first catalogue

1. Prepare a PostgreSQL database with the Atlas catalogue schema for your Atlas version. The Web service reads an existing schema and the native indexer checks its version on startup. See the repository’s [PostgreSQL entry points](https://github.com/Appz4Fun/Atlas/blob/main/docs/POSTGRES_FRONTDOORS.md) for supported setup and staged replay. Give Atlas a separate data directory and put `config.toml` there.
2. Set `[storage]` and the API listen address and key first. Start Atlas and open the browser sign-in page. This checks the Web and PostgreSQL path independently of your providers.
3. Add your Usenet servers and the groups you intend to index. Enable the NXV header store with `[header_store] enabled = true`. Start the indexer with `atlas --bg-indexer` and watch the Stats page. Begin with a small group list so you can distinguish initial backfill from regular updating.
4. Search the catalogue, open a release, and check the [Newznab capabilities](/api.html) endpoint before adding Atlas to another application.

If the browser will not open, check the service's startup output and listen address. If sign-in works but the catalogue stays empty, check that the indexer is running against the same data directory and PostgreSQL schema and that the configured groups are active.
