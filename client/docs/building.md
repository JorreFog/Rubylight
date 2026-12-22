# Building Nightjar

[Nightjar docs](index.md) › [For developers](index.md#for-developers)

## Install a published or development build

This page covers the Android app and the release workflow. The desktop client for Windows, Linux and macOS has its own [install](../protocol/desktop/README.md#installing) and [build](../protocol/desktop/README.md#building) steps, with the Mac's [build and verification](../protocol/desktop/README.md#macos) in the same guide.

Get published APKs from [Nightjar releases](https://github.com/RamazanKara/nightjar/releases), or build one yourself as described below. Open the APK on Android 7.1 or newer and allow installation from the app opening it; no root is needed. With USB debugging enabled, `adb install -r app-debug.apk` also installs it.

Updates require the same signing key. Debug APKs built on different machines use different keys; changing keys requires uninstalling the old app, which removes settings and pairing identity. The normal package ID remains `com.butterpollo.client`; debug builds use `com.butterpollo.client.debug` and a `(Debug)` label.

## Toolchain and source

Use JDK 21 and the Android SDK/NDK already installed on your machine. Android 16 Robolectric tests require JDK 21. The repository pins compile SDK 37, target SDK 36, minimum SDK 25, NDK `29.0.14206865`, Android Gradle Plugin `9.4.0` and Gradle `9.7.1`. Check [app/build.gradle](../app/build.gradle), [build.gradle](../build.gradle) and the [wrapper configuration](../gradle/wrapper/gradle-wrapper.properties) when updating the toolchain.

The SDK Manager package for compile SDK 37 is `platforms;android-37.0`, not `platforms;android-37`. Install it together with `build-tools;36.0.0`, `platform-tools` and `ndk;29.0.14206865` when preparing a clean build environment.

Clone the Android repository with its native submodules:

```sh
git clone --recurse-submodules https://github.com/RamazanKara/nightjar.git
cd nightjar
```

For an existing checkout:

```sh
git submodule update --init --recursive --jobs 2
```

[.gitmodules](../.gitmodules) identifies the native core submodule; recursive initialization includes its dependencies. Use a Windows JDK and Windows SDK for PowerShell, or Linux toolchains when building inside WSL. Set `JAVA_HOME` to the installed JDK 21 directory and `ANDROID_HOME` to the installed SDK, or use `sdk.dir` in untracked `local.properties`. SDK licenses and the pinned SDK/NDK must already be available.

## Build and tests

From the repository root in PowerShell:

```powershell
.\gradlew.bat --no-daemon --max-workers=2 :app:assembleDebug :app:lintDebug :app:testDebugUnitTest
```

On Linux/macOS:

```sh
bash gradlew --no-daemon --max-workers=2 :app:assembleDebug :app:lintDebug :app:testDebugUnitTest
```

`--no-daemon` avoids retaining a build daemon and `--max-workers=2` limits Gradle workers. Native make and unit-test forks are also capped at two in the app build (`-PunitTestForks=N` changes the forks; each takes up to 2 GB, and on CI's four cores four forks were slower than two). Add `--offline` only when the wrapper distribution and dependencies are cached; it does not supply missing artifacts. For a smaller arm64-only APK, add `-PabiFilters=arm64-v8a`; comma-separated ABI values are also accepted.

With the local build cache on (`org.gradle.caching=true` in `~/.gradle/gradle.properties`), another checkout or a clean build takes compiled classes and the Rust engine from the cache. A cold arm64 debug build and unit-test run in a second checkout dropped from 139 to 58 s.

The JVM suite includes Robolectric tests. Reports go to `app/build/reports/tests/testDebugUnitTest/index.html` and `app/build/reports/lint-results-debug.html`. A failed lint/test task is a failed check even when assembly succeeds.

CI distributes the suite across four workers using [measured class times](../app/test-shard-timings.properties). Add `-PtestShard=1/4` to run the first shard locally. New classes get an estimated weight until the next refresh. To refresh the weights, run `bash gradlew :app:testDebugUnitTest --rerun-tasks` without a shard or test filter, then `python3 scripts/update_test_shard_timings.py`. If you use a custom build directory, pass its `test-results` directory to the script.

The full CI validation build uses `-PrustProfile=android-ci` for the JNI libraries and runs `:app:lintRelease` in a separate job. Prerelease APKs and published builds keep the release profile.

CI rebuilds the Rust protocol libraries from source and runs all native regression tests on Linux, including ASan/UBSan and the production Rust parser:

```sh
bash scripts/test-native.sh
```

Independent native cases and differential seeds run in parallel. Set `TEST_NATIVE_JOBS=1` for serial output or choose a positive worker count to limit CPU use.

This requires a C/C++ compiler, OpenSSL development headers, Vulkan headers (from `ANDROID_NDK_HOME` or the system) and Rust. Gradle and the native runner apply the checked-in native fixes before compiling and fail if the patches do not apply. [The Android workflow](../.github/workflows/android.yml) runs in parallel jobs: the documentation checks below; the desktop client's tests and Clippy on Linux; a build of the debug and release APKs, uploading the debug APK as the `nightjar-debug` artifact; lint of debug and release; unit tests; and `scripts/test-native.sh`. Run by hand with a `prerelease_tag`, it also runs the emulator smoke test below and publishes a debug-signed arm64 APK as that prerelease. [The macOS workflow](../.github/workflows/macos.yml) builds, tests and packages the desktop client on Apple Silicon and Intel. [The iOS workflow](../.github/workflows/ios.yml) builds and verifies the release `.ipa` and simulator `.app` and launches Nightjar in the iOS Simulator. The optional [emulator smoke script](../scripts/emulator-smoke.py) requires an already configured Android SDK, Python and its expected AVD.

### UI smoke captures

`python scripts/emulator-smoke.py` runs a UI smoke test against a debug build in a disposable, headless emulator (the `sunset` Android 35 AVD by default). It installs the APK, serves a loopback server-info fixture, and walks pairing (PIN, one-time PIN, host details, manual addresses), PC profiles, every settings section, search, the PC menu, the bundled Help and global reset. Each run checks that the top app bar and content clear the system bars, that D-pad focus reaches Settings or Help from the home content, and that the app's crash buffer stays empty. The fixture holds the PIN prompt open; no pairing completes and no stream starts.

| Option | Effect |
| --- | --- |
| `--apk PATH` | Install another APK (default: the debug build). |
| `--avd NAME` or `NIGHTJAR_AVD` | Use another rootable Google APIs AVD. |
| `--port 5556` | Use another even console port from 5554 to 5682. The script refuses to replace an emulator already on its port and stops only its own. |
| `NIGHTJAR_EMULATOR_GPU`, `NIGHTJAR_BOOT_TIMEOUT` | Emulator GPU mode (default `swiftshader`) and boot timeout in seconds (default 180). |
| `--ui-only` | Run only the viewport matrix, without profile persistence and import validation. |
| `--ui-case NAME` | Select viewports, repeatable: `393dp-font-1`, `412dp-font-1`, `393dp-font-1.3`, `393dp-font-2`, `393dp-font-2-landscape`. |
| `--debug-only` | Run only the demo library, overlay and stream-menu fixtures; needs a debug APK and cannot be combined with `--ui-only` or `--ui-case`. |
| `--output-dir DIR` | Write screenshots and logs under `DIR` instead of the repository. |

The viewport matrix covers 393 dp and 412 dp at the default font size, and 393 dp at font scales 1.3 and 2.0, including landscape at 2.0; it checks screenshot dimensions, UI-tree rotation, and touch targets of at least 48 dp. Debug builds also exercise the demo home and library, library search through rotation, the performance overlay in all three modes, the first-stream hint, the on-screen gamepad and the real stream menu in each rotation, including its distance from display cutouts. Screenshots go to `docs/screenshots/ui-v2/`; UI dumps and logcat to `app/build/emulator-smoke/`.

Emulator runs verify layout and navigation. Decoder, custom GPU driver and latency behavior need a live stream on the target device.

## Variants and outputs

| Task | Package / output |
| --- | --- |
| `:app:assembleDebug` | `app/build/outputs/apk/debug/app-debug.apk` (`com.butterpollo.client.debug`) |
| `:app:assembleRelease` | `app/build/outputs/apk/release/app-release.apk` (`com.butterpollo.client`) |
| `:app:bundleRelease` | `app/build/outputs/bundle/release/app-release.aab` (`com.butterpollo.client`) |
| `protocol/build-webos.sh` | `protocol/target/webos/com.butterpollo.nightjar_<version>_arm.ipk`, the LG webOS app; needs rustup and zig ([Nightjar on LG webOS TVs](webos.md)). |
| `protocol/desktop/package-ios.py --ipa` | `protocol/target/aarch64-apple-ios/release/Nightjar-<version>-ios-arm64.ipa`, the iOS / iPadOS app; needs macOS, Xcode and `aarch64-apple-ios` ([Nightjar on iOS and iPadOS](ios.md)). |

For Google Play or another store that updates the app itself, add `-PgithubUpdates=false` to the release build: it hides the in-app updater and removes `REQUEST_INSTALL_PACKAGES` from the manifest (`app/src/store`). Every release build checks its merged manifest: the GitHub build must keep that permission, the store build must not have it.

Release builds enable R8 shrinking. The source namespace remains `com.limelight`; it is distinct from the Android package ID. The packaged locales are listed in `localeFilters` in `app/build.gradle` and in `app/src/main/res/xml/locales_config.xml`; see [translations](TRANSLATIONS.md).

## Release signing

The signing hook in [app/build.gradle](../app/build.gradle) reads these four values:

| Environment variable | Root `keystore.properties` entry |
| --- | --- |
| `BP_KEYSTORE` | `storeFile` |
| `BP_KEYSTORE_PASSWORD` | `storePassword` |
| `BP_KEY_ALIAS` | `keyAlias` |
| `BP_KEY_PASSWORD` | `keyPassword` |

Each nonempty environment variable overrides its matching property. Supply all four values using the existing release key. Relative keystore paths resolve from the repository root; use forward slashes in Windows property paths. The properties file and `*.jks`, `*.keystore`, `*.p12` and `*.pfx` files are ignored by Git. Never commit signing keys or passwords, regardless of filename.

Release builds require a dedicated signing key. Missing or partial signing configuration and the standard Android debug key fail the build, including when using the artifact helpers. CI uses a disposable validation key for minified build tests; it never publishes those release APKs. Updates must use the installed app's signing identity.

Create a signing key once and retain it for future updates. JDK 21 supplies `keytool`; it prompts for the keystore password:

```sh
keytool -genkeypair -keystore nightjar.keystore -alias nightjar -keyalg RSA -keysize 3072 -validity 10000
```

An unsigned APK produced outside the normal Gradle signing path cannot be installed directly. With Android SDK Build Tools on your PATH, copy it to `nightjar-unsigned.apk`, align it, sign with the same key and verify:

```sh
zipalign -P 16 -f 4 nightjar-unsigned.apk nightjar-aligned.apk
apksigner sign --ks nightjar.keystore --ks-key-alias nightjar --out nightjar.apk nightjar-aligned.apk
apksigner verify --verbose nightjar.apk
adb install -r nightjar.apk
```

See Android's [APK signing instructions](https://developer.android.com/tools/apksigner).

Build the release APK and bundle directly:

```powershell
.\gradlew.bat --no-daemon --max-workers=2 :app:assembleRelease :app:bundleRelease :app:lintRelease :app:testDebugUnitTest
```

Or use the artifact helper, which runs release lint and unit tests before building:

```powershell
.\scripts\build-release.ps1
```

The Linux helper is `bash scripts/build-release.sh`. Both helpers lint and build the universal APK and Play bundle with all four default ABIs (`arm64-v8a`, `armeabi-v7a`, `x86`, `x86_64`), then print SHA-256 hashes and byte sizes for both artifacts. They stop on validation/build failure and do not publish. Single-ABI builds are for explicit device testing, not the default downloadable release. Preserve `app/build/outputs/mapping/release/mapping.txt` and native debug symbols for the matching release.

Releases are built and signed by [`release.yml`](../.github/workflows/release.yml) when a `v*` tag is pushed (see below); publishing locally with `gh release create` and the release key also works. Test prereleases carry a debug-signed arm64 APK, `nightjar-arm64-debug.apk`, with the separate debug package ID and are never marked Latest.

### Release candidates

Rubylight's CI mirrors `client/` here once Nightjar's checks passed on its main (`nightjar-mirror.yml` in RamazanKara/Rubylight) and starts a release candidate (`rc.yml`, `.github/scripts/rc.mjs`): the prerelease `v<X.Y.Z>-rc.<N>`, where `X.Y.Z` is `versionName`, or the patch after it once that is released, and `N` counts the commits since the latest full release, so Rubylight's RC of the same commit has the same version. A push without app changes (docs, notes, `.github`) gets no RC. Its tag points at a commit outside `main` that only sets `versionName` to the RC's version, so the apps report it, and `release.yml` builds, signs and publishes it like any release, with the commits since the previous release, RC or full, as its text. When commits land close together, only the newest one's RC is built. In-app updates and Google Play never take a prerelease. RCs stay until the next full release, whose run removes them and their tags. Full releases stay manual.

### Releasing from CI

Pushing a tag such as `v4.0.1` first checks that the tag equals `v` plus `versionName` in `app/build.gradle`, then runs fifteen jobs (including `preflight`, `sign-windows`, `webos`, `play`, and `pages-repos` alongside the builds below):

- **`desktop-windows` and `desktop-linux`** build the desktop client with `protocol/desktop/package-windows.ps1` and `package-linux.sh`, including the PyroWave SDK (`scripts/build-pyrowave-sdk.*`, pinned by `protocol/desktop-media/pyrowave-sdk.pin`; patch 0002 and the Windows build script come from the public Rubylight repository at the `RUBYLIGHT_SHA` in `release.yml`), and check that each unpacked package loads it. The Windows job runs natively for x86_64 (`windows-latest`, MSYS2 UCRT64 and Rust's GNU toolchain) and ARM64 (`windows-11-arm`, MSYS2 CLANGARM64 and Rust's gnullvm toolchain); both packages and installers must pass. The Linux job runs for x86_64 and aarch64 and installs and starts the packages in clean distributions; a failed aarch64 leg leaves a warning and the release ships without it.
- **`desktop-macos` and `desktop-macos-universal`** build the release `Nightjar.app` with `protocol/desktop/package-macos.py --zip` for Apple Silicon (with `--pyrowave-metal`) and Intel, both on an Apple Silicon runner (`macos-26`). They check and launch the Apple Silicon slice, inspect the cross-built Intel slice without starting it, and merge them with `protocol/desktop/package-macos-universal.py` into a single Universal `.dmg` (`nightjar-desktop-<version>-macos-universal.dmg`) containing `Nightjar.app` and an `Applications` shortcut. The app carries an ad-hoc signature and is not notarized.
- **`webos`** builds the LG webOS TV package (`com.butterpollo.nightjar_<version>_arm.ipk`) with `protocol/build-webos.sh`.
- **`webos44`** builds the separate package for webOS 4.4 TVs (`com.butterpollo.nightjar_<version>_arm-webos44.ipk`). It is optional: without it the release goes out with a warning. Release candidates never carry it.
- **`ios`** builds the universal iOS & iPadOS 16+ `.ipa` (`nightjar-ios-<version>-arm64.ipa`) with `protocol/desktop/package-ios.py --ipa` and verifies it with `protocol/desktop/tests/verify_ios_bundle.py`. The app carries an ad-hoc signature for sideloading via AltStore, SideStore, Sideloadly or Xcode.
- **`tvos`** builds the Apple TV `.ipa` (`nightjar-tvos-<version>-arm64.ipa`) the same way. It is optional: without it the release goes out with a warning. It starts after `ios`, so that it can't take the last Mac runner from it. If GitHub finds no runner for `tvos` at all, the run ends as failed although everything else passed, and a dry run like that is not promoted by the tag: start a new one.
- **`webos` and `webos44`** build the LG packages for webOS 5 and later and for webOS 4.4 with `.github/actions/webos-package`, which also checks that the programs and libraries in the finished `.ipk` fit the TV. Rubylight's CI (`nightjar-webos.yml`) builds both the same way on every push, with quicker linking. `webos44` is optional.
- **`decky`** builds the Decky Loader plugin from `decky/package-lock.json` and packs `nightjar-decky.zip` with `decky/package_plugin.py`. It is optional: without it the release goes out with a warning, and DeckyHub keeps offering the previous plugin.
- **`android`**, beside the desktop jobs, builds the APK and the Google Play bundle with the release key, and checks that both are signed with the Nightjar certificate (SHA-256 `312ed322c7c29d1aec4fae4a3979ebcb557af44d821d7f4746c0968548eb630b`) and that the APK's ID is `com.butterpollo.client`. It hands them to `release` as an artifact kept for five days.
- **`release`** waits for the other jobs, so a failed required build publishes nothing, and publishes their files.

A stable dry run requires both the macOS disk image and the iOS package. If GitHub cannot assign a Mac runner and every failed job stopped before starting for that reason, [Retry unavailable Apple release runners](../.github/workflows/retry-apple-runner.yml) requests up to three retries on the same run. This covers main dry runs, stable tag pushes and release candidates dispatched by the RC workflow. A newer RC or stable tag run stops retries for an older candidate. Successful builds stay in place. If capacity is still unavailable, use **Re-run failed jobs** on the original run. Wait for a successful dry run before tagging.

Prereleases can ship without Apple packages. A manual stable tag publication can also override the package check with `allow_incomplete`. The override never qualifies an incomplete dry run for promotion.

The release then receives these assets:

| Asset | Contents |
| --- | --- |
| `nightjar.apk`, `nightjar-<version>.apk` | The universal Android APK, also under a fixed name so `releases/latest/download/nightjar.apk` always serves the latest release |
| `nightjar-<version>.aab` | The Android bundle for Google Play (built with `-PgithubUpdates=false`: no in-app updater, no install permission) |
| `nightjar-<version>-mapping.txt`, `nightjar-<version>-play-mapping.txt`, `nightjar-<version>-native-debug-symbols.zip` | R8 mappings of the APK and of the bundle, and their native symbols, for reading crash traces |
| `nightjar-desktop-<version>-windows-<x86_64 or arm64>-setup.exe`, `…-windows-<x86_64 or arm64>.zip` | The Windows installer and portable archive, for x64 and ARM64 PCs |
| `nightjar-desktop-<version>-linux-<x86_64 or aarch64>.deb`, `.rpm`, `.tar.gz`, `nightjar-desktop-<version>-<x86_64 or aarch64>.AppImage`, `.flatpak` | The Linux packages |
| `nightjar-desktop-<version>-macos-universal.dmg` | Universal `Nightjar.app` disk image for Apple Silicon and Intel Macs |
| `nightjar-ios-<version>-arm64.ipa` | Universal iOS & iPadOS 16+ sideloadable `.ipa` (ad-hoc signed; re-signed by AltStore, SideStore, Sideloadly or Xcode) |
| `nightjar-tvos-<version>-arm64.ipa` | Apple TV 4K sideloadable `.ipa` (ad-hoc signed; needs re-signing with an Apple TV profile) |
| `nightjar-decky.zip` | The Decky Loader plugin for Steam Deck, when the release includes it. The name is fixed, so `releases/latest/download/nightjar-decky.zip` serves it from the latest release; if that one lacks it, the address answers 404 |
| `SHA256SUMS-<version>.txt` | SHA-256 of every file above |

A tag with a `-` suffix publishes a prerelease that is not marked Latest. CI replaces assets only on a draft release; on a published release it refuses to overwrite an existing asset. If the release does not exist, the workflow creates it using the matching `## New in <version>` section of `RELEASE_NOTES.md` via `scripts/extract_release_notes.py` (falling back to the Play changelog in `fastlane/metadata/android/en-US/changelogs/<versionCode>.txt`, or the signing note alone if neither exists); you can still adjust the body afterwards with `gh release edit <tag> --notes-file <file>`. The release job does not run tests, so tag a commit whose `android.yml` run on main is green. Running the workflow by hand with `dry_run` (the default) builds and verifies everything without publishing; do that before the first real tag of a release.

It needs four repository secrets (Settings, Secrets and variables, Actions) and fails with a message naming any that is missing:

| Secret | Value |
| --- | --- |
| `NIGHTJAR_KEYSTORE_B64` | the release keystore file, base64-encoded |
| `NIGHTJAR_KEYSTORE_PASSWORD` | `storePassword` from `keystore.properties` |
| `NIGHTJAR_KEY_ALIAS` | `keyAlias` from `keystore.properties` |
| `NIGHTJAR_KEY_PASSWORD` | `keyPassword` from `keystore.properties` |

Set them with the GitHub CLI so no value lands in the shell history: pipe the keystore in from a file, and let `gh secret set` prompt for the rest.

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("C:\path\to\release-keystore")) | gh secret set NIGHTJAR_KEYSTORE_B64 -R RamazanKara/nightjar
gh secret set NIGHTJAR_KEYSTORE_PASSWORD -R RamazanKara/nightjar   # prompts
gh secret set NIGHTJAR_KEY_ALIAS -R RamazanKara/nightjar           # prompts
gh secret set NIGHTJAR_KEY_PASSWORD -R RamazanKara/nightjar        # prompts
```

The workflow passes them to Gradle as the `BP_*` variables above, so local builds and `keystore.properties` are unchanged, and it deletes the decoded keystore as soon as the build is verified.

**Dry run first.** Before the first real tag (and after changing the secrets or the workflow), start the workflow by hand from main: `gh workflow run release.yml -R RamazanKara/nightjar -f dry_run=true`, or Actions, Release, Run workflow. It checks the secrets, decodes the keystore, builds, verifies the signatures and app IDs and deletes the keystore, but publishes nothing. Only a tag push (or a manual run on a tag with `dry_run` off) publishes.

**Signing the Windows files.** With the repository variable `CERTUM_SIGNING` set to `true`, the `sign-windows` job signs both Windows builds with the maintainer's Certum certificate before `release` writes the hashes: on one x64 runner it logs in to SimplySign (`scripts/certum-login.ps1`, with the `release-signing` environment's secrets), signs `nightjar.exe` and the unsigned runtime DLLs in each zip and rebuilds both installers signed (`scripts/sign-windows-release.ps1 -From`), and runs the install test on the signed x86_64 one. A dry run signs too, so it tests the login. If signing fails, nothing is published. By hand, on a PC where SimplySign Desktop is connected, `.\scripts\sign-windows-release.ps1 -Tag v<version>` signs an unsigned draft's Windows files and replaces them and `SHA256SUMS-<version>.txt`.

Use only trusted Nightjar builds as signing inputs. Before signing, `scripts/windows-release-payload.ps1` checks both ZIP inventories and the architecture and file type of each binary. Review the lists when dependencies or notices change. Valid embedded DLL signatures stay intact. The signing script checks new signatures against the signing certificate and requires timestamps in the repacked ZIPs before building the installers. The PyroWave build record describes the SDK before signing. Use `pwsh ./scripts/test-windows-release-payload.ps1` for offline tests or add `-From <folder> -Version <version>` to check both ZIPs without signing.

### Refresh the release feeds

If GitHub has the latest stable release but Flatpak, LG webOS or the Homebrew tap still lists an older version, run **Release** on `main` with `refresh_repositories` enabled. Leave `dry_run` enabled to check the feeds, then turn it off to publish them. The workflow verifies the existing downloads against both the release checksums and GitHub's asset digests. A package the release does not have skips only its own feed, which keeps its version, and the run ends with an error naming it. The ARM64 Flatpak is optional: without it the feed gets the new x86_64 version, keeps the ARM64 version it has, and the run only warns. A file that doesn't match its checksum stops the whole refresh. It leaves the apps, tags and Google Play unchanged.

### Google Play

Publishing a GitHub release (directly from `.github/workflows/release.yml` via `workflow_call`, or making a draft public by hand; prereleases and release candidates are skipped) runs `.github/workflows/play.yml`. It downloads that release's `nightjar-<version>.aab`, the bundle's mapping and the native symbols and runs `scripts/play_upload.py`, which uploads them to Google Play and sets the release on one track with the notes from `fastlane/metadata/android/<locale>/changelogs/<versionCode>.txt` (`de` becomes `de-DE`; Play allows 500 characters per language). The track is the `PLAY_TRACK` repository variable (`production` when unset; set `alpha` for closed testing).

Set the `PLAY_AUTO_UPLOAD` repository variable to `false` to pause automatic uploads on GitHub releases while still allowing manual `workflow_dispatch` runs:

```sh
gh variable set PLAY_AUTO_UPLOAD --body false -R RamazanKara/nightjar
gh variable delete PLAY_AUTO_UPLOAD -R RamazanKara/nightjar
```

Commits pass `changesInReviewBehavior=ERROR_IF_IN_REVIEW` by default so neither an automatic release nor a store listing sync silently cancels a Google Play review that is already in progress. When a review is active, automatic runs discard the uncommitted edit and exit cleanly with a warning; manual runs fail without cancelling the active review unless `cancel_in_review=true` is passed (for urgent hotfixes). If Play accepts only a draft release, the script uploads a draft and says so, and the release is rolled out in Play Console. To upload a release again or to another track, run the workflow by hand with the tag and track.

It needs the `PLAY_SERVICE_ACCOUNT_JSON` secret: the JSON key of a Google Cloud service account with the Google Play Android Developer API enabled in its project, invited in Play Console (Users and permissions) with release rights for Nightjar. Without it the run only leaves a notice. Set it from the key file and delete the file afterwards:

```powershell
Get-Content -Raw C:\path\to\key.json | gh secret set PLAY_SERVICE_ACCOUNT_JSON -R RamazanKara/nightjar
```

To check the key and its Play Console access without uploading anything, run the workflow by hand with `check_only`: it opens an edit, lists the tracks and discards it. To push updated store listing copy and screenshots from `fastlane/metadata/android` without uploading a bundle, run it with `sync_listing=true`.

```sh
gh workflow run play.yml -R RamazanKara/nightjar -f check_only=true
gh workflow run play.yml -R RamazanKara/nightjar -f sync_listing=true
```

## Documentation checks

Use Python 3.10+ and Node.js 18+; these scripts use only standard libraries and do not install packages or contact the network.

```sh
python scripts/generate-settings.py
git diff --exit-code -- docs/settings.md
python scripts/test_gen_design_tokens.py
python scripts/test_play_upload.py
node --test scripts/check-doc-links.test.mjs scripts/build-release.test.mjs scripts/add-device-results.test.mjs scripts/device-docs.test.mjs scripts/device-results-issue.test.mjs
node scripts/check-doc-links.mjs
node scripts/device-docs.mjs --check
```

`build-release.test.mjs` runs `bash` and `sha256sum`; on Windows, run it under WSL or Git Bash with coreutils. `device-docs.mjs --check` fails when the device table in [devices.md](devices.md) differs from `site/data/device-results.json`.

Use `python3` instead of `python` where that is your Python 3 command. The generator reads the real XML and Java presets; it fails if a preference lacks usage guidance or a preset expression needs review. The CI documentation job regenerates the page and uses `git diff --exit-code -- docs/settings.md` to reject stale committed output.

The [Documentation workflow](../.github/workflows/docs.yml) also checks documentation-only pushes and pull requests, which intentionally do not rebuild Android. Release-helper tests use a disposable fake Gradle launcher to verify task ordering, universal packaging and failure handling; the PowerShell helper receives a static parity check, not execution on Windows.

The link checker checks README and every Markdown page under `docs/`: relative file/image paths, filename case, Markdown heading fragments, explicit HTML anchors and reference links. External URLs are syntax-checked and counted, not fetched; an offline pass does not certify remote availability.
