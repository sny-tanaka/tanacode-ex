"""同梱する mermaid.min.js に束ねられた依存の許諾の文（THIRD_PARTY_NOTICES.txt）を組み立てます。

mermaid.min.js は、mermaid と、その依存（d3・dagre-d3-es・cytoscape・elkjs・DOMPurify など）を 1 つにまとめた物です。
mermaid を入れた node_modules を渡すと、mermaid の dependencies を順にたどり（型だけの @types は除く）、
それぞれの名前・許諾・ソースの入手先・許諾の文を書き出します。

使い方（mermaid の版を上げるとき）:
    python3 -I scripts/mermaid_notices.py <mermaid を入れたプロジェクトのフォルダ> > assets/vendor/mermaid/THIRD_PARTY_NOTICES.txt

許諾が分からない依存と、GPL だけの依存があれば止めます。elkjs（EPL-2.0 と GPL-3.0 の二重の許諾）は、tanacode と同じく
EPL-2.0 の側で使います。EPL-2.0 はソースの入手先を示す決まりがあるので、どの項目にも Source を書きます。
"""

import json
import os
import re
import sys

# GPL の字を含んでも、例外として許す依存（名前と許諾の表記がどちらも一致するときだけ）。
ALLOWED_EXCEPTIONS = {"elkjs": "EPL-2.0 OR GPL-3.0-or-later"}
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying)(\.(md|txt))?$", re.IGNORECASE)


def package_dir(root, name, base):
    """node の決まりで、base から上へ node_modules/<name> を探します。"""
    current = base
    while True:
        candidate = os.path.join(current, "node_modules", name)
        if os.path.isfile(os.path.join(candidate, "package.json")):
            return candidate
        if os.path.samefile(current, root):
            return None
        current = os.path.dirname(current)
        if os.path.basename(current) == "node_modules":
            current = os.path.dirname(current)


def collect(root):
    seen = {}

    def walk(name, base):
        found = package_dir(root, name, base)
        if found is None or found in seen:
            return
        with open(os.path.join(found, "package.json"), encoding="utf-8") as file:
            package = json.load(file)
        seen[found] = package
        for dependency in package.get("dependencies") or {}:
            if not dependency.startswith("@types/"):
                walk(dependency, found)

    walk("mermaid", root)
    entries = []
    for found, package in seen.items():
        license_name = package.get("license")
        if isinstance(license_name, dict):
            license_name = license_name.get("type")
        files = sorted(f for f in os.listdir(found) if LICENSE_FILE.match(f))
        text = None
        if files:
            with open(os.path.join(found, files[0]), encoding="utf-8", errors="replace") as file:
                text = file.read().strip()
        if license_name is None and text and re.match(r"\s*The MIT License", text, re.IGNORECASE):
            license_name = "MIT"
        repository = package.get("repository")
        if isinstance(repository, dict):
            repository = repository.get("url")
        source = repository or package.get("homepage")
        if source:
            source = re.sub(r"^git\+|\.git$", "", source).replace("git://", "https://")
            source = re.sub(r"^github:", "", source)
            if re.fullmatch(r"[\w.-]+/[\w.-]+", source):
                source = "https://github.com/" + source
        entries.append((package["name"], package["version"], license_name, source, text))
    return sorted(entries)


def allowed(name, license_name):
    if not license_name:
        return False
    if ALLOWED_EXCEPTIONS.get(name) == license_name:
        return True
    return "GPL" not in license_name.upper()


def main():
    root = os.path.abspath(sys.argv[1])
    entries = collect(root)
    bad = [(name, license_name) for name, _, license_name, _, text in entries if not allowed(name, license_name) or not text]
    if bad:
        sys.exit(f"許諾が分からない・許さない依存があります: {bad}")
    mermaid_version = next(version for name, version, *_ in entries if name == "mermaid")
    out = [
        f"mermaid.min.js（mermaid {mermaid_version}）に束ねられた物の許諾です。",
        "Third-party notices for the bundled mermaid.min.js.",
        "elkjs is used under EPL-2.0. Its source is available at the Source below.",
        "",
    ]
    for name, version, license_name, source, text in entries:
        out += ["-" * 72, f"{name} {version}", f"License: {license_name}"]
        if source:
            out.append(f"Source: {source}")
        out += ["", text, ""]
    sys.stdout.write("\n".join(out))


if __name__ == "__main__":
    main()
