#!/usr/bin/env python3
"""Generates a webOS Homebrew Channel repository (repo.json + manifest.json) from a built .ipk.

Usage: gen_webos_repo.py --ipk <file.ipk> --ipk-url <https://...> --icon-url <https://...>
                         --manifest-url <https://...> --out-dir <dir>
                         [--version <version>] [--source-url <https://...>] [--icon <icon.png>]
                         [--title <title>] [--note <text>] [--max-glibc <2.24>]

Reads appinfo.json directly from the .ipk's data.tar.gz so the manifest always matches the
packaged archive, computes ipkHash.sha256 from the .ipk bytes, and writes both repo.json
(with inline manifest and manifestUrl) and manifest.json for GitHub Pages hosting.

Homebrew Channel lists every package of every repository on every TV, whatever its webOS version.
So the package for webOS 4 has a repository of its own: --title and --note say on the TV which one
a package is for, and --max-glibc refuses a package whose programs need a newer glibc than the
TVs of that repository have.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import re
import shutil
import tarfile
from pathlib import Path
from typing import Any

DEFAULT_SOURCE_URL = "https://github.com/RamazanKara/nightjar"
AR_MAGIC = b"!<arch>\n"
GLIBC_NEEDED = re.compile(rb"GLIBC_([0-9]+)\.([0-9]+)")


def _require_https(url: str, label: str) -> str:
    if not url.startswith("https://") or len(url) <= len("https://"):
        raise ValueError(f"{label} must be an https:// URL: {url!r}")
    return url


def extract_ar_member(ipk_bytes: bytes, target: str) -> bytes:
    """Extracts a named member from a standard ar archive (.ipk)."""
    if not ipk_bytes.startswith(AR_MAGIC):
        raise ValueError("not an ar archive (.ipk)")
    offset = len(AR_MAGIC)
    while offset + 60 <= len(ipk_bytes):
        header = ipk_bytes[offset : offset + 60]
        if header[58:60] != b"`\n":
            raise ValueError(f"corrupt ar member header at byte {offset}")
        name = header[0:16].decode("ascii", errors="replace").strip().rstrip("/")
        size = int(header[48:58].decode("ascii").strip())
        data_start = offset + 60
        data_end = data_start + size
        if data_end > len(ipk_bytes):
            raise ValueError(f"truncated ar member {name!r}")
        if name == target:
            return ipk_bytes[data_start:data_end]
        offset = data_end + (size % 2)
    raise ValueError(f".ipk is missing {target}")


def read_ipk_metadata(ipk_path: Path) -> tuple[dict[str, Any], bytes | None]:
    """Reads appinfo.json and the preferred icon bytes (largeIcon, else icon) from an .ipk."""
    ipk_bytes = ipk_path.read_bytes()
    data_tar_gz = extract_ar_member(ipk_bytes, "data.tar.gz")
    appinfo: dict[str, Any] | None = None
    app_dir = ""
    members: dict[str, bytes] = {}
    with tarfile.open(fileobj=io.BytesIO(data_tar_gz), mode="r:gz") as tar:
        for member in tar.getmembers():
            if not member.isfile():
                continue
            normalized = member.name.lstrip("./")
            if normalized.endswith("/appinfo.json") and normalized.startswith("usr/palm/applications/"):
                extracted = tar.extractfile(member)
                if extracted is not None:
                    appinfo = json.loads(extracted.read().decode("utf-8"))
                    app_dir = normalized.rsplit("/", 1)[0]
            elif normalized.startswith("usr/palm/applications/") and normalized.endswith(".png"):
                extracted = tar.extractfile(member)
                if extracted is not None:
                    members[normalized] = extracted.read()
    if appinfo is None:
        raise ValueError(f"{ipk_path} has no usr/palm/applications/*/appinfo.json")
    icon_bytes = None
    for key in ("largeIcon", "icon"):
        icon_name = appinfo.get(key)
        if isinstance(icon_name, str):
            candidate = f"{app_dir}/{icon_name}"
            if candidate in members:
                icon_bytes = members[candidate]
                break
    return appinfo, icon_bytes


def check_glibc(ipk_path: Path, max_glibc: str) -> None:
    """Raises ValueError when a program or library in the .ipk needs a glibc above `max_glibc`:
    the TV's loader would refuse it before it could say anything."""
    match = re.fullmatch(r"([0-9]+)\.([0-9]+)", max_glibc)
    if match is None:
        raise ValueError(f"invalid glibc version {max_glibc!r}")
    ceiling = (int(match[1]), int(match[2]))
    needed: dict[str, tuple[int, int]] = {}
    data_tar_gz = extract_ar_member(ipk_path.read_bytes(), "data.tar.gz")
    with tarfile.open(fileobj=io.BytesIO(data_tar_gz), mode="r:gz") as tar:
        for member in tar.getmembers():
            extracted = tar.extractfile(member) if member.isfile() else None
            data = extracted.read() if extracted is not None else b""
            if data.startswith(b"\x7fELF"):
                versions = [(int(major), int(minor)) for major, minor in GLIBC_NEEDED.findall(data)]
                if versions:
                    needed[member.name] = max(versions)
    if not needed:
        raise ValueError(f"{ipk_path.name} names no glibc version; cannot tell which TVs it runs on")
    for name, (major, minor) in needed.items():
        if (major, minor) > ceiling:
            raise ValueError(f"{ipk_path.name}: {name} needs glibc {major}.{minor}, above {max_glibc}")


def build_repo_payload(
    *,
    ipk_path: Path,
    ipk_url: str,
    icon_url: str,
    manifest_url: str,
    expected_version: str | None = None,
    source_url: str = DEFAULT_SOURCE_URL,
    title: str | None = None,
    note: str | None = None,
    max_glibc: str | None = None,
) -> tuple[dict[str, Any], dict[str, Any], bytes | None]:
    """Builds (repo_json, manifest_json, icon_bytes) from an .ipk file."""
    _require_https(ipk_url, "ipk_url")
    _require_https(icon_url, "icon_url")
    _require_https(manifest_url, "manifest_url")
    _require_https(source_url, "source_url")

    appinfo, icon_bytes = read_ipk_metadata(ipk_path)
    for required in ("id", "version", "type", "title"):
        if not isinstance(appinfo.get(required), str) or not appinfo[required].strip():
            raise ValueError(f"appinfo.json is missing required string field {required!r}")

    version = appinfo["version"].strip()
    if expected_version is not None and version != expected_version:
        raise ValueError(f"appinfo.json version {version!r} does not match --version {expected_version!r}")

    if max_glibc is not None:
        check_glibc(ipk_path, max_glibc)

    sha256 = hashlib.sha256(ipk_path.read_bytes()).hexdigest()
    description = str(appinfo.get("appDescription") or "").strip()
    if note is not None:
        description = f"{description.rstrip('.')}. {note.strip()}" if description else note.strip()

    manifest: dict[str, Any] = {
        "id": appinfo["id"].strip(),
        "version": version,
        "type": appinfo["type"].strip(),
        "title": (title or appinfo["title"]).strip(),
        "appDescription": description,
        "iconUri": icon_url,
        "sourceUrl": source_url,
        "rootRequired": False,
        "ipkUrl": ipk_url,
        "ipkHash": {
            "sha256": sha256,
        },
    }

    package_entry: dict[str, Any] = {
        "id": manifest["id"],
        "title": manifest["title"],
        "iconUri": icon_url,
        "manifestUrl": manifest_url,
        "shortDescription": description,
        "manifest": manifest,
    }

    repo: dict[str, Any] = {
        "paging": {
            "page": 1,
            "count": 1,
            "maxPage": 1,
            "itemsTotal": 1,
        },
        "packages": [package_entry],
    }
    return repo, manifest, icon_bytes


def write_repo(
    *,
    ipk_path: Path,
    ipk_url: str,
    icon_url: str,
    manifest_url: str,
    out_dir: Path,
    expected_version: str | None = None,
    source_url: str = DEFAULT_SOURCE_URL,
    icon_path: Path | None = None,
    title: str | None = None,
    note: str | None = None,
    max_glibc: str | None = None,
) -> tuple[Path, Path]:
    """Generates repo.json, manifest.json and icon.png into out_dir."""
    repo, manifest, extracted_icon = build_repo_payload(
        ipk_path=ipk_path,
        ipk_url=ipk_url,
        icon_url=icon_url,
        manifest_url=manifest_url,
        expected_version=expected_version,
        source_url=source_url,
        title=title,
        note=note,
        max_glibc=max_glibc,
    )
    out_dir.mkdir(parents=True, exist_ok=True)
    repo_file = out_dir / "repo.json"
    manifest_file = out_dir / "manifest.json"
    repo_file.write_text(json.dumps(repo, indent=2) + "\n", encoding="utf-8", newline="\n")
    manifest_file.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")
    target_icon = out_dir / "icon.png"
    if icon_path is not None:
        shutil.copyfile(icon_path, target_icon)
    elif extracted_icon is not None:
        target_icon.write_bytes(extracted_icon)
    return repo_file, manifest_file


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--ipk", required=True, type=Path, help="path to the built .ipk archive")
    parser.add_argument("--ipk-url", required=True, help="public HTTPS URL where the .ipk is hosted")
    parser.add_argument("--icon-url", required=True, help="public HTTPS URL for the package icon")
    parser.add_argument("--manifest-url", required=True, help="public HTTPS URL for manifest.json")
    parser.add_argument("--out-dir", required=True, type=Path, help="output directory for repo.json, manifest.json and icon.png")
    parser.add_argument("--version", help="expected version (verified against appinfo.json in the .ipk)")
    parser.add_argument("--source-url", default=DEFAULT_SOURCE_URL, help="public source repository URL")
    parser.add_argument("--icon", type=Path, help="optional icon PNG to copy as icon.png (defaults to the .ipk's icon)")
    parser.add_argument("--title", help="name in Homebrew Channel (defaults to the .ipk's title)")
    parser.add_argument("--note", help="sentence after the description, such as which TVs the package is for")
    parser.add_argument("--max-glibc", help="refuse a package that needs a glibc newer than MAJOR.MINOR")
    args = parser.parse_args(argv)

    repo_file, manifest_file = write_repo(
        ipk_path=args.ipk,
        ipk_url=args.ipk_url,
        icon_url=args.icon_url,
        manifest_url=args.manifest_url,
        out_dir=args.out_dir,
        expected_version=args.version,
        source_url=args.source_url,
        icon_path=args.icon,
        title=args.title,
        note=args.note,
        max_glibc=args.max_glibc,
    )
    print(f"Wrote {repo_file} and {manifest_file}")


if __name__ == "__main__":
    main()
