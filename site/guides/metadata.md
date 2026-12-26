## Resolve titles and external IDs

Start with the release's name, year, and episode information. Check the release detail before relying on a matching external ID. Similar titles can refer to different films or series, and provider metadata may be incomplete. Try a text search with year or season when an ID search produces no result. External IDs appear in [Newznab](/api.html) responses when Atlas has them and the corresponding ID options are enabled.

Posters, scores, NFOs, and stills are enrichment. Their presence varies by release and by configured services. Inspect the release's existing facts before retrying enrichment or assuming a result is missing.

## Identify an episode

Choose **TV** and look for the series name. Both *North Pier* results below carry the same resolution and source. Use the episode code to tell them apart.

![TV results for Cloud Rail and two episodes of North Pier](/captures/episodes.png)

- **S01E01** selects season 1, episode 1.
- **S01E02** selects the next episode of the same series.
- **S02E04** belongs to *Cloud Rail* here. Season and episode alone do not identify a show.

### Check the selected release

![North Pier episode two showing its display title, posting name and release facts](/captures/episode-detail.png)

Compare the display title with the original line underneath it. Here, both contain `S01E02`. The number in `atlas::releases::102` identifies this posting in this catalogue. Keep it separate from the external series ID a client uses for a [TV search](/api.html#operations).
