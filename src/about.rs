use objc2_foundation::{NSBundle, NSString};

use crate::{AboutLink, AppWindow, chrome};

pub fn configure(ui: &AppWindow) {
    let bundle = NSBundle::mainBundle();
    let bundle_string = |key| {
        bundle
            .objectForInfoDictionaryKey(&NSString::from_str(key))
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|value| value.to_string())
    };
    ui.set_about_version(
        bundle_string("CFBundleShortVersionString")
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())
            .into(),
    );
    ui.set_about_build(bundle_string("CFBundleVersion").unwrap_or_default().into());
    ui.on_open_about_link(|link| {
        let address = match link {
            AboutLink::Repository => "https://github.com/YuhApps/GrapeMail-Rust",
            AboutLink::Yuhapps => "https://yuhapps.dev",
            AboutLink::License => "https://www.gnu.org/licenses/gpl-3.0.html",
        };
        if let Ok(url) = url::Url::parse(address) {
            chrome::open_mail_link(&url);
        }
    });
}
