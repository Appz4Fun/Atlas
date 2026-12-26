## Diagnose a release that is missing details

1. Check whether the release has settled. Late articles can reopen completed work.
2. Inspect the post-processing Stats page for backlog and budget. Database work and network work have separate lanes.
3. Check whether archive inspection and body fetches are enabled. Encrypted, incomplete, or unsupported archives can still appear in search even when Atlas cannot inspect their contents.
4. Compare Names, Files, media facts, and PAR2 evidence before deciding whether to trust an automated rename, a password hint, or a duplicate match.

Body reads are bounded and may be deferred during an outage. PAR2 descriptors and observed checksums are stored as evidence for later steps. Keep body budgets small during evaluation and watch how quickly the backlog drains before increasing them.

## Read a processing result

![Glass Orchard showing a complete release with skipped inspection stages](/captures/movie-detail.png)

**Complete** appears beside the release name. Scroll down to **Processing** to check each inspection separately.

- **Step** identifies the work, such as reading PAR2 data or listing an archive.
- **Lane** identifies the resource used for the work.
- **State** and **When** explain the outcome. In this example the probe was skipped, so the resolution in the title alone cannot confirm the actual media tracks.

If a stage is skipped, check which files are present and whether [archive inspection](/configuration.html#archive-inspection-archive) applies before changing worker limits.
