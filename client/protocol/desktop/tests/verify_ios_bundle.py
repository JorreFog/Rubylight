#!/usr/bin/env python3
"""Verify a built iOS/iPadOS or Apple TV Nightjar.app or sideloadable .ipa bundle."""
import argparse
from pathlib import Path
import plistlib
import re
import subprocess
import tempfile
import zipfile

COMMON_KEYS = (
    "CFBundleExecutable",
    "CFBundleIdentifier",
    "CFBundleShortVersionString",
    "CFBundleVersion",
    "LSRequiresIPhoneOS",
    "MinimumOSVersion",
    "GCSupportedGameControllers",
    "NSLocalNetworkUsageDescription",
    "NSBonjourServices",
    "CFBundleURLTypes",
)


REQUIRED_INFO_KEYS = COMMON_KEYS + (
    "UILaunchStoryboardName",
    "CADisableMinimumFrameDurationOnPhone",
    "UIApplicationSupportsIndirectInputEvents",
    "NSMicrophoneUsageDescription",
    "NSCameraUsageDescription",
    "NSPhotoLibraryAddUsageDescription",
)
TVOS_KEYS = COMMON_KEYS + ("DTPlatformName", "DTPlatformVersion", "DTSDKName", "DTSDKBuild")


def parse_version_tuple(version):
    """Normalizes a dotted version string or numeric tuple into `(major, minor, patch)`."""
    if isinstance(version, tuple):
        if not 1 <= len(version) <= 3 or any(not isinstance(n, int) or n < 0 for n in version):
            raise ValueError(f"Invalid version tuple: {version!r}")
        return tuple(list(version) + [0] * (3 - len(version)))
    raw = str(version).strip()
    if not re.fullmatch(r"\d+(?:\.\d+){0,2}", raw):
        raise ValueError(f"Invalid version string: {version!r}")
    parts = [int(n) for n in raw.split(".")]
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts)


def check_info_plist(info, *, platform):
    """Validates required Info.plist keys, entitlements metadata, and platform alignment."""
    tvos = platform == "tvos"
    required = TVOS_KEYS if tvos else REQUIRED_INFO_KEYS
    missing = [key for key in required if key not in info]
    if missing:
        raise ValueError(f"Info.plist is missing required keys: {', '.join(missing)}")
    suffix = "tvos" if tvos else "ios"
    if info["CFBundleIdentifier"] != f"io.github.ramazankara.nightjar.{suffix}":
        raise ValueError(f"Unexpected CFBundleIdentifier: {info['CFBundleIdentifier']}")
    if not info["LSRequiresIPhoneOS"]:
        raise ValueError("LSRequiresIPhoneOS must be true")
    if tvos:
        if info.get("UIDeviceFamily") != [3] or info["DTPlatformName"] != "appletvos":
            raise ValueError("Expected the Apple TV device family and platform")
        if not info["DTSDKBuild"] or info["DTSDKName"] != "appletvos" + info["DTPlatformVersion"]:
            raise ValueError("Expected Apple TV SDK metadata for re-signing")
        profiles = {controller.get("ProfileName") for controller in info["GCSupportedGameControllers"]}
        if not {"MicroGamepad", "ExtendedGamepad"} <= profiles:
            raise ValueError("Both the Siri Remote and extended gamepads must be supported")
    elif not info["CADisableMinimumFrameDurationOnPhone"]:
        raise ValueError("CADisableMinimumFrameDurationOnPhone must be true for 120 Hz ProMotion")
    if "_nvstream._tcp" not in info["NSBonjourServices"]:
        raise ValueError("NSBonjourServices must advertise _nvstream._tcp")
    schemes = [
        scheme
        for entry in info["CFBundleURLTypes"]
        for scheme in entry.get("CFBundleURLSchemes", [])
    ]
    if "rubylight" not in schemes:
        raise ValueError("CFBundleURLTypes must register the rubylight URL scheme")
    supported = info.get("CFBundleSupportedPlatforms") or []
    want_supported = {"device": "iPhoneOS", "simulator": "iPhoneSimulator", "tvos": "AppleTVOS"}[platform]
    if supported != [want_supported]:
        raise ValueError(
            f"CFBundleSupportedPlatforms is {supported}, expected [{want_supported!r}]"
        )


def check_links(binary):
    """Ensures an Apple binary links exclusively against Apple system frameworks and /usr/lib."""
    lines = subprocess.check_output(["otool", "-L", str(binary)], text=True).splitlines()[1:]
    for line in lines:
        name = line.strip().rsplit(" (compatibility version ", 1)[0]
        if not name.startswith(("/usr/lib/", "/System/Library/")):
            raise ValueError(f"{binary.name} links a non-system dynamic library: {name}")


def check_vtool(binary, *, platform, max_minos):
    """Verifies Mach-O platform and deployment target ceiling."""
    text = subprocess.check_output(["vtool", "-show-build", str(binary)], text=True)
    plat_match = re.search(r"^\s*platform\s+(\S+)", text, re.MULTILINE)
    minos_match = re.search(r"^\s*minos\s+([0-9.]+)", text, re.MULTILINE)
    if not plat_match or not minos_match:
        raise ValueError(f"Could not parse vtool -show-build output:\n{text}")
    got_plat = plat_match.group(1).upper()
    want_plat = {"device": "IOS", "simulator": "IOSSIMULATOR", "tvos": "TVOS"}[platform]
    if got_plat != want_plat:
        raise ValueError(f"{binary.name} has Mach-O platform {got_plat}, expected {want_plat}")
    got_minos = parse_version_tuple(minos_match.group(1))
    allowed_minos = parse_version_tuple(max_minos)
    if got_minos > allowed_minos:
        raise ValueError(f"{binary.name} minos {got_minos} exceeds allowed {allowed_minos}")


def verify_app(app_path, *, platform, arch, max_minos=(16, 0, 0)):
    app = Path(app_path)
    if not app.is_dir():
        raise ValueError(f"{app} is not an .app directory")
    if (app / "Contents").exists():
        raise ValueError(f"{app} uses a macOS Contents/ layout instead of flat iOS bundle layout")

    subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], check=True)

    info_path = app / "Info.plist"
    if not info_path.is_file():
        raise ValueError(f"{app} is missing Info.plist")
    info = plistlib.loads(info_path.read_bytes())
    check_info_plist(info, platform=platform)

    binary = app / info["CFBundleExecutable"]
    if not binary.is_file():
        raise ValueError(f"{app} is missing executable {binary.name}")

    slices = subprocess.check_output(["lipo", "-archs", str(binary)], text=True).split()
    if slices != [arch]:
        raise ValueError(f"{binary.name}: expected [{arch}], found {slices}")
    check_vtool(binary, platform=platform, max_minos=max_minos)
    check_links(binary)

    if platform != "tvos":
        storyboardc = app / f"{info['UILaunchStoryboardName']}.storyboardc"
        if not storyboardc.is_dir():
            raise ValueError(f"{app} is missing compiled launch storyboard {storyboardc.name}")
    if not (app / "Assets.car").is_file() and (platform == "tvos" or not (app / "AppIcon-1024.png").is_file()):
        raise ValueError(f"{app} is missing Assets.car and fallback AppIcon PNGs")

    patches = Path(__file__).resolve().parents[2] / "desktop-media/ffmpeg-patches/macos"
    missing_patches = [
        p.name for p in sorted(patches.glob("*.patch"))
        if not (app / "Licenses/FFmpeg" / p.name).is_file()
    ]
    if missing_patches:
        raise ValueError(f"FFmpeg is bundled without its patches: {', '.join(missing_patches)}")
    for notice in (
        "Nightjar-GPL-3.0.txt",
        "Figtree-OFL.txt",
        "NOTICE-SONORA.txt",
        "NOTICE-DECODERS.txt",
        "libde265/COPYING",
        "pyrowave_notices.txt",
        "NOTICE-FSR1.txt",
        "NOTICE-SGSR1.txt",
        "media-sources.sh",
    ):
        if not (app / "Licenses" / notice).is_file():
            raise ValueError(f"{app} is missing Licenses/{notice}")

    print(
        f"Verified {platform} {arch} bundle: Nightjar {info['CFBundleShortVersionString']} "
        f"(minimum OS {info['MinimumOSVersion']})"
    )


def verify_ipa(ipa_path, *, platform, arch, max_minos=(16, 0, 0)):
    ipa = Path(ipa_path)
    if not ipa.is_file():
        raise ValueError(f"{ipa} does not exist")
    with tempfile.TemporaryDirectory(prefix="Nightjar ipa verify ") as tmp:
        with zipfile.ZipFile(ipa) as zf:
            names = zf.namelist()
            if not any(n.startswith("Payload/Nightjar.app/") for n in names):
                raise ValueError(f"{ipa.name} does not contain Payload/Nightjar.app/")
        # Use ditto on macOS so Unix executable bits and symlinks survive extraction for codesign.
        subprocess.run(["ditto", "-x", "-k", str(ipa), tmp], check=True)
        verify_app(
            Path(tmp) / "Payload/Nightjar.app",
            platform=platform,
            arch=arch,
            max_minos=max_minos,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", type=Path, help="path to Nightjar.app or Nightjar-*.ipa")
    parser.add_argument(
        "--platform",
        choices=("device", "simulator", "tvos"),
        default="device",
        help="expected Mach-O platform (device=IOS, simulator=IOSSIMULATOR, tvos=TVOS)",
    )
    parser.add_argument("--arch", choices=("arm64", "x86_64"), default="arm64")
    parser.add_argument("--max-minos", default="16.0")
    args = parser.parse_args()
    max_minos = parse_version_tuple(args.max_minos)
    if args.target.suffix.lower() == ".ipa":
        verify_ipa(args.target, platform=args.platform, arch=args.arch, max_minos=max_minos)
    else:
        verify_app(args.target, platform=args.platform, arch=args.arch, max_minos=max_minos)


if __name__ == "__main__":
    main()
