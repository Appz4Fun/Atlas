## Troubleshoot a Newznab client

1. Open `/api?t=caps` to check the base URL and advertised categories.
2. Try a narrow search using the configured API key and a known title. Verify that the search type and category are appropriate before changing the indexer.
3. Retrieve one result with `t=get` and check for an NZB attachment. Keep the full URL private when it contains the API key.

When a series returns no results, try text and season search before assuming the associated external ID exists in the catalogue. Use the examples above with your own host and key.
