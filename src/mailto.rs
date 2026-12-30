use std::sync::mpsc::Sender;

use block2::RcBlock;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::AnyObject, sel,
};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{
    NSAppleEventManager, NSBundle, NSError, NSObject, NSObjectProtocol, NSString, NSURL,
};
use percent_encoding::percent_decode_str;
use slint::ComponentHandle;
use url::Url;

use crate::{AppWindow, DefaultMailStatus, gmail::Outgoing};

pub fn refresh_default(ui: &AppWindow) {
    let bundle = NSBundle::mainBundle();
    let workspace = NSWorkspace::sharedWorkspace();
    let status = match bundle.bundleIdentifier() {
        Some(identifier)
            if bundle
                .bundleURL()
                .pathExtension()
                .is_some_and(|extension| extension.to_string() == "app") =>
        {
            let probe =
                NSURL::URLWithString(&NSString::from_str("mailto:")).expect("valid mailto URL");
            let current = workspace
                .URLForApplicationToOpenURL(&probe)
                .and_then(|url| NSBundle::bundleWithURL(&url))
                .and_then(|app| app.bundleIdentifier());
            if current.as_deref() == Some(&*identifier) {
                DefaultMailStatus::IsDefault
            } else if workspace.respondsToSelector(
                sel!(setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:),
            ) {
                DefaultMailStatus::Available
            } else {
                DefaultMailStatus::Manual
            }
        }
        _ => DefaultMailStatus::NeedsBundle,
    };
    ui.set_default_mail_status(status);
    if status == DefaultMailStatus::IsDefault {
        ui.set_default_mail_error(false);
    }
}

pub fn request_default(ui: &AppWindow) {
    if ui.get_default_mail_pending() {
        return;
    }
    refresh_default(ui);
    if ui.get_default_mail_status() != DefaultMailStatus::Available {
        return;
    }

    ui.set_default_mail_pending(true);
    ui.set_default_mail_error(false);
    let weak = ui.as_weak();
    let completion = RcBlock::new(move |_: *mut NSError| {
        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.set_default_mail_pending(false);
            refresh_default(&ui);
            ui.set_default_mail_error(ui.get_default_mail_status() != DefaultMailStatus::IsDefault);
        });
    });
    NSWorkspace::sharedWorkspace()
        .setDefaultApplicationAtURL_toOpenURLsWithScheme_completionHandler(
            &NSBundle::mainBundle().bundleURL(),
            &NSString::from_str("mailto"),
            Some(&completion),
        );
}

pub fn parse(value: &str) -> Option<Outgoing> {
    if value.len() > 65_536 || value.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if url.scheme() != "mailto" || url.has_host() {
        return None;
    }
    let to = percent_decode_str(url.path()).decode_utf8().ok()?;
    if to.chars().any(char::is_control) {
        return None;
    }
    let mut draft = Outgoing {
        to: to.into_owned(),
        ..Outgoing::default()
    };
    for (key, value) in url
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|field| field.split_once('='))
    {
        let Ok(key) = percent_decode_str(key).decode_utf8() else {
            continue;
        };
        let Ok(value) = percent_decode_str(value).decode_utf8() else {
            continue;
        };
        if key.eq_ignore_ascii_case("body") {
            draft.body = value
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\0', "");
            continue;
        }
        if value.chars().any(char::is_control) {
            continue;
        }
        if key.eq_ignore_ascii_case("subject") {
            draft.subject = value.into_owned();
            continue;
        }
        let recipients = match key.to_ascii_lowercase().as_str() {
            "to" => &mut draft.to,
            "cc" => &mut draft.cc,
            "bcc" => &mut draft.bcc,
            _ => continue,
        };
        if !value.trim().is_empty() {
            if !recipients.is_empty() {
                recipients.push_str(", ");
            }
            recipients.push_str(&value);
        }
    }
    Some(draft)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "GrapeMailOpenURLTarget"]
    #[thread_kind = MainThreadOnly]
    #[ivars = Sender<Outgoing>]
    pub struct OpenUrlTarget;

    impl OpenUrlTarget {
        #[unsafe(method(openGrapeMailURL:withReplyEvent:))]
        fn handle_url(&self, event: &AnyObject, _reply: Option<&AnyObject>) {
            // The direct object of a Get URL Apple event contains the URL descriptor.
            let descriptor: Option<Retained<AnyObject>> =
                unsafe { msg_send![event, paramDescriptorForKeyword: u32::from_be_bytes(*b"----")] };
            if let Some(descriptor) = descriptor {
                let value: Option<Retained<NSString>> = unsafe { msg_send![&*descriptor, stringValue] };
                if let Some(draft) = value.and_then(|value| parse(&value.to_string())) {
                    let _ = self.ivars().send(draft);
                }
            }
        }
    }
);

pub fn install(sender: Sender<Outgoing>) -> Option<Retained<OpenUrlTarget>> {
    let main = MainThreadMarker::new()?;
    let target: Retained<OpenUrlTarget> =
        unsafe { msg_send![super(OpenUrlTarget::alloc(main).set_ivars(sender)), init] };
    // Register before the event loop starts to receive links on a cold launch.
    unsafe {
        let _: () = msg_send![
            &*NSAppleEventManager::sharedAppleEventManager(),
            setEventHandler: &*target,
            andSelector: sel!(openGrapeMailURL:withReplyEvent:),
            forEventClass: u32::from_be_bytes(*b"GURL"),
            andEventID: u32::from_be_bytes(*b"GURL")
        ];
    }
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_mailto_fields_without_treating_plus_as_space() {
        let draft = parse("mailto:name+tag@example.test?to=other@example.test&CC=a%40example.test&bcc=b%40example.test&subject=Hello%20%2B%20you&body=One%0D%0ATwo&from=ignored").unwrap();
        assert_eq!(draft.to, "name+tag@example.test, other@example.test");
        assert_eq!(draft.cc, "a@example.test");
        assert_eq!(draft.bcc, "b@example.test");
        assert_eq!(draft.subject, "Hello + you");
        assert_eq!(draft.body, "One\nTwo");
        assert!(parse("https://example.test").is_none());
        assert!(parse("mailto:bad%0Aheader@example.test").is_none());
        assert!(
            parse("mailto:?subject=bad%0ABcc:someone@example.test")
                .unwrap()
                .subject
                .is_empty()
        );
    }
}
