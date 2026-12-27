# Atlas manual

Use Python 3.12 and Pandoc 3.x at the root of a Git checkout.

```sh
python3 site/build.py . HEAD
python3 site/check.py site/dist
python3 -m http.server --bind 127.0.0.1 --directory site/dist 8000
```

The build reads README.md, dashboard exports and selected images from the
specified Git revision. It uses the current site templates, guides and PNG
captures. Commit README and dashboard edits before previewing them with HEAD.
Use only disposable catalogues with fictional titles and no private settings
for screenshots. Inspect the entire image, including the footer.

A trusted pull request builds the manual without deployment secrets.
Changes to these inputs on main rebuild the latest main and publish the
validated directory to the existing Worker. The cloudflare environment
supplies CLOUDFLARE_ACCOUNT_ID, CLOUDFLARE_API_TOKEN and DOCS_BASE_URL.
The last step compares the live home page, dashboard page, stylesheet and
search index with the build. To retry a publication, run Atlas documentation
on main. GitHub Pages settings are independent of this workflow.
