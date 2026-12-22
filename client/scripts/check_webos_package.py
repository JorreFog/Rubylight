#!/usr/bin/env python3
"""Checks a finished LG webOS .ipk for what a TV would only show as an app that doesn't start.

Usage: check_webos_package.py <file.ipk> --max-glibc <2.24> [--version <version>]

A TV's loader refuses a program or library that was built for another processor or calling
convention, needs a newer glibc, or needs a library the TV doesn't have, and it does so before
Nightjar can say anything. A bundled library that lacks a function Nightjar looks up fails the
same way. This reads the packed files themselves, so it also catches a wrong library or a stale
file that got into the package after the build.
"""

from __future__ import annotations

import argparse
import io
import os
import re
import subprocess
import tarfile
import tempfile
from pathlib import Path

import gen_webos_repo

PROGRAM = "nightjar"
SDL = "lib/backports/libSDL2-2.0.so.0"
OPUS = "lib/libopus.so.0"
LOADER = "/lib/ld-linux.so.3"
# The C library's own parts. Everything else Nightjar uses on a TV (SDL, NDL, Opus, OpenGL ES) it
# opens itself when it runs, so another name here means something was linked by accident.
C_LIBRARY = {"libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0", "librt.so.1", "ld-linux.so.3"}
# webOS 5 has glibc 2.28 and its own Opus; older TVs have neither.
FIRST_GLIBC_WITH_OPUS = (2, 28)


def app_files(ipk: Path) -> dict[str, bytes]:
    """The packed files of the app's folder, by their path in it."""
    data = ipk.read_bytes()
    if gen_webos_repo.extract_ar_member(data, "debian-binary") != b"2.0\n":
        raise ValueError(f"{ipk.name}: debian-binary is not 2.0")
    gen_webos_repo.extract_ar_member(data, "control.tar.gz")
    files = {}
    with tarfile.open(fileobj=io.BytesIO(gen_webos_repo.extract_ar_member(data, "data.tar.gz")), mode="r:gz") as tar:
        for member in tar.getmembers():
            match = re.fullmatch(r"(?:\./)?usr/palm/applications/[^/]+/(.+)", member.name)
            if match and member.isfile():
                files[match[1]] = tar.extractfile(member).read()
    return files


def readelf(data: bytes) -> str:
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "elf"
        path.write_bytes(data)
        return subprocess.run(["readelf", "-hldW", "--dyn-syms", str(path)], capture_output=True, text=True,
                              check=True, env={**os.environ, "LC_ALL": "C"}).stdout


def looked_up(program: bytes, prefix: bytes) -> set[str]:
    """The functions with this prefix the program looks up by name. SDL's settings have names in
    capitals only and are no functions."""
    names = re.findall(rb"(" + prefix + rb"(?:(?!" + prefix + rb")\w)+)\0", program)
    return {name.decode() for name in names if name.upper() != name}


def elf_problems(name: str, report: str) -> list[str]:
    """What in readelf's report would keep a TV from loading this file."""
    problems = []
    if not re.search(r"Class:\s+ELF32\b", report) or not re.search(r"Machine:\s+ARM\s", report):
        problems.append("is not for the TV's 32-bit ARM")
    elif "soft-float ABI" not in report:
        problems.append("does not use the TV's soft-float calling convention")
    for library in sorted(set(re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", report)) - C_LIBRARY):
        problems.append(f"needs {library}, which it cannot count on finding on a TV")
    if name == PROGRAM:
        loader = re.search(r"Requesting program interpreter: ([^\]]+)\]", report)
        if loader is None or loader[1] != LOADER:
            problems.append(f"asks for the loader {loader[1] if loader else 'of no system'}, not {LOADER}")
    else:
        soname = re.search(r"\(SONAME\)\s+Library soname: \[([^\]]+)\]", report)
        if soname is None or soname[1] != name.rsplit("/", 1)[-1]:
            problems.append(f"calls itself {soname[1] if soname else 'nothing'}")
    return [f"{name} {problem}" for problem in problems]


def exported(report: str) -> set[str]:
    symbols = re.findall(r"^\s*\d+:\s+[0-9a-f]+\s+\S+\s+FUNC\s+(?:GLOBAL|WEAK)\s+\S+\s+(\S+)\s+([^\s@]+)", report, re.M)
    return {name for section, name in symbols if section != "UND"}


def package_problems(files: dict[str, bytes], max_glibc: str, *, inspect=readelf) -> list[str]:
    programs = {name: data for name, data in files.items() if data.startswith(b"\x7fELF")}
    expected = {PROGRAM, SDL}
    if tuple(int(part) for part in max_glibc.split(".")) < FIRST_GLIBC_WITH_OPUS:
        expected.add(OPUS)
    problems = [f"{name} is missing" for name in sorted(expected - programs.keys())]
    problems += [f"{name} does not belong in this package" for name in sorted(programs.keys() - expected)]
    reports = {name: inspect(data) for name, data in sorted(programs.items())}
    for name, report in reports.items():
        problems += elf_problems(name, report)
    for name, prefix in ((SDL, b"SDL_"), (OPUS, b"opus_")):
        if name not in reports or PROGRAM not in programs:
            continue
        functions = looked_up(programs[PROGRAM], prefix)
        if not functions:
            problems.append(f"{PROGRAM} looks up no function of {name}; this check no longer sees them")
        lacking = sorted(functions - exported(reports[name]))
        if lacking:
            problems.append(f"{name} lacks {', '.join(lacking)}, which {PROGRAM} looks up")
    return problems


def check(ipk: Path, max_glibc: str, version: str | None = None) -> None:
    """Raises ValueError with everything that is wrong with the package."""
    problems = package_problems(app_files(ipk), max_glibc)
    packed = gen_webos_repo.read_ipk_metadata(ipk)[0].get("version")
    if version is not None and packed != version:
        problems.append(f"it says version {packed}, not {version}")
    try:
        gen_webos_repo.check_glibc(ipk, max_glibc)
    except ValueError as error:
        problems.append(str(error))
    if problems:
        raise ValueError(f"{ipk.name}: " + "; ".join(problems))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("ipk", type=Path)
    parser.add_argument("--max-glibc", required=True, help="the glibc of the oldest TV the package is for, such as 2.24")
    parser.add_argument("--version", help="the version the package must have")
    args = parser.parse_args()
    try:
        check(args.ipk, args.max_glibc, args.version)
    except ValueError as error:
        raise SystemExit(f"::error::{error}")
    print(f"{args.ipk.name}: programs and libraries fit TVs with glibc {args.max_glibc}")


if __name__ == "__main__":
    main()
