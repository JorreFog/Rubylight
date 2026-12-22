"""Unit tests for client/scripts/check_webos_package.py."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

import check_webos_package as checker

SCRIPT = Path(__file__).resolve().parent / "package-webos.py"
SPEC = importlib.util.spec_from_file_location("package_webos", SCRIPT)
package_webos = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(package_webos)

# The lines of readelf -hldW --dyn-syms the check reads, from the 8.0.2-rc.12 packages.
HEADER = """  Class:                             ELF32
  Machine:                           ARM
  Flags:                             0x5000200, Version5 EABI, soft-float ABI
"""
NEEDED = " 0x00000001 (NEEDED)                     Shared library: [{}]\n"
SONAME = " 0x0000000e (SONAME)                     Library soname: [{}]\n"
FUNCTION = "    {}: 0003e8f1   {} FUNC    GLOBAL DEFAULT   {} {}\n"
PROGRAM = (HEADER + "      [Requesting program interpreter: /lib/ld-linux.so.3]\n"
           + "".join(NEEDED.format(name) for name in ("libm.so.6", "libpthread.so.0", "libc.so.6", "libdl.so.2"))
           + FUNCTION.format(1, 0, "UND", "getauxval@GLIBC_2.16 (2)"))
SDL = (HEADER + NEEDED.format("librt.so.1") + NEEDED.format("libc.so.6") + SONAME.format("libSDL2-2.0.so.0")
       + FUNCTION.format(7, 60, 11, "SDL_Init") + FUNCTION.format(8, 60, 11, "SDL_webOSCursorVisibility"))
OPUS = (HEADER + NEEDED.format("libc.so.6") + SONAME.format("libopus.so.0")
        + FUNCTION.format(12, 404, 9, "opus_multistream_decode"))

# Names run together where Rust keeps them without an end; only the ones it looks up end in a zero.
BINARY = (b"\x7fELF GLIBC_2.18\0SDL_VIDEO_ALLOW_SCREENSAVERSDL_Init\0SDL_webOSCursorVisibility\0"
          b"SDL_WEBOS_ACCESS_POLICY_KEYS_META\0opus_multistream_decode\0")
FILES = {
    checker.PROGRAM: BINARY,
    checker.SDL: b"\x7fELF sdl GLIBC_2.9\0",
    checker.OPUS: b"\x7fELF opus GLIBC_2.4\0",
    "appinfo.json": b"{}",
}


def problems(max_glibc="2.24", files=None, **reports):
    files = dict(FILES if files is None else files)
    shown = {files.get(checker.PROGRAM): reports.get("program", PROGRAM), files.get(checker.SDL): reports.get("sdl", SDL),
             files.get(checker.OPUS): reports.get("opus", OPUS)}
    return checker.package_problems(files, max_glibc, inspect=lambda data: shown.get(data, SDL))


class PackageProblemsTest(unittest.TestCase):
    def test_both_real_packages_pass(self):
        self.assertEqual(problems("2.24"), [])
        self.assertEqual(problems("2.28", {name: data for name, data in FILES.items() if name != checker.OPUS}), [])

    def test_opus_is_only_in_the_package_that_needs_it(self):
        without = {name: data for name, data in FILES.items() if name != checker.OPUS}
        self.assertEqual(problems("2.24", without), ["lib/libopus.so.0 is missing"])
        self.assertEqual(problems("2.28"), ["lib/libopus.so.0 does not belong in this package"])

    def test_a_missing_sdl_and_a_stray_library_are_named(self):
        files = {name: data for name, data in FILES.items() if name != checker.SDL}
        files["lib/libSDL2-2.0.so.0"] = b"\x7fELF stray"
        self.assertEqual(problems("2.24", files), ["lib/backports/libSDL2-2.0.so.0 is missing",
                                                   "lib/libSDL2-2.0.so.0 does not belong in this package"])

    def test_a_library_for_another_processor_or_calling_convention_is_refused(self):
        desktop = SDL.replace("ELF32", "ELF64").replace("  ARM\n", "  Advanced Micro Devices X86-64\n")
        self.assertEqual(problems(sdl=desktop), [f"{checker.SDL} is not for the TV's 32-bit ARM"])
        self.assertEqual(problems(opus=OPUS.replace("soft-float ABI", "hard-float ABI")),
                         [f"{checker.OPUS} does not use the TV's soft-float calling convention"])

    def test_a_library_the_tv_may_not_have_is_refused(self):
        [problem] = problems(program=PROGRAM + NEEDED.format("libdbus-1.so.3"))
        self.assertIn("nightjar needs libdbus-1.so.3", problem)

    def test_a_wrong_loader_or_library_name_is_refused(self):
        self.assertIn("ld-linux-armhf.so.3", problems(program=PROGRAM.replace("ld-linux.so.3", "ld-linux-armhf.so.3"))[0])
        self.assertEqual(problems(sdl=SDL.replace("[libSDL2-2.0.so.0]", "[libSDL2.so]")),
                         [f"{checker.SDL} calls itself libSDL2.so"])

    def test_a_library_without_a_function_nightjar_looks_up_is_refused(self):
        lacking = SDL.replace(" 11 SDL_webOSCursorVisibility", "UND SDL_webOSCursorVisibility")
        self.assertEqual(problems(sdl=lacking),
                         [f"{checker.SDL} lacks SDL_webOSCursorVisibility, which nightjar looks up"])
        # Names the check can't find would let any library pass.
        files = dict(FILES, **{checker.PROGRAM: b"\x7fELF"})
        self.assertEqual(len([p for p in problems(files=files) if "no longer sees them" in p]), 2)


class CheckTest(unittest.TestCase):
    def package(self, folder, binary):
        data = package_webos.tar_gz([
            ("usr/palm/applications/com.example.tv/nightjar", binary, 0o755),
            ("usr/palm/applications/com.example.tv/appinfo.json", json.dumps({"version": "8.0.2"}).encode(), 0o644),
        ])
        ipk = Path(folder) / "tv.ipk"
        ipk.write_bytes(package_webos.ar([("debian-binary", b"2.0\n"), ("control.tar.gz", b""), ("data.tar.gz", data)]))
        return ipk

    def test_every_fault_of_a_packed_file_is_reported_at_once(self):
        host = Path("/bin/true").read_bytes()
        with tempfile.TemporaryDirectory() as folder:
            with self.assertRaises(ValueError) as raised:
                checker.check(self.package(folder, host + b"GLIBC_2.99\0"), "2.28", "9.9.9")
        for fault in ("libSDL2-2.0.so.0 is missing", "nightjar is not for the TV's 32-bit ARM", "version 8.0.2, not 9.9.9",
                      "needs glibc 2.99, above 2.28"):
            self.assertIn(fault, str(raised.exception))

    def test_an_unreadable_program_is_an_error(self):
        with self.assertRaises(subprocess.CalledProcessError):
            checker.readelf(b"not a program")


if __name__ == "__main__":
    unittest.main()
