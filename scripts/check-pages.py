"""Check the generated Pages routes, sidebar, search contents and internal links."""
from html.parser import HTMLParser
import json
from pathlib import Path
import sys
from urllib.parse import unquote, urlsplit

class Links(HTMLParser):
    def __init__(self):
        super().__init__()
        self.hrefs, self.ids = [], set()
        self.sidebar = self.search = False

    def handle_starttag(self, tag, attrs):
        fields = dict(attrs)
        if "id" in fields:
            self.ids.add(fields["id"])
        if tag == "a" and "href" in fields:
            self.hrefs.append(fields["href"])
        if "md-sidebar--primary" in fields.get("class", "").split():
            self.sidebar = True
        if fields.get("data-md-component") == "search-query":
            self.search = True

root = Path(sys.argv[1]).resolve()
expected = {"", "architecture/", "downloads/", "ios/", "support/"}
records = json.loads((root / "search/search_index.json").read_text())["docs"]
assert {x["location"].split("#")[0] for x in records} == expected
assert any("provisioning" in x["text"].lower() for x in records)
pages = {}
for path in root.rglob("*.html"):
    parsed = Links()
    parsed.feed(path.read_text())
    pages[path] = parsed
for route in expected:
    path = root / route / "index.html"
    parsed = pages[path]
    assert parsed.search and parsed.sidebar, path
    for href in parsed.hrefs:
        u = urlsplit(href)
        if u.scheme or u.netloc or u.path.startswith("/"):
            continue
        target = (path.parent / unquote(u.path)).resolve() if u.path else path
        if target.is_dir():
            target /= "index.html"
        assert target.exists(), (path, href)
        if u.fragment and target in pages:
            assert unquote(u.fragment) in pages[target].ids, (path, href)
print(f"{len(expected)} routes, {len(records)} search records, navigation and links OK")
