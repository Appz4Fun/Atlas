## Choose a baseline before tuning

Set a unique API key and keep a copy of `config.toml` somewhere private before changing it. Start with the supplied examples for article stores and post-processing. Change one group, provider limit, or body budget at a time, then compare the corresponding [Stats and Prometheus counters](/metrics.html). Header and body traffic can grow independently.

Provider group cursors belong to a specific provider and group. Connections, group selection and priorities determine where Atlas can read. If a group stops progressing, check that it is enabled and that a configured provider carries it before changing retention or concurrency. If headers progress but enrichment falls behind, inspect the post-processing queue and body budget separately.

## Choose what to retain and process

Treat these as separate decisions.

- **Catalogue retention** governs PostgreSQL releases and their metadata.
- **Local retention** governs the rolling header and article stores. It affects how far back local lookup can go.
- **Filters** govern which releases make it through indexing. The tier-only policy also limits the local retention windows.
- **Body and archive settings** govern how much Atlas can learn after indexing. Lower budgets can delay media facts and duplicate matching.
