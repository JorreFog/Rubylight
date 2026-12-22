# Nightjar on Apple TV

[Nightjar docs](index.md) › [Get started](index.md#get-started) · [Building](building.md) · [Code map](code-map.md) · [iOS and iPadOS](ios.md)

Nightjar runs on Apple TV 4K with tvOS 17 or later. It uses the iPhone app’s VideoToolbox decoder, Metal renderer and audio session, with the TV layout shared with webOS. To install it, download `nightjar-tvos-<version>-arm64.ipa` from the [latest release](https://github.com/RamazanKara/nightjar/releases/latest) and re-sign it with an Apple TV provisioning profile using Sideloadly or another compatible tool. Pair the Apple TV with the computer over your network first. With a free Apple ID the signature lasts 7 days, then you have to sign the app again. Releases up to 8.0.1 have no Apple TV package.

## Controls

- Use the Siri Remote’s clickpad to move focus. Press **Select** to open a game or text field. Hold **Select** on a game to see its options.
- Press **Back** (Menu) to go back. During a stream, press **Play/Pause** to open the Control Center.
- Connect an Xbox, DualSense, DualShock 4 or MFi controller with an extended gamepad profile to play. Nightjar keeps the remote out of the PC’s controller list. Button hints follow the remote, game controller or keyboard you used last.

Settings lists each section separately. Apple TV leaves out Workstation Mode, touch controls, microphone and clipboard sharing, USB forwarding, file pickers, PIN setup and battery and mobile data options. When a link needs a browser, Nightjar shows the address so you can open it on another device.

## Where settings are kept

tvOS can clear `Library/Caches/Nightjar` when storage runs low. Nightjar keeps copies of the pairing identity and paired PC list in the Keychain and backs up small preference files in the app’s defaults. At startup it restores missing files. **Anyone using Nightjar on the same Apple TV can use its paired PCs**, including after switching Apple TV profiles.

## Build the IPA

On macOS, install Xcode, Python 3.10 or later and Rust via rustup. Run these commands from the Nightjar directory (`client/` in Rubylight).

```sh
brew install cmake meson ninja pkg-config
xcodebuild -downloadPlatform tvOS
export NIGHTJAR_TVOS_TOOLCHAIN=nightly-2026-12-12
rustup toolchain install "$NIGHTJAR_TVOS_TOOLCHAIN" --profile minimal --component rust-src
cd protocol
python3 desktop/package-ios.py --tvos --ipa
python3 desktop/tests/verify_ios_bundle.py --platform tvos --arch arm64 --max-minos 17.0 target/aarch64-apple-tvos/release/Nightjar-*-tvos-arm64.ipa
```

The `aarch64-apple-tvos` target has no prebuilt standard library. The packager uses nightly Rust with `-Zbuild-std` and builds static media libraries for `appletvos` with `desktop-media/ios-deps.sh`. The [iOS workflow](../.github/workflows/ios.yml) and the [release workflow](../.github/workflows/release.yml) build and verify the ad-hoc-signed IPA in their `tvos` jobs. It requires re-signing before installation.

## Troubleshooting

- If no PCs appear, use **Add PC** to enter an address. Nightjar also browses `_nvstream._tcp` over Bonjour.
- If the signing tool asks for an iPhone profile, check that `DTPlatformName` in the IPA’s `Info.plist` is `appletvos`.
- If the Siri Remote stops responding while a Bluetooth keyboard is connected, use **Control+Option+Shift+Tab** on the keyboard to open the Control Center. Disconnect the keyboard to return to the remote.
- If a 4K TV stays at 1080p after waking, reopen Nightjar once the TV is ready.
