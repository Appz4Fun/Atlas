import re

hero = """
<section class="intro">
<div>
<div class="eyebrow">Usenet indexer · Written in Rust</div>
<h1 id="atlas--rust-edition">From Usenet headers<br><span>to a searchable catalogue.</span></h1>
<p class="lead">Atlas groups posts into releases. Find a film or episode, inspect its files and send an NZB to your downloader.</p>
<p class="hero-actions"><a href="/install.html">Install and start</a><a href="/search.html">Explore search</a></p>
<ul class="checks"><li>Live indexing and backfill</li><li>PostgreSQL storage</li><li>Newznab API</li></ul>
</div>
<div class="sample"><div>Example search · Glass Orchard</div>
<dl><dt>Title</dt><dd>Glass Orchard (2026)</dd>
<dt>Matched</dt><dd>2 releases</dd>
<dt>WEB-DL</dt><dd>2160p <small>· 4.3 GB</small></dd>
<dt>BluRay</dt><dd>1080p <small>· 6.0 GB</small></dd>
<dt>Filter</dt><dd>2160p</dd>
<dt>Selected</dt><dd>1 release</dd></dl>
<a href="/search.html#compare-films">Compare both copies →</a></div>
</section>
<h2>Start here</h2>
<div class="cards">
<a href="/configuration.html"><b>Configure</b><strong>Connect a provider</strong>Set server priority, groups and connection limits.</a>
<a href="/web-ui.html"><b>Browse</b><strong>Use the Web UI</strong>Sign in, inspect a release and track indexing.</a>
<a href="/api.html"><b>Integrate</b><strong>Connect a client</strong>Test capabilities and search through Newznab.</a>
<a href="/storage.html"><b>Maintain</b><strong>Plan backups</strong>Identify the local stores that belong with PostgreSQL.</a>
</div>
<figure><img src="/captures/catalogue.png" alt="Atlas results for Glass Orchard, North Pier, Cloud Rail and Paper Horizon">
<figcaption>Example catalogue · Compare the original posting name with the title Atlas displays above it.</figcaption></figure>
"""

info = {
    "install": (
        "Getting started",
        "Build Atlas, prepare PostgreSQL and open the Web UI for the first time.",
        "configuration environment",
    ),
    "configuration": (
        "Settings",
        "Choose your groups and servers, then decide how much history to index and which files to inspect.",
        "environment processing storage",
    ),
    "web-ui": (
        "Product guide",
        "Find the controls for searching, inspecting files and monitoring your indexer.",
        "search configuration metrics",
    ),
    "search": (
        "Product guide",
        "Narrow a list of postings to the right edition or episode. Check the files and available copies before taking an NZB.",
        "metadata processing api",
    ),
    "metadata": (
        "Product guide",
        "Use movie and series IDs to distinguish titles with similar names and diagnose missing matches.",
        "search api",
    ),
    "processing": (
        "Product guide",
        "Trace how a posted name becomes a catalogue title and which inspections add evidence.",
        "predb configuration search",
    ),
    "predb": (
        "Product guide",
        "Compare a posting with known release names and check what a match tells you about the files.",
        "processing search",
    ),
    "spots": (
        "Product guide",
        "Follow a Spot from its community listing to the corresponding NZB.",
        "search web-ui",
    ),
    "storage": (
        "Operations",
        "Separate catalogue data from local article and header stores before planning retention or a backup.",
        "configuration environment",
    ),
    "api": (
        "Client reference",
        "Test the endpoint, look up supported request parameters and retrieve a release by ID.",
        "search metadata environment",
    ),
    "metrics": (
        "Operations",
        "Follow header intake, processing and storage activity from the metrics endpoint to a dashboard.",
        "grafana/ web-ui",
    ),
    "grafana/": (
        "Operations",
        "Preview each dashboard and download its JSON for import into Grafana.",
        "metrics configuration",
    ),
    "environment": (
        "Settings reference",
        "Choose where Atlas reads its configuration, how it connects to a provider and where clients reach the API.",
        "configuration api install",
    ),
    "project": (
        "Contributor guide",
        "Find development instructions, project credits and licensing information.",
        "install storage",
    ),
}

groups = [
    (
        "home",
        "Data directory",
        "Use the same home for the Web UI and indexer so they read the same configuration.",
        ("ATLAS_HOME",),
    ),
    (
        "provider",
        "Providers and indexing",
        'The environment supplies one server. Configure additional providers in <a href="/configuration.html#server-fields-usenet_servers">usenet_servers</a>.',
        ("ATLAS_NNTP", "ATLAS_INDEX"),
    ),
    (
        "api",
        "API listener",
        "After restarting, check <code>/api?t=caps</code> from the client. A loopback listener accepts local connections only.",
        ("ATLAS_API",),
    ),
    (
        "ai",
        "AI search and Ask AI",
        "Configure the local model separately from Gemini credentials.",
        ("OLLAMA", "ATLAS_AI", "GEMINI"),
    ),
    (
        "runtime",
        "Settings and diagnostics",
        "Check managed keys first when a field in Settings is read-only.",
        ("ATLAS_NO", "ATLAS_MANAGED", "ATLAS_PROFILE"),
    ),
    (
        "sab",
        "SABnzbd",
        "Choose the connection settings for an existing instance or the launch settings for a separate installation.",
        ("ATLAS_SAB", "ATLAS_PYTHON"),
    ),
    (
        "other",
        "Other variables",
        "Additional settings from the current Atlas reference.",
        ("",),
    ),
]


def environment(content):
    def split(match):
        rows = re.findall(r"<tr>.*?</tr>", match[2], re.DOTALL)
        if not rows:
            raise ValueError("Expected variable rows")
        parts = []
        for anchor, label, tip, prefixes in groups:
            selected = [
                row
                for row in rows
                if re.sub("<[^>]+>", "", row).strip().startswith(prefixes)
            ]
            if not selected:
                continue
            rows = [row for row in rows if row not in selected]
            parts.append(
                f'<h2 id="{anchor}">{label}</h2><p>{tip}</p>'
                + match[1]
                + "".join(selected)
                + match[3]
            )
        return "".join(parts)

    sample = """<div class="sample shell"><div>Local example · config.toml</div>
<p>For providers in <code>config.toml</code>, edit these top-level keys before the first table and restart Atlas. This limits the web UI and API to this machine.</p>
<pre><code id="local-listener">api_host = "127.0.0.1"
api_port = 9090</code></pre>
<p>Atlas reads <code>ATLAS_API_HOST</code>, <code>ATLAS_API_PORT</code> and <code>ATLAS_INDEX_MODE</code> only when <code>ATLAS_NNTP_HOST</code>, <code>ATLAS_NNTP_USER</code> and <code>ATLAS_NNTP_PASS</code> are all nonempty. In that mode the host defaults to loopback even if the file specifies another address.</p></div>
<div class="warning"><strong>Keep credentials private</strong> · Leave passwords and API keys out of shell history, screenshots and shared logs.</div>"""
    return re.sub(
        r'(<div class="table-scroll"[^>]*><table>.*?<tbody>)(.*?)(</tbody>\s*</table></div>)',
        lambda m: sample + split(m),
        content,
        count=1,
        flags=re.DOTALL,
    )


def decorate(page, content, nav):
    key = page.removesuffix(".html")
    if key not in info:
        return content
    section, lead, related = info[key]
    links = "".join(
        f'<a href="/{p}">{nav[p]} →</a>'
        for k in related.split()
        for p in [k if k.endswith("/") else k + ".html"]
    )
    title = nav[page]
    left, _, right = title.rpartition(" ")
    header = f'<div class="eyebrow">Atlas · {section}</div>'
    intro = f'<p class="lead">{lead}</p><nav class="related" aria-label="Related guides">{links}</nav>'
    content = re.sub(
        r"(<h1[^>]*>).*?</h1>",
        lambda m: header + m[1] + left + " <span>" + right + "</span></h1>" + intro,
        content,
        count=1,
        flags=re.DOTALL,
    )
    return environment(content) if key == "environment" else content
