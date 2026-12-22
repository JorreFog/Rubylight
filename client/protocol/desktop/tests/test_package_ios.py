"""Cross-platform unit tests for iOS packaging metadata, storyboard XML, icons, and verifier checks."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock
import xml.etree.ElementTree as ET

DESKTOP = Path(__file__).resolve().parent.parent


def _load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


package_ios = _load_module("package_ios", DESKTOP / "package-ios.py")
verify_ios_bundle = _load_module("verify_ios_bundle", DESKTOP / "tests/verify_ios_bundle.py")


class IosPackagingTests(unittest.TestCase):
    def test_static_decoder_notices_ship_with_the_bundle(self):
        with tempfile.TemporaryDirectory() as work:
            prefix = Path(work) / "prefix"
            notices = Path(work) / "Nightjar.app/Licenses"
            codec = prefix / "licenses/libde265/COPYING"
            codec.parent.mkdir(parents=True)
            codec.write_bytes(b"libde265 license")
            package_ios.copy_licenses(notices, prefix)
            self.assertEqual((notices / "libde265/COPYING").read_bytes(), codec.read_bytes())
            text = (notices / "NOTICE-DECODERS.txt").read_text(encoding="utf-8")
            self.assertEqual(text, (DESKTOP / "assets/NOTICE-DECODERS.txt").read_text(encoding="utf-8"))
            for author in ("The ChromiumOS Authors", "Internet Security Research Group", "Cisco Systems", "Ralf Biedert"):
                self.assertIn(author, text)

    def test_apple_tv_device_metadata_and_signer_platform(self):
        spec = package_ios.PLATFORMS["tvos"]
        self.assertEqual(spec["default_deploy"], "17.0")
        self.assertEqual(spec["cargo_args"], ["-Zbuild-std=std,panic_abort"])
        self.assertEqual(package_ios.PLATFORMS["ios"]["cargo_args"], [])
        sdk = spec["sdks"][0]
        triple = package_ios.RUST_TARGETS[sdk, "arm64"]
        self.assertEqual(triple, "aarch64-apple-tvos")
        env = package_ios.ios_build_env({}, triple, "17.0", spec["deploy_env"])
        self.assertEqual(env, {"TVOS_DEPLOYMENT_TARGET": "17.0"})
        info = package_ios.build_info_plist("7.9.4", "17.0", simulator=False, platform="tvos")
        with mock.patch.object(package_ios, "output", side_effect=["27.0", "test-build"]):
            info.update(package_ios.sdk_build_keys(sdk))
        verify_ios_bundle.check_info_plist(info, platform="tvos")
        self.assertNotIn("NSMicrophoneUsageDescription", info)
        self.assertNotIn("NSCameraUsageDescription", info)
        for key, wrong in (("DTPlatformName", "iphoneos"), ("UIDeviceFamily", [1, 2]),
                           ("CFBundleSupportedPlatforms", ["iPhoneOS"]), ("GCSupportedGameControllers", [])):
            with self.subTest(key=key), self.assertRaises(ValueError):
                verify_ios_bundle.check_info_plist({**info, key: wrong}, platform="tvos")

    def test_apple_tv_bundle_rejects_an_ios_binary_or_newer_minimum(self):
        for platform, minimum in (("TVOS", "17.0"), ("IOS", "17.0"), ("TVOS", "18.0")):
            build = f"platform {platform}\nminos {minimum}\n"
            with mock.patch.object(verify_ios_bundle.subprocess, "check_output", return_value=build):
                if platform == "TVOS" and minimum == "17.0":
                    verify_ios_bundle.check_vtool(Path("nightjar"), platform="tvos", max_minos="17.0")
                else:
                    with self.assertRaises(ValueError):
                        verify_ios_bundle.check_vtool(Path("nightjar"), platform="tvos", max_minos="17.0")

    def test_only_intel_simulator_needs_portable_openh264(self):
        base = {"PATH": "/usr/bin"}
        intel = package_ios.ios_build_env(base, "x86_64-apple-ios", "16.0")
        self.assertEqual(intel["OPENH264_NO_ASM"], "1")
        self.assertEqual(intel["IPHONEOS_DEPLOYMENT_TARGET"], "16.0")
        self.assertEqual(intel["PATH"], base["PATH"])
        self.assertNotIn("OPENH264_NO_ASM", base)
        for triple in ("aarch64-apple-ios", "aarch64-apple-ios-sim"):
            self.assertNotIn("OPENH264_NO_ASM", package_ios.ios_build_env(base, triple, "16.0"))

    def test_launch_screen_storyboard_is_valid_xml_with_obsidian_ruby_background(self):
        root = ET.fromstring(package_ios.LAUNCH_SCREEN_STORYBOARD)
        self.assertEqual(root.tag, "document")
        self.assertEqual(root.attrib.get("launchScreen"), "YES")
        colors = list(root.iter("color"))
        self.assertTrue(colors, "storyboard must declare a background color")

    def test_device_and_simulator_info_plists_pass_verifier(self):
        dev = package_ios.build_info_plist("7.5.1", "16.0", simulator=False)
        verify_ios_bundle.check_info_plist(dev, platform="device")
        self.assertEqual(dev["CFBundleSupportedPlatforms"], ["iPhoneOS"])
        self.assertEqual(dev["UIDeviceFamily"], [1, 2])
        # iOS ends an app without this text when Save Video is chosen in its share sheet.
        self.assertTrue(dev["NSPhotoLibraryAddUsageDescription"])

        sim = package_ios.build_info_plist("7.5.1-rc.1", "16.0", simulator=True)
        verify_ios_bundle.check_info_plist(sim, platform="simulator")
        self.assertEqual(sim["CFBundleSupportedPlatforms"], ["iPhoneSimulator"])
        self.assertEqual(sim["CFBundleVersion"], "7.5.1")

    def test_info_plist_verifier_rejects_mismatched_platform_or_missing_keys(self):
        dev = package_ios.build_info_plist("7.5.1", "16.0", simulator=False)
        with self.assertRaises(ValueError):
            verify_ios_bundle.check_info_plist(dev, platform="simulator")
        broken = dict(dev)
        del broken["CADisableMinimumFrameDurationOnPhone"]
        with self.assertRaises(ValueError):
            verify_ios_bundle.check_info_plist(broken, platform="device")

    def test_committed_ios_icons_exist_and_have_no_alpha_channel(self):
        icons_dir = DESKTOP / "packaging/icons/ios"
        for size in (120, 152, 167, 180, 1024):
            path = icons_dir / f"{size}.png"
            self.assertTrue(path.is_file(), f"missing iOS icon {path}")
            data = path.read_bytes()
            self.assertTrue(data.startswith(b"\x89PNG\r\n\x1a\n"))
            # PNG IHDR: bytes 16..20 width, 20..24 height, byte 25 color type (2 = RGB, no alpha).
            width = int.from_bytes(data[16:20], "big")
            height = int.from_bytes(data[20:24], "big")
            color_type = data[25]
            self.assertEqual((width, height), (size, size))
            self.assertEqual(color_type, 2, f"{path.name} must be opaque RGB (color_type=2), got {color_type}")

    def test_version_tuple_normalization_across_packager_and_verifier(self):
        cases = [
            ("16", (16, 0, 0)),
            ("16.0", (16, 0, 0)),
            ("16.4.1", (16, 4, 1)),
            ("17.2.0", (17, 2, 0)),
        ]
        for raw, expected in cases:
            self.assertEqual(package_ios.parse_version_tuple(raw), expected)
            self.assertEqual(verify_ios_bundle.parse_version_tuple(raw), expected)
        self.assertEqual(verify_ios_bundle.parse_version_tuple((16, 0)), (16, 0, 0))
        self.assertLessEqual(
            package_ios.parse_version_tuple("16.0"),
            package_ios.parse_version_tuple("16.0.0"),
        )
        self.assertLess(
            package_ios.parse_version_tuple("16.0.0"),
            package_ios.parse_version_tuple("16.4.1"),
        )
        for bad in ("", "16.0.0.1", "ios16", "16.-1"):
            with self.assertRaises(ValueError):
                package_ios.parse_version_tuple(bad)
            with self.assertRaises(ValueError):
                verify_ios_bundle.parse_version_tuple(bad)

    def test_info_plist_omits_icon_name_in_fallback_mode_without_asset_catalog(self):
        with_car = package_ios.build_info_plist(
            "7.5.1", "16.0", simulator=False, has_asset_catalog=True
        )
        self.assertEqual(with_car.get("CFBundleIconName"), "AppIcon")

        fallback_icons = {
            "CFBundleIcons": {
                "CFBundlePrimaryIcon": {
                    "CFBundleIconFiles": ["AppIcon-120", "AppIcon-180", "AppIcon-1024"],
                }
            },
            "CFBundleIcons~ipad": {
                "CFBundlePrimaryIcon": {
                    "CFBundleIconFiles": ["AppIcon-152", "AppIcon-167", "AppIcon-1024"],
                }
            },
        }
        without_car = package_ios.build_info_plist(
            "7.5.1",
            "16.0",
            simulator=False,
            extra_icon_plist=fallback_icons,
            has_asset_catalog=False,
        )
        self.assertNotIn("CFBundleIconName", without_car)
        self.assertIn("CFBundleIcons", without_car)
        self.assertIn("CFBundleIcons~ipad", without_car)
        verify_ios_bundle.check_info_plist(without_car, platform="device")

    def test_parse_ios_prefix_uses_tagged_line_ignoring_trailing_noise(self):
        log = "\n".join(
            [
                "ios-deps: SDL patch applied: metal-command-queue.patch",
                "NIGHTJAR_IOS_PREFIX=/tmp/nightjar/ios-native/iphoneos-arm64-16.0-abc123/prefix",
                "warning: some trailing stderr message",
            ]
        )
        self.assertEqual(
            package_ios.parse_ios_prefix(log),
            Path("/tmp/nightjar/ios-native/iphoneos-arm64-16.0-abc123/prefix"),
        )
        with self.assertRaises(RuntimeError):
            package_ios.parse_ios_prefix("no prefix tag here\n/tmp/just-a-line\n")


if __name__ == "__main__":
    unittest.main()
