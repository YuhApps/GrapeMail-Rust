use std::{
    cell::RefCell,
    ptr::NonNull,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    time::Duration,
};

use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, DefinedClass, define_class,
    rc::Retained,
    runtime::{Bool, ProtocolObject},
    sel,
};
use objc2_app_kit::{NSApplicationWillTerminateNotification, NSBeep, NSSound};
use objc2_foundation::{
    NSBundle, NSData, NSDictionary, NSError, NSNotification, NSNotificationCenter, NSObject,
    NSObjectProtocol, NSString, NSUUID,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSetting, UNNotificationSettings,
    UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use slint::ComponentHandle;

use crate::{AppWindow, NotificationSound};

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Target {
    pub email: String,
    pub thread: String,
    pub message: String,
}

pub struct MailBanner {
    pub target: Target,
    pub sender: String,
    pub subject: String,
    pub preview: String,
}

const STORED_SOUNDS: [(NotificationSound, &str); 5] = [
    (NotificationSound::SystemDefault, "system-default"),
    (NotificationSound::Chime, "chime"),
    (NotificationSound::Pop, "pop"),
    (NotificationSound::Ripple, "ripple"),
    (NotificationSound::NoSound, "no-sound"),
];

impl NotificationSound {
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        STORED_SOUNDS
            .into_iter()
            .find_map(|(choice, name)| (key == name).then_some(choice))
    }

    pub(crate) fn key(self) -> Option<&'static str> {
        STORED_SOUNDS
            .into_iter()
            .find_map(|(choice, name)| (self == choice).then_some(name))
    }

    pub(crate) fn enabled(self) -> bool {
        self != Self::NoNotification
    }

    fn audible(self) -> bool {
        self.enabled() && self != Self::NoSound
    }
}

const TARGET_KEY: &str = "grapemail-message";

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "GrapeMailNotificationDelegate"]
    #[ivars = Sender<Target>]
    pub struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            notification: &UNNotification,
            complete: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let mut options = UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List;
            if notification.request().content().sound().is_some() {
                options |= UNNotificationPresentationOptions::Sound;
            }
            complete.call((options,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse,
            complete: &DynBlock<dyn Fn()>) {
            if &*response.actionIdentifier() == unsafe { UNNotificationDefaultActionIdentifier }
                && let Some(value) = response.notification().request().content().userInfo().objectForKey(&NSString::from_str(TARGET_KEY))
                && let Ok(value) = value.downcast::<NSString>()
                && let Ok(target) = serde_json::from_str(&value.to_string())
            {
                let _ = self.ivars().send(target);
            }
            complete.call(());
        }
    }
);

fn center() -> Option<Retained<UNUserNotificationCenter>> {
    // UserNotifications requires an app bundle, including for development builds.
    NSBundle::mainBundle().bundleIdentifier()?;
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

pub fn install(send: Sender<Target>) -> Option<Retained<NotificationDelegate>> {
    let center = center()?;
    let delegate: Retained<NotificationDelegate> =
        unsafe { objc2::msg_send![super(NotificationDelegate::alloc().set_ivars(send)), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    Some(delegate)
}

pub fn update_permission(ui: &AppWindow, request: bool) {
    let Some(center) = center() else {
        ui.set_notification_permission_hint(
            "Open the GrapeMail app bundle to use notifications.".into(),
        );
        return;
    };
    let weak = ui.as_weak();
    if request {
        let complete = RcBlock::new(move |_granted: Bool, error: *mut NSError| {
            if error.is_null() {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    update_permission(&ui, false);
                    refresh_badge_permission(&ui);
                });
            } else {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.set_notification_permission_hint(
                        "Could not request macOS notification permission.".into(),
                    );
                });
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert
                | UNAuthorizationOptions::Badge
                | UNAuthorizationOptions::Sound,
            &complete,
        );
    } else {
        let complete = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // The notification center keeps the settings object alive for this callback.
            let settings = unsafe { settings.as_ref() };
            let hint = if settings.authorizationStatus() == UNAuthorizationStatus::Denied
                || settings.alertSetting() == UNNotificationSetting::Disabled
            {
                "Check System Settings → Notifications → GrapeMail to allow alerts."
            } else if settings.authorizationStatus() == UNAuthorizationStatus::NotDetermined {
                "Turn this switch off and on to request macOS notification permission."
            } else {
                ""
            };
            let sound_disabled = settings.soundSetting() == UNNotificationSetting::Disabled;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_notification_permission_hint(hint.into());
                ui.set_notification_sound_disabled(sound_disabled);
            });
        });
        center.getNotificationSettingsWithCompletionHandler(&complete);
    }
}

pub fn request_badge_permission(ui: &AppWindow) {
    let Some(center) = center() else { return };
    let weak = ui.as_weak();
    let complete = RcBlock::new(move |_: Bool, _: *mut NSError| {
        let _ = weak.upgrade_in_event_loop(|ui| refresh_badge_permission(&ui));
    });
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Badge,
        &complete,
    );
}

pub fn refresh_badge_permission(ui: &AppWindow) {
    let Some(center) = center() else { return };
    let weak = ui.as_weak();
    let complete = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
        // Notification settings remain alive for the duration of the callback.
        let settings = unsafe { settings.as_ref() };
        let allowed = settings.badgeSetting() == UNNotificationSetting::Enabled;
        let needs_request = settings.authorizationStatus() == UNAuthorizationStatus::NotDetermined;
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_dock_badge_allowed(allowed);
            ui.set_dock_badge_needs_request(needs_request);
            update_dock_badge(&ui);
        });
    });
    center.getNotificationSettingsWithCompletionHandler(&complete);
}

pub fn update_dock_badge(ui: &AppWindow) {
    if CLEARING_BADGE.load(Ordering::Relaxed) {
        return;
    }
    let count = if ui.get_show_dock_badge() {
        ui.get_dock_unread_count().max(0)
    } else {
        0
    };
    crate::chrome::set_unread_badge(count);
    if !ui.get_sample_mode() && (count == 0 || ui.get_dock_badge_allowed()) {
        set_badge_count(count);
    }
}

fn set_badge_count(count: i32) {
    if let Some(center) = badge_center() {
        center.setBadgeCount_withCompletionHandler(count as isize, None);
    }
}

fn badge_center() -> Option<Retained<UNUserNotificationCenter>> {
    center().filter(|center| center.respondsToSelector(sel!(setBadgeCount:withCompletionHandler:)))
}

static CLEARING_BADGE: AtomicBool = AtomicBool::new(false);

pub struct DockBadgeOnQuit {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    sample_mode: bool,
}

impl DockBadgeOnQuit {
    pub fn install(sample_mode: bool) -> Self {
        let center = NSNotificationCenter::defaultCenter();
        // AppKit posts this notification on the main thread during a normal quit.
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            clear_dock_badge_on_quit(sample_mode);
        });
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &callback,
            )
        };
        Self {
            center,
            observer,
            sample_mode,
        }
    }
}

impl Drop for DockBadgeOnQuit {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver((&*self.observer).as_ref()) };
        // Also cover an exit requested directly through Slint.
        clear_dock_badge_on_quit(self.sample_mode);
    }
}

fn clear_dock_badge_on_quit(sample_mode: bool) {
    if CLEARING_BADGE.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::chrome::set_unread_badge(0);
    if sample_mode {
        let main = objc2::MainThreadMarker::new().unwrap();
        let dock = objc2_app_kit::NSApplication::sharedApplication(main).dockTile();
        assert!(dock.badgeLabel().is_none());
        println!("OK: quitting clears the Dock badge.");
        return;
    }
    let Some(center) = badge_center() else { return };
    let (acknowledge, completed) = mpsc::channel();
    let complete = RcBlock::new(move |error: *mut NSError| {
        if !error.is_null() {
            eprintln!("macOS could not clear the notification badge on quit.");
        }
        let _ = acknowledge.send(());
    });
    center.setBadgeCount_withCompletionHandler(0, Some(&complete));

    // Allow the notification service to commit the change without re-entering AppKit.
    let _ = completed.recv_timeout(Duration::from_millis(500));
}

fn bundled_sound(choice: NotificationSound) -> Option<(&'static str, &'static [u8])> {
    match choice {
        NotificationSound::SystemDefault
        | NotificationSound::NoSound
        | NotificationSound::NoNotification => None,
        NotificationSound::Chime => Some((
            "grapemail-chime.wav",
            include_bytes!("../ui/sounds/grapemail-chime.wav"),
        )),
        NotificationSound::Pop => Some((
            "grapemail-pop.wav",
            include_bytes!("../ui/sounds/grapemail-pop.wav"),
        )),
        NotificationSound::Ripple => Some((
            "grapemail-ripple.wav",
            include_bytes!("../ui/sounds/grapemail-ripple.wav"),
        )),
    }
}

pub fn bind_sound_preview(ui: &AppWindow) {
    let preview = RefCell::new(None::<Retained<NSSound>>);
    ui.on_preview_notification_sound(move |choice| {
        let mut preview = preview.borrow_mut();
        if let Some(playback) = preview.take() {
            playback.stop();
        }
        if !choice.audible() {
            return true;
        }
        let Some((_, bytes)) = bundled_sound(choice) else {
            NSBeep();
            return true;
        };
        let Some(playback) = NSSound::initWithData(NSSound::alloc(), &NSData::with_bytes(bytes))
        else {
            return false;
        };
        if !playback.play() {
            return false;
        }
        *preview = Some(playback);
        true
    });
}

pub fn show(banner: MailBanner, choice: NotificationSound, test: bool) {
    if !choice.enabled() {
        return;
    }
    let Some(center) = center() else { return };
    let content = UNMutableNotificationContent::new();
    if choice.audible() {
        let sound = bundled_sound(choice)
            .map_or_else(UNNotificationSound::defaultSound, |(filename, _)| {
                UNNotificationSound::soundNamed(&NSString::from_str(filename))
            });
        content.setSound(Some(&sound));
    }
    let subject = compact(&banner.subject, 140, "(No subject)");
    let subject = if test {
        format!("[Test] {subject}")
    } else {
        subject
    };
    content.setTitle(&NSString::from_str(&compact(
        &banner.sender,
        100,
        "Unknown sender",
    )));
    content.setSubtitle(&NSString::from_str(&subject));
    let preview = banner.preview.replace('<', "&lt;");
    let preview = html2text::config::plain_no_decorate()
        .string_from_read(preview.as_bytes(), 220)
        .unwrap_or(banner.preview);
    content.setBody(&NSString::from_str(&compact(&preview, 180, "")));
    let Ok(target) = serde_json::to_string(&banner.target) else {
        return;
    };
    let key = NSString::from_str(TARGET_KEY);
    let value = NSString::from_str(&target);
    // The dictionary contains only an NSString key and value, both valid notification payload objects.
    let info = NSDictionary::from_slices(&[&*key], &[&*value]);
    unsafe { content.setUserInfo(info.cast_unchecked()) };
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSUUID::UUID().UUIDString(),
        &content,
        None,
    );
    if test {
        let complete = RcBlock::new(|error: *mut NSError| {
            if error.is_null() {
                println!("macOS accepted the GrapeMail test notification.");
            } else {
                eprintln!("macOS could not schedule the GrapeMail test notification.");
            }
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&complete));
    } else {
        center.addNotificationRequest_withCompletionHandler(&request, None);
    }
}

fn compact(value: &str, limit: usize, fallback: &str) -> String {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() {
        return fallback.into();
    }
    let mut chars = value.chars();
    let mut shortened: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        shortened.push('…');
    }
    shortened
}
