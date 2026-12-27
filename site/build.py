"""Build the Atlas documentation Worker from a published Atlas Git revision."""

import html
import io
import json
import re
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

from presentation import decorate, hero

ROOT = Path(__file__).resolve().parent
REPO = Path(sys.argv[1]).resolve()


def git(*args):
    return subprocess.check_output(["git", "-C", str(REPO), *args])


def pandoc(source, reader, writer):
    return subprocess.check_output(
        ["pandoc", "-f", reader, "-t", writer], input=source.encode()
    ).decode()


revision = git("rev-parse", sys.argv[2]).decode().strip()
out = ROOT / "dist"
if out.exists():
    shutil.rmtree(out)
out.mkdir()
public_source = f"https://github.com/Appz4Fun/Atlas/blob/{revision}/"
readme = git("show", f"{revision}:README.md").decode()
source = json.loads(pandoc(readme, "gfm", "json"))
sections = {"index.html": []}
routes = {
    "installation": "install.html",
    "configure-atlas-configtoml": "configuration.html",
    "storage-and-backups": "storage.html",
    "web-ui": "web-ui.html",
    "newznab-api": "api.html",
    "recent-overview-lookup": "api.html",
    "metrics": "metrics.html",
    "environment-variables": "environment.html",
    "tv-and-movie-ids": "metadata.html",
    "search-results": "search.html",
    "post-processing": "processing.html",
    "predb": "predb.html",
    "spots": "spots.html",
    "development": "project.html",
}
page = "index.html"
for block in source["blocks"]:
    if (
        block["t"] == "Header"
        and block["c"][0] in (2, 3)
        and block["c"][1][0] in routes
    ):
        page = routes[block["c"][1][0]]
        sections.setdefault(page, [])
    sections[page].append(block)

nav = {
    "index.html": "Overview",
    "install.html": "Install and start",
    "configuration.html": "Configuration",
    "web-ui.html": "Web UI",
    "search.html": "Search and release details",
    "metadata.html": "TV and movie metadata",
    "processing.html": "Post-processing and naming",
    "predb.html": "PreDB matching",
    "spots.html": "Spots",
    "storage.html": "Storage and backups",
    "api.html": "Newznab API",
    "metrics.html": "Prometheus metrics",
    "grafana/": "Grafana dashboards",
    "environment.html": "Environment variables",
    "project.html": "Development and credits",
}
anchors = {
    block["c"][1][0]: page
    for page, blocks in sections.items()
    for block in blocks
    if block["t"] == "Header"
}


def rewrite(node, page):
    if isinstance(node, dict):
        if node.get("t") in ("Link", "Image"):
            target = node["c"][-1]
            url = target[0]
            if url.startswith("#"):
                dest = anchors.get(url[1:])
                if dest and dest != page:
                    target[0] = "/" + dest + url
            elif (
                url == "https://appz4fun.github.io/Atlas/"
                or url.rstrip("/") == "grafana"
            ):
                target[0] = "/grafana/"
            elif not url.startswith(("https:", "http:", "mailto:", "/")):
                if url.startswith(("docs/images/", "grafana/screenshots/")):
                    target[0] = "/" + url
                else:
                    target[0] = public_source + url
        for child in node.values():
            rewrite(child, page)
    elif isinstance(node, list):
        for child in node:
            rewrite(child, page)


def navigation(page):
    groups = {
        "Getting started": ("index.html", "install.html", "configuration.html"),
        "Product guides": (
            "web-ui.html",
            "search.html",
            "metadata.html",
            "processing.html",
            "predb.html",
            "spots.html",
        ),
        "Operations and reference": (
            "storage.html",
            "api.html",
            "metrics.html",
            "grafana/",
            "environment.html",
            "project.html",
        ),
    }
    output = []
    for label, paths in groups.items():
        links = "".join(
            f'<li><a href="/{path}"'
            + (' aria-current="page"' if path == page else "")
            + f">{nav[path]}</a></li>"
            for path in paths
        )
        output.append(
            f'<div class="nav-group"><p class="nav-label">{label}</p><ul>{links}</ul></div>'
        )
    return "".join(output)


def pager(page):
    pages = list(nav)
    if page not in pages:
        return ""
    index = pages.index(page)
    links = []
    if index:
        previous = pages[index - 1]
        links.append(f'<a href="/{previous}">← {nav[previous]}</a>')
    if index + 1 < len(pages):
        following = pages[index + 1]
        links.append(f'<a href="/{following}">{nav[following]} →</a>')
    return (
        '<nav class="pager" aria-label="Previous and next pages">'
        + "".join(links)
        + "</nav>"
    )


def render(page, title, content):
    toc = ""
    content = decorate(page, content, nav)
    headings = re.findall(r'<h[23] id="([^"]+)"[^>]*>(.*?)</h[23]>', content, re.DOTALL)
    if page != "index.html" and headings:
        links = "".join(
            f'<li><a href="#{anchor}">{re.sub("<[^>]+>", "", label)}</a></li>'
            for anchor, label in headings
        )
        toc = f'<aside class="toc"><nav aria-label="On this page"><p class="toc-label">On this page</p><ul>{links}</ul></nav></aside>'
    return f"""<!doctype html>
<html lang="en" data-product="atlas">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="atlas-source-revision" content="{revision}">
<title>{html.escape(title)} · Atlas documentation</title>
<link rel="icon" href="https://appz4fun.github.io/assets/glyphs/atlas.svg">
<link rel="stylesheet" href="https://appz4fun.github.io/oxide/oxide.css">
<link rel="stylesheet" href="/docs.css">
<script defer src="/docs.js"></script></head>
<body>
<a class="skip" href="#main">Skip to content</a>
<header class="masthead"><a class="brand" href="/">
<picture><source media="(prefers-color-scheme: dark)" srcset="https://appz4fun.github.io/assets/glyphs/atlas-dark.svg">
<img src="https://appz4fun.github.io/assets/glyphs/atlas.svg" alt="" width="30" height="30"></picture>
<span>Atl<em>as</em></span><small>docs · Rust Edition</small></a><div class="header-links">
<button id="menu" aria-expanded="false" aria-controls="navigation">Menu</button>
<div class="lookup"><input type="search" placeholder="Search docs" aria-label="Search docs" aria-keyshortcuts="/" autocomplete="off"><kbd>/</kbd><div hidden id="results" aria-live="polite"></div></div>
<button id="theme" aria-label="Toggle color theme" title="Toggle color theme">◐</button><a href="https://github.com/Appz4Fun/Atlas">Source</a></div></header>
<div class="layout">
<aside id="navigation" class="sidebar"><nav aria-label="Documentation">{navigation(page)}</nav></aside>
<main id="main" tabindex="-1">{content}{pager(page)}</main>
{toc}
</div>
<footer class="site-footer">Atlas · Rust Edition · <a href="https://github.com/Eraxty">Eraxty</a> and
<a href="https://github.com/xbmc4lyfe">xbmc4lyfe</a> · <a href="https://www.gnu.org/licenses/gpl-3.0.txt">GPL v3</a>
· <a href="https://www.patreon.com/cw/xbmc4lyfe">Support Atlas on Patreon</a>
· <a href="https://github.com/Appz4Fun/Atlas/commit/{revision}">Docs revision {revision[:7]}</a></footer>
</body></html>
"""


archive = git("archive", revision, "grafana", "docs/images")
with tarfile.open(fileobj=io.BytesIO(archive)) as assets:
    for asset in assets.getmembers():
        name = Path(asset.name)
        if asset.isfile() and (
            asset.name == "grafana/index.html"
            or (name.parent == Path("grafana") and name.match("atlas-*.json"))
            or (
                name.parent == Path("grafana/screenshots") and name.match("atlas-*.png")
            )
            or (
                name.parent == Path("docs/images")
                and name.name
                in {
                    "search.png",
                    "search-dark.png",
                    "sign-in.png",
                    "sign-in-dark.png",
                }
            )
        ):
            assets.extract(asset, out, filter="data")
# Keep the former dashboard download and screenshot URLs usable.
for entry in (out / "grafana").glob("*.json"):
    shutil.copyfile(entry, out / entry.name)
shutil.copytree(out / "grafana/screenshots", out / "screenshots")
dashboard = (out / "grafana/index.html").read_text()
start = dashboard.index("<main")
end = dashboard.rindex("</main>") + len("</main>")
dashboard_content = dashboard[start:end].split(">", 1)[1].rsplit("</main>", 1)[0]
if "<h1" not in dashboard_content:
    dashboard_content = "<h1>Grafana dashboards</h1>" + dashboard_content
(out / "grafana/index.html").write_text(
    render("grafana/", nav["grafana/"], dashboard_content)
)

for page, blocks in sections.items():
    rewrite(blocks, page)
    # Use one page heading and retain the original section IDs and structure.
    if page == "index.html":
        for block in blocks:
            if block["t"] == "RawBlock":
                block["c"][1] = block["c"][1].replace(
                    '="docs/images/', '="/docs/images/'
                )
    else:
        blocks[0]["c"][0] = 1
        for block in blocks[1:]:
            if block["t"] == "Header":
                block["c"][0] = max(2, block["c"][0] - 1)
    extra = ROOT / "guides" / page.replace(".html", ".md")
    if extra.is_file():
        supplement = json.loads(pandoc(extra.read_text(), "gfm", "json"))
        blocks = [*blocks, *supplement["blocks"]]
    content = pandoc(json.dumps({**source, "blocks": blocks}), "json", "html5")
    # Use demonstration captures in place of the README's theme-specific previews.
    content = re.sub(
        r"<picture>\s*<source[^>]+docs/images/sign-in-dark\.png[^>]*>.*?</picture>",
        '<figure><img src="/captures/sign-in.png" alt="Atlas sign-in screen in a disposable installation"><figcaption>Sign in with the API key you configured for Atlas.</figcaption></figure>',
        content,
        flags=re.DOTALL,
    )
    content = re.sub(
        r'<p><a href="/docs/images/sign-in\.png">Light screenshot</a>[^<]*<a\s+href="/docs/images/sign-in-dark\.png">Dark screenshot</a></p>',
        "",
        content,
    )
    if page == "index.html":
        content = re.sub(
            r'<div align="center">.*?</div>',
            lambda _: hero,
            content,
            count=1,
            flags=re.DOTALL,
        )
        content = content.replace("-566810?", "-a8400f?")
    content = content.replace('="docs/images/', '="/docs/images/')
    content = content.replace(
        "<table>",
        '<div class="table-scroll" role="region" aria-label="Scrollable reference table" tabindex="0"><table>',
    )
    content = content.replace("</table>", "</table></div>")
    content = re.sub(
        r'(<img src="(/captures/[^"]+)"[^>]*>)',
        r'<a class="capture" href="\2">\1</a>',
        content,
    )
    (out / page).write_text(render(page, nav[page], content))

(out / "404.html").write_text(
    render(
        "",
        "Page not found",
        '<h1>Page not found</h1><p><a href="/">Open the documentation</a></p>',
    )
)
shutil.copyfile(ROOT / "docs.css", out / "docs.css")
(out / "captures").mkdir()
for capture in (ROOT / "captures").glob("*.png"):
    if capture.is_file() and not capture.is_symlink():
        shutil.copyfile(capture, out / "captures" / capture.name)
print(f"Built {len(nav)} documentation pages from {revision}")

shutil.copyfile(ROOT / "docs.js", out / "docs.js")
entries = []
for path, title in nav.items():
    page = (out / (path + "index.html" if path.endswith("/") else path)).read_text()
    body = page.split('<main id="main" tabindex="-1">')[1].split("</main>")[0]
    for part in re.split(r'(?=<h[23] id=")', body):
        heading = re.match(r'<h[23] id="([^"]+)"[^>]*>(.*?)</h[23]>', part, re.DOTALL)
        anchor = "#" + heading[1] if heading else ""

        def clean(value):
            return " ".join(html.unescape(re.sub("<[^>]*>", " ", value)).split())

        label = title + (" · " + clean(heading[2]) if heading else "")
        entries.append(["/" + path + anchor, label, clean(part)])
(out / "search-index.json").write_text(json.dumps(entries))
