<div align="center">
<img src="ui/icons/GrapeMail.png" alt="GrapeMail app icon" width="96">
<br>
<h1>GrapeMail</h1>
</div>

GrapeMail is a free, open-source Gmail client for macOS. Each account has its own tab, offline search, and sync settings. The interface is built with Slint, and WKWebView renders messages and powers the rich-text composer.

<div align="center">
<img src="screenshot.png" alt="Screenshot" />
</div>

## Features

- Multiple Gmail accounts with separate tabs, local display names, and notification settings.
- Gmail categories and custom labels, plus snooze, sender blocking, and customizable trackpad swipe actions.
- A rich-text composer with attachments, inline images, drafts, and Undo Send.
- Native macOS notifications, a combined unread count in the Dock, and support for opening `mailto:` links.
- Light and dark appearance, configurable accent colors, a reading pane beside or below the message list, and offline access to cached mail.

## Download

Check [GitHub Releases](https://github.com/YuhApps/GrapeMail-Rust/releases) for the macOS app. When a ZIP is available, unzip it and drag `GrapeMail.app` to Applications. Distribution builds support Intel and Apple silicon. Sparkle-enabled bundles require macOS 12 Monterey or later.

Use **GrapeMail → Check for Updates…** to check the stable release feed when it’s available. Update checks are manual.

## Connect Gmail

GrapeMail currently uses a Google OAuth client that must be created by you. The app includes a setup guide under **Settings → Accounts → Enter credentials**. Alternatively, you can use **Mozilla's Thunderbird's credentials**.

### Use your own credentials (highly recommended)

1. Create and enable the Gmail API in your Google Cloud Project then create a **Desktop app** OAuth client. [Google Auth Platform](https://console.cloud.google.com/auth/clients). Also complete other steps in *GrapeMail's Enter credentials screen*.
2. In GrapeMail, open **Settings → Accounts** and select **Enter credentials** or **Edit credentials**. Paste the client ID and secret, then select **Save to Keychain**.
3. Select **Add Gmail account**, choose your Google account in the browser, and authorize GrapeMail. Repeat for each mailbox. GrapeMail handles the localhost redirect automatically.

GrapeMail saves the OAuth client credentials and each account’s refresh token in macOS Keychain. It stores cached mail in a local SQLite database under Application Support. If you already have a Desktop OAuth JSON file, GrapeMail can read it from `~/Library/Application Support/GrapeMail/google-oauth.json` when there is no saved Keychain entry.

### Use Mozilla's Thunderbird's credentials

You can alternatively use [Mozilla's Thunderbird's credentials](https://github.com/mozilla/releases-comm-central/blob/master/mailnews/base/src/OAuth2Providers.sys.mjs). If you do so, Google's OAuth screen will think you're using Thunderbird and not GrapeMail. This can be handy in case you want to test the features of GrapeMail before you create your own Google Cloud Project.

* *Client ID*: `406964657835-aq8lmia8j95dhl1a2bvharmfk3t1hgqj.apps.googleusercontent.com`
* *Client secret*: `kSmqreRr0qwBWJgbf5Y-PjSU`

### GrapeMail will have its own credentials later after the version reaches 1.0.0.

The reason is Google's Cloud Application Security Assesment (CASA) currently costs at least $700 per year and right now, GrapeMail is a free product. If you want to help, consider buy me a coffee.

## Build from source

Install the Xcode Command Line Tools and a current stable Rust toolchain, then run this from the repository root.

```sh
./scripts/build-app.sh
open target/macos/GrapeMail.app
```

The first build downloads a pinned version of Sparkle and verifies its checksum. The script uses your Apple Development identity when exactly one is installed. If you have multiple identities, set `GRAPEMAIL_CODESIGN_IDENTITY` to the fingerprint shown by `security find-identity -v -p codesigning`. Without a development certificate, the script signs the app ad hoc. macOS may ask for Keychain access again after a rebuild.

## Test

```sh
cargo test --locked
cargo run --release --locked -- --smoke-test
```

Run the smoke test in a graphical macOS session. It uses sample accounts and messages and requires no Gmail credentials.

## Contribute

Report bugs and suggest features in [GitHub Issues](https://github.com/YuhApps/GrapeMail-Rust/issues). For bugs, include your macOS version, the GrapeMail version and build from **Settings → About**, and steps to reproduce the issue.

## Maintainer releases

1. Build with `GRAPEMAIL_DISTRIBUTION=1`, an increasing integer `GRAPEMAIL_BUILD_NUMBER`, and `GRAPEMAIL_CODESIGN_IDENTITY` set to the Developer ID Application identity. `./scripts/build-app.sh` puts the signed universal app in `target/macos/distribution/`. Both Rust macOS targets must be installed for this build.
2. Notarize the app with Apple, staple its ticket, then use `ditto -c -k --keepParent` to ZIP the stapled app. Use a versioned filename such as `GrapeMail-build-15.zip`.
3. Run `./scripts/generate-appcast.sh v0.1.0-build.15 path/to/GrapeMail-build-15.zip`. An optional Markdown file with the same basename supplies release notes. This writes a signed `appcast.xml` next to the ZIP. Run the script again if the archive or notes change.
4. Attach the ZIP and `appcast.xml` to the same stable GitHub release using the tag passed to the script. The appcast points to the ZIP on that tag. GrapeMail checks `releases/latest/download/appcast.xml`, so each release marked latest needs this asset.

The update signing key is stored in macOS Keychain under the Sparkle account `dev.yuhapps.grapemail`. The build embeds only its public key. Back up the private key securely outside the repository before distributing the first Sparkle-enabled build. The Sparkle [publishing guide](https://sparkle-project.org/documentation/publishing/) covers signing and key rotation.

## License

GrapeMail's original source code is licensed under the [GNU General Public License, version 3 only](LICENSE). Third-party dependencies and bundled assets have their own license terms. The app bundle includes license notices for [Google Sans Flex](ui/fonts/OFL-GoogleSansFlex.txt), [Lucide icons](ui/icons/lucide/LICENSE), and [Sparkle](https://github.com/sparkle-project/Sparkle).
