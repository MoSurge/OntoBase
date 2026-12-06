"""Audit Python project metadata and render the README embedded in the wheel."""

import argparse
from email import policy
from email.parser import BytesParser
from html.parser import HTMLParser
from io import StringIO
from pathlib import Path
from urllib.parse import urlsplit
from zipfile import ZipFile

from readme_renderer.markdown import render


class Description(HTMLParser):
    def __init__(self):
        super().__init__()
        self.headings = self.code_blocks = 0
        self.links = []

    def handle_starttag(self, tag, attrs):
        if tag == "h1":
            self.headings += 1
        elif tag == "pre":
            self.code_blocks += 1
        elif tag in {"a", "img"}:
            values = dict(attrs)
            address = values.get("href" if tag == "a" else "src")
            if address:
                self.links.append(address)


def check(wheel):
    with ZipFile(wheel) as archive:
        [name] = [n for n in archive.namelist() if n.endswith(".dist-info/METADATA")]
        metadata = BytesParser(policy=policy.default).parsebytes(archive.read(name))
    for header, expected in {"Name": "ontobase", "Author": "OntoBase Maintainers",
                             "License-Expression": "Apache-2.0", "Requires-Python": ">=3.11"}.items():
        if metadata[header] != expected:
            raise ValueError(f"{header}: expected {expected!r}, got {metadata[header]!r}")
    urls = dict(pair.split(", ", 1) for pair in metadata.get_all("Project-URL", []))
    if not {"Homepage", "Documentation", "Repository", "Issues", "Changelog"} <= urls.keys():
        raise ValueError("package metadata is missing a project URL")
    classifiers = set(metadata.get_all("Classifier", []))
    if ("Typing :: Typed" not in classifiers or not metadata["Keywords"]
            or any(f"Programming Language :: Python :: 3.{minor}" not in classifiers for minor in range(11, 16))):
        raise ValueError("missing type, version or keyword metadata")
    if metadata.get("Description-Content-Type", "").split(";")[0].strip() != "text/markdown":
        raise ValueError("expected a Markdown README")
    warnings = StringIO()
    html = render(metadata.get_payload(), stream=warnings)
    if not html or warnings.getvalue():
        raise ValueError(f"Markdown rendering failed: {warnings.getvalue()}")
    description = Description()
    description.feed(html)
    if not description.headings or not description.code_blocks or not description.links:
        raise ValueError("rendered README lacks a heading, code example or link")
    for url in [*urls.values(), *description.links]:
        if not url.startswith("#") and (urlsplit(url).scheme != "https" or not urlsplit(url).netloc):
            raise ValueError(f"unresolved URL in wheel metadata or rendered README: {url}")
    print(f"markdown_rendered=true headings={description.headings} code_blocks={description.code_blocks} "
          f"readme_links={len(description.links)} project_urls={len(urls)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wheel", type=Path)
    check(parser.parse_args().wheel)
