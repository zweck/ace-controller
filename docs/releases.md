# Building and releasing ACE

[Build ACE](../.github/workflows/build.yml) runs on pull requests, pushes to `main` or `build/**`, manual runs and version tag pushes. Use a `build/` branch to check native packages before merging. Regular runs produce downloadable Actions artifacts. Only a pushed version tag can create a **draft** GitHub release. A maintainer reviews the draft and publishes it separately.

## Outputs

Each binary download has a matching `.sha256` file. The host archives include the CLI, the embedded web app, [Parakeet speech recognition](development.md#host-speech-recognition), setup notes, the [MITNC-1.1 license](../LICENSE) and third-party notices.

| Actions artifact | File | Target |
| --- | --- | --- |
| `linux-x86_64` | `ace-controller-linux-x86_64.tar.gz` | Linux x86-64 |
| `linux-aarch64` | `ace-controller-linux-aarch64.tar.gz` | Linux ARM64 |
| `macos-arm64` | `ace-controller-macos-arm64.tar.gz` | Apple silicon |
| `macos-x86_64` | `ace-controller-macos-x86_64.tar.gz` | Intel Mac |
| `android` | `ace-controller.apk` | Android 8 or later |
| `installer` | `install.sh` | Linux and Mac release installer |

The Linux jobs use Ubuntu 24.04. The Mac jobs build **ACE.app** natively on each architecture with a menu bar launcher, the host and the ACE icon. The Terminal launcher and CLI also work from the extracted archive. The app and embedded CLI have ad hoc signatures. This checks bundle integrity without establishing an Apple Developer ID. The app is not notarised.

## Try a build before release

Choose a trusted successful run in **Actions → Build ACE**. Download the `installer` artifact and one matching host artifact from that run. Extract the two Actions ZIPs into the same empty directory. Leave the inner `.tar.gz` and `.sha256` files intact.

Review `install.sh`, finish active tasks and quit the Mac app if it is running. From your project directory, substitute the full path to that download folder.

```bash
dist="$HOME/Downloads/ace-build"
ACE_DIST_DIR="$dist" bash "$dist/install.sh"
```

On Linux this installs or restarts a systemd user service. The first install uses the current directory. Subsequent runs preserve the saved workspace and settings unless overridden. See [Linux options](../deploy/START.md#optional-linux-login-service). To run without installing a service, verify the checksum, unpack the archive and [start the CLI](../deploy/START.md#start-a-local-chat).

On macOS the installer verifies the app and copies it to `~/Applications/ACE.app`. It leaves startup to you. Open the app to start the host in your home folder and select your project in **Workspaces**. [Mac launch options](../deploy/START.md#start-on-linux-or-macos)

The Android artifact on regular runs uses a disposable development identity. It cannot upgrade an APK signed with a different key. Reserve it for isolated test devices. Use the release APK for upgrades and keep the signing key stable.

## Install a published release

Both commands wait for the installer download to finish. An empty response or a download error stops the command before Bash runs the installer.

For public releases, use the [latest release asset link](https://docs.github.com/en/repositories/releasing-projects-on-github/linking-to-releases) with `curl`.

```bash
(script=$(curl -fsSL https://github.com/zweck/ace-controller/releases/latest/download/install.sh) && test -n "$script" && printf '%s\n' "$script" | bash)
```

For authenticated downloads or private forks, sign in using `gh auth login` and run the [GitHub CLI release download command](https://cli.github.com/manual/gh_release_download).

```bash
(script=$(gh release download -R zweck/ace-controller -p install.sh -O -) && test -n "$script" && printf '%s\n' "$script" | bash)
```

To inspect a specific version before installing it, replace `vX.Y.Z` with a published tag. Run the commands from a trusted project folder.

```bash
gh release download vX.Y.Z -R zweck/ace-controller -p install.sh -p install.sh.sha256
shasum -a 256 -c install.sh.sha256
less install.sh
bash install.sh
```

The release job pins the installer to its tag so a new release cannot change the version it downloads. The bootstrap checks the host archive against its own checksum before extraction. A checksum from the same source detects corruption. Only run an installer from a source you trust. Never use sudo. For Linux overrides, pass options such as `bash install.sh --workspace "$PWD" --port 7071`.

## Maintainer checklist

1. Use a reviewed commit. Set the workspace version in [Cargo.toml](../Cargo.toml), update [Cargo.lock](../Cargo.lock), match `android:versionName` in [AndroidManifest.xml](../android/AndroidManifest.xml) and increase `android:versionCode` for upgrades. Keep the Android application ID and release signing identity stable.
2. Configure the four Actions secrets below for trusted tag builds. Protect release tags and restrict who can push them. Keep the original keystore and its recovery information backed up privately. Check the certificate against the previous release before distributing upgrades.
3. Check a normal workflow run first. Review [the installer tests](../tests/release_installer.py) and the native archives. A normal run needs no signing secrets.
4. When ready, push a trusted version tag in the form `vX.Y.Z` matching the release version. The tagged run signs the APK, verifies each artifact and assembles a draft with the five packages, the pinned installer and six checksums. A missing signing secret or a failed job blocks the draft.
5. Test the APK on a suitable device, including an upgrade. On both Mac architectures, check launch from Finder, CLI discovery, browser startup, pairing, quit and restart. Verify the Linux login service in a real user session. Review the draft before publishing it in the repository. Only a published release marked latest enables the one-line installers.

| Actions secret | Purpose |
| --- | --- |
| `ACE_KEYSTORE_BASE64` | Base64 of the Android release keystore file |
| `ACE_KEY_ALIAS` | Signing key alias in that keystore |
| `ACE_STORE_PASSWORD` | Keystore password |
| `ACE_KEY_PASSWORD` | Private key password, often the same as the keystore password |

For a local release APK, set `ACE_KEYSTORE` to the **file path** outside the checkout and export the other three values securely. Run `android/build-apk.sh --release`. The release path requires an existing keystore. Running without `--release` uses the development path. Keep all keys and passwords out of Git and build artifacts.

For local Linux or Mac packaging, run `deploy/package.sh` on the target OS and architecture. The build needs stable Rust, curl, tar with bzip2 support, Python 3 and the Xcode command line tools on Mac. Packaging downloads the pinned speech components and checks a real transcription with an empty home and no system Node.js on the host’s PATH. Keep the speech directory with the CLI when distributing the archive. Output goes to `target/dist` by default. A local archive also includes `android/ace-controller.apk` if present. CI builds the APK separately in a clean job. Keep the [Linux practice build](practice.md) separate.
