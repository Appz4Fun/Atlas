## Settings and live statistics

![Settings showing the Usenet server and group controls in a disposable installation](/captures/settings.png)

Settings is where you inspect the effective configuration and available browser controls. Use the sample server address `news.example.invalid` in documentation and keep real hostnames and keys private. [Configuration](/configuration.html) explains the relationship between group selection and provider settings.

![Atlas Stats with synthetic catalogue entries](/captures/stats.png)

Start with Stats when diagnosing a queue that appears stalled. Check header intake, catalogue activity and post-processing progress in that order. This capture uses a disposable catalogue and shows retained counts without live indexer traffic. On an active catalogue, compare rates over the same window and confirm that they follow the current indexing workload.
