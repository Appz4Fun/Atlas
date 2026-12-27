"""Validate the generated docs artifact before it can be published."""

import json
import sys
import tomllib
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit


class Document(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.ids = set()
        self.links = []
        self.feed(path.read_text())

    def handle_starttag(self, tag, attrs):
        attributes = dict(attrs)
        if "id" in attributes:
            self.ids.add(attributes["id"])
        for attr in ("href", "src", "srcset"):
            if attr in attributes:
                self.links.append(attributes[attr])


root = Path(sys.argv[1]).resolve()
docs = {path: Document(path) for path in root.rglob("*.html")}
required = {
    "index.html",
    "install.html",
    "configuration.html",
    "storage.html",
    "web-ui.html",
    "api.html",
    "metrics.html",
    "environment.html",
    "project.html",
    "grafana/index.html",
    "404.html",
    "search.html",
    "metadata.html",
    "processing.html",
    "predb.html",
    "spots.html",
}
found = {path.relative_to(root).as_posix() for path in docs}
if missing := required - found:
    raise SystemExit("Missing documentation pages: " + ", ".join(sorted(missing)))

errors = []
environment = (root / "environment.html").read_text()
example = environment.partition('<code id="local-listener">')[2].partition("</code>")[0]
if tomllib.loads(example) != {"api_host": "127.0.0.1", "api_port": 9090}:
    errors.append("Expected a loopback listener example for file-based providers")
for page in ("environment.html", "configuration.html"):
    markup = (root / page).read_text()
    if not markup.count("<table>") or markup.count("<table>") != markup.count(
        'class="table-scroll"'
    ):
        errors.append(f"{page}: reference tables must scroll independently")
for section in ("api", "ai", "runtime", "sab"):
    if section not in docs[root / "environment.html"].ids:
        errors.append(f"Missing environment reference section {section}")
entries = json.loads((root / "search-index.json").read_bytes())
if not entries:
    errors.append("Empty search index")
docs[root / "index.html"].links.extend(url for url, label, text in entries)

for path, doc in docs.items():
    for link in doc.links:
        url = urlsplit(link)
        if url.netloc or url.scheme:
            continue
        target = unquote(url.path)
        if target.startswith("/"):
            destination = root / target.lstrip("/")
        elif target:
            destination = path.parent / target
        else:
            destination = path
        destination = destination.resolve()
        if destination.is_dir():
            destination /= "index.html"
        if not destination.is_relative_to(root) or not destination.is_file():
            errors.append(f"{path.relative_to(root)}: missing local file {link}")
        elif (
            url.fragment
            and destination in docs
            and unquote(url.fragment) not in docs[destination].ids
        ):
            errors.append(f"{path.relative_to(root)}: missing anchor {link}")

dashboards = list((root / "grafana").glob("atlas-*.json"))
if not dashboards:
    errors.append("No Grafana dashboard exports")
for path in dashboards:
    dashboard = json.loads(path.read_bytes())
    if not dashboard.get("title") or not isinstance(dashboard.get("panels"), list):
        errors.append(f"{path.relative_to(root)}: invalid dashboard export")
    legacy = root / path.name
    if not legacy.is_file() or legacy.read_bytes() != path.read_bytes():
        errors.append(f"{path.relative_to(root)}: missing or stale legacy download")
for anchor in ("newznab-api", "recent-overview-lookup"):
    if root / "api.html" in docs and anchor not in docs[root / "api.html"].ids:
        errors.append(f"Missing API section: {anchor}")
if errors:
    raise SystemExit("\n".join(errors))
print(f"Validated {len(docs)} HTML files and {len(dashboards)} Grafana exports")
