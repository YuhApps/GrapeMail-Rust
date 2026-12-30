use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class,
    rc::Retained,
    runtime::{AnyObject, Bool, Sel},
    sel,
};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{NSAppleEventManager, NSBundle, NSObject, NSString};
use slint::{ComponentHandle, Model, winit_030::WinitWindowAccessor};

use crate::{AppWindow, ComposeMode, FIRST_GMAIL_TAB, SETTINGS};

#[derive(Clone, Copy)]
enum Command {
    About,
    Settings,
    NewMail,
    ReopenDraft,
    Reply,
    ReplyAll,
    Forward,
    Send,
    Sync,
    FindMail,
    Dark,
    Compact,
    Previews,
    ReaderRight,
    ReaderBottom,
    NextTab,
    PreviousTab,
}

impl Command {
    const ALL: [Self; 17] = [
        Self::About,
        Self::Settings,
        Self::NewMail,
        Self::ReopenDraft,
        Self::Reply,
        Self::ReplyAll,
        Self::Forward,
        Self::Send,
        Self::Sync,
        Self::FindMail,
        Self::Dark,
        Self::Compact,
        Self::Previews,
        Self::ReaderRight,
        Self::ReaderBottom,
        Self::NextTab,
        Self::PreviousTab,
    ];

    fn from_item(item: &NSMenuItem) -> Option<Self> {
        Self::ALL.get(item.tag() as usize).copied()
    }

    fn enabled(self, ui: &AppWindow) -> bool {
        if !ui.get_empty_folder_name().is_empty() || ui.get_blocked_senders_open() {
            return false;
        }
        let tab = ui.get_active_tab();
        let mailbox = tab >= FIRST_GMAIL_TAB || (ui.get_sample_mode() && (0..2).contains(&tab));
        let editing = ui.get_composer();
        match self {
            Self::About => !editing || (!ui.get_draft_sending() && !ui.get_draft_capturing()),
            Self::Settings => !ui.get_composer(),
            Self::NewMail => {
                (mailbox || ui.get_gmail_count() > 0)
                    && !ui.get_draft_preparing()
                    && !ui.get_composer()
            }
            Self::ReopenDraft => ui.get_can_reopen_draft() && !ui.get_composer(),
            Self::Reply | Self::ReplyAll | Self::Forward => {
                ui.get_reader_visible() && !ui.get_draft_preparing() && !editing
            }
            Self::Send => ui.get_draft_can_send(),
            Self::Sync => tab >= FIRST_GMAIL_TAB && !ui.get_gmail_syncing() && !ui.get_gmail_busy(),
            Self::FindMail => mailbox && !ui.get_composer(),
            Self::NextTab | Self::PreviousTab => {
                ui.get_tabs().row_count() > 1 && !ui.get_composer()
            }
            _ => true,
        }
    }

    fn checked(self, ui: &AppWindow) -> bool {
        match self {
            Self::Dark => ui.get_dark(),
            Self::Compact => ui.get_compact(),
            Self::Previews => ui.get_previews(),
            Self::ReaderRight => !ui.get_bottom(),
            Self::ReaderBottom => ui.get_bottom(),
            _ => false,
        }
    }

    fn run(self, ui: &AppWindow) {
        match self {
            Self::About => {
                show_main_window(ui);
                if ui.get_composer() {
                    ui.invoke_tab_compose();
                }
                ui.invoke_show_about();
            }
            Self::Settings => ui.invoke_select_tab(SETTINGS),
            Self::NewMail => ui.invoke_start_compose(ComposeMode::Fresh),
            Self::ReopenDraft => ui.invoke_reopen_draft(),
            Self::Reply => ui.invoke_start_compose(ComposeMode::Reply),
            Self::ReplyAll => ui.invoke_start_compose(ComposeMode::ReplyAll),
            Self::Forward => ui.invoke_start_compose(ComposeMode::Forward),
            Self::Send => ui.invoke_send_gmail_draft(),
            Self::Sync => ui.invoke_refresh_gmail(),
            Self::FindMail => ui.invoke_focus_mail_search(),
            Self::Dark => ui.set_dark(!ui.get_dark()),
            Self::Compact => ui.set_compact(!ui.get_compact()),
            Self::Previews => ui.set_previews(!ui.get_previews()),
            Self::ReaderRight => ui.set_bottom(false),
            Self::ReaderBottom => ui.set_bottom(true),
            Self::NextTab | Self::PreviousTab => {
                let tabs = ui.get_tabs();
                let Some(index) = tabs.iter().position(|tab| tab.key == ui.get_active_tab()) else {
                    return;
                };
                let step = if matches!(self, Self::NextTab) {
                    1
                } else {
                    tabs.row_count() - 1
                };
                if let Some(tab) = tabs.row_data((index + step) % tabs.row_count()) {
                    ui.invoke_select_tab(tab.key);
                }
            }
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "GrapeMailMacMenuTarget"]
    #[thread_kind = MainThreadOnly]
    #[ivars = slint::Weak<AppWindow>]
    pub struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(performGrapeMailCommand:))]
        fn perform_command(&self, item: &NSMenuItem) {
            if let Some(ui) = self.ivars().upgrade()
                && let Some(command) = Command::from_item(item)
                && command.enabled(&ui)
            {
                command.run(&ui);
            }
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_item(&self, item: &NSMenuItem) -> Bool {
            let Some(ui) = self.ivars().upgrade() else { return Bool::NO };
            let Some(command) = Command::from_item(item) else { return Bool::NO };
            item.setState(isize::from(command.checked(&ui)));
            command.enabled(&ui).into()
        }

        #[unsafe(method(reopenGrapeMail:withReplyEvent:))]
        fn reopen(&self, _event: &AnyObject, _reply: Option<&AnyObject>) {
            if let Some(ui) = self.ivars().upgrade() {
                show_main_window(&ui);
            }
        }
    }
);

const CMD: NSEventModifierFlags = NSEventModifierFlags::Command;
const SHIFT: NSEventModifierFlags = NSEventModifierFlags::Shift;
const CTRL: NSEventModifierFlags = NSEventModifierFlags::Control;
const OPTION: NSEventModifierFlags = NSEventModifierFlags::Option;

pub fn show_main_window(ui: &AppWindow) {
    if !ui.window().is_visible()
        && let Err(error) = ui.show()
    {
        eprintln!("Could not reopen the GrapeMail window: {error}");
        return;
    }
    ui.window().with_winit_window(|window| {
        if window.is_minimized() == Some(true) {
            window.set_minimized(false);
        }
        window.focus_window();
    });
}

pub struct InstalledMenu {
    // AppKit keeps menu targets weakly.
    _target: Retained<MenuTarget>,
    _updater: Option<Retained<NSObject>>,
}

fn start_updater() -> Option<Retained<NSObject>> {
    let main = NSBundle::mainBundle();
    let url = main
        .privateFrameworksURL()?
        .URLByAppendingPathComponent(&NSString::from_str("Sparkle.framework"))?;
    let framework = NSBundle::bundleWithURL(&url)?;
    // This framework is embedded and signed as part of GrapeMail.app.
    if let Err(error) = unsafe { framework.loadAndReturnError() } {
        eprintln!("Could not load the Sparkle updater: {error}");
        return None;
    }
    let class = framework.classNamed(&NSString::from_str("SPUStandardUpdaterController"))?;
    unsafe {
        let controller: objc2::rc::Allocated<NSObject> = objc2::msg_send![class, alloc];
        objc2::msg_send![
            controller,
            initWithStartingUpdater: Bool::YES,
            updaterDelegate: None::<&AnyObject>,
            userDriverDelegate: None::<&AnyObject>
        ]
    }
}

pub fn install(ui: &AppWindow) -> Option<InstalledMenu> {
    use Command::*;
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    let bar = app.mainMenu()?;
    let app_menu = bar.itemAtIndex(0)?.submenu()?;
    crate::about::configure(ui);
    let target: Retained<MenuTarget> =
        unsafe { objc2::msg_send![super(MenuTarget::alloc(mtm).set_ivars(ui.as_weak())), init] };
    // Handle the macOS reopen event without replacing Winit's application delegate.
    // The target remains alive throughout the event loop, and the selector has the
    // two object parameters required by NSAppleEventManager.
    unsafe {
        let _: () = objc2::msg_send![
            &*NSAppleEventManager::sharedAppleEventManager(),
            setEventHandler: &*target,
            andSelector: sel!(reopenGrapeMail:withReplyEvent:),
            forEventClass: u32::from_be_bytes(*b"aevt"),
            andEventID: u32::from_be_bytes(*b"rapp")
        ];
    }
    let command = |title, action, key, modifiers| {
        let entry = item(
            mtm,
            title,
            Some(sel!(performGrapeMailCommand:)),
            key,
            modifiers,
        );
        entry.setTag(action as isize);
        unsafe { entry.setTarget(Some(&target)) };
        entry
    };
    let native = |title, selector, key, modifiers| item(mtm, title, Some(selector), key, modifiers);
    let separator = || NSMenuItem::separatorItem(mtm);

    for entry in app_menu.itemArray().iter() {
        if entry.action() == Some(sel!(orderFrontStandardAboutPanel:))
            || entry.title().to_string() == "About GrapeMail"
        {
            app_menu.removeItem(&entry);
        }
    }
    app_menu.insertItem_atIndex(&command("About GrapeMail", About, "", CMD), 0);
    app_menu.insertItem_atIndex(&command("Settings…", Settings, ",", CMD), 2);
    let updater = start_updater();
    let check_for_updates = item(
        mtm,
        "Check for Updates…",
        updater.as_ref().map(|_| sel!(checkForUpdates:)),
        "",
        CMD,
    );
    if let Some(updater) = updater.as_deref() {
        // Sparkle implements both the menu action and its availability check.
        unsafe { check_for_updates.setTarget(Some(updater)) };
    } else {
        check_for_updates.setEnabled(false);
    }
    app_menu.insertItem_atIndex(&check_for_updates, 3);
    app_menu.insertItem_atIndex(&separator(), 4);

    let file = submenu(mtm, &bar, "File");
    file.addItem(&command("New Mail", NewMail, "n", CMD));
    file.addItem(&command(
        "Reopen Closed Draft",
        ReopenDraft,
        "t",
        CMD | SHIFT,
    ));
    file.addItem(&command("Sync Current Account", Sync, "r", CMD | OPTION));

    let message = submenu(mtm, &bar, "Message");
    message.addItem(&command("Reply", Reply, "r", CMD));
    message.addItem(&command("Reply All", ReplyAll, "r", CMD | SHIFT));
    message.addItem(&command("Forward", Forward, "f", CMD | SHIFT));
    message.addItem(&separator());
    message.addItem(&command("Send", Send, "\r", CMD));

    let edit = submenu(mtm, &bar, "Edit");
    edit.addItem(&native("Undo", sel!(undo:), "z", CMD));
    edit.addItem(&native("Redo", sel!(redo:), "z", CMD | SHIFT));
    edit.addItem(&separator());
    edit.addItem(&native("Cut", sel!(cut:), "x", CMD));
    edit.addItem(&native("Copy", sel!(copy:), "c", CMD));
    edit.addItem(&native("Paste", sel!(paste:), "v", CMD));
    edit.addItem(&native("Select All", sel!(selectAll:), "a", CMD));
    edit.addItem(&separator());
    edit.addItem(&command("Find Mail…", FindMail, "f", CMD));

    let view = submenu(mtm, &bar, "View");
    view.addItem(&command("Dark Appearance", Dark, "", CMD));
    view.addItem(&command("Compact Message List", Compact, "", CMD));
    view.addItem(&command("Show Message Previews", Previews, "", CMD));
    let reader = submenu(mtm, &view, "Reading Pane");
    reader.addItem(&command("Right", ReaderRight, "", CMD));
    reader.addItem(&command("Bottom", ReaderBottom, "", CMD));
    view.addItem(&separator());
    view.addItem(&native(
        "Enter Full Screen",
        sel!(toggleFullScreen:),
        "f",
        CMD | CTRL,
    ));

    let window = submenu(mtm, &bar, "Window");
    window.addItem(&native("Minimize", sel!(performMiniaturize:), "m", CMD));
    window.addItem(&native("Zoom", sel!(performZoom:), "", CMD));
    window.addItem(&separator());
    window.addItem(&command(
        "Show Previous Tab",
        PreviousTab,
        "\t",
        CTRL | SHIFT,
    ));
    window.addItem(&command("Show Next Tab", NextTab, "\t", CTRL));
    window.addItem(&separator());
    window.addItem(&native(
        "Bring All to Front",
        sel!(arrangeInFront:),
        "",
        CMD,
    ));
    app.setWindowsMenu(Some(&window));
    Some(InstalledMenu {
        _target: target,
        _updater: updater,
    })
}

fn item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
    modifiers: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    // The selectors are either implemented by MenuTarget or resolved by AppKit's responder chain.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(modifiers);
    item
}

fn submenu(mtm: MainThreadMarker, parent: &NSMenu, title: &str) -> Retained<NSMenu> {
    let entry = item(mtm, title, None, "", CMD);
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    entry.setSubmenu(Some(&menu));
    parent.addItem(&entry);
    menu
}

pub fn verify(ui: &AppWindow) {
    let previous = ui.get_active_tab();
    let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    let menu = app.mainMenu().expect("native menu bar");
    for title in ["File", "Message", "Edit", "View", "Window"] {
        assert!(
            menu.itemWithTitle(&NSString::from_str(title)).is_some(),
            "missing {title} menu"
        );
    }
    let file = menu
        .itemWithTitle(&NSString::from_str("File"))
        .unwrap()
        .submenu()
        .unwrap();
    assert!(
        file.itemWithTitle(&NSString::from_str("Close Tab"))
            .is_none()
    );
    let sync = file
        .itemWithTitle(&NSString::from_str("Sync Current Account"))
        .unwrap();
    assert_eq!(sync.keyEquivalentModifierMask(), CMD | OPTION);
    let messages = menu
        .itemWithTitle(&NSString::from_str("Message"))
        .unwrap()
        .submenu()
        .unwrap();
    for (title, key, modifiers) in [
        ("Reply", "r", CMD),
        ("Reply All", "r", CMD | SHIFT),
        ("Forward", "f", CMD | SHIFT),
        ("Send", "\r", CMD),
    ] {
        let command = messages.itemWithTitle(&NSString::from_str(title)).unwrap();
        assert_eq!(command.keyEquivalent().to_string(), key);
        assert_eq!(command.keyEquivalentModifierMask(), modifiers);
    }
    assert!(!Command::Send.enabled(ui));
    let app_menu = menu.itemAtIndex(0).unwrap().submenu().unwrap();
    let update = app_menu
        .itemWithTitle(&NSString::from_str("Check for Updates…"))
        .expect("native update command");
    let has_feed = NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str("SUFeedURL"))
        .is_some();
    if has_feed {
        assert_eq!(update.action(), Some(sel!(checkForUpdates:)));
        assert!(update.target().is_some(), "missing Sparkle controller");
    } else {
        assert!(!update.isEnabled());
    }
    let settings = app_menu
        .itemWithTitle(&NSString::from_str("Settings…"))
        .expect("native Settings command");
    let target = settings.target().expect("live menu target");
    let accepted: bool = unsafe { objc2::msg_send![&*target, validateMenuItem: &*settings] };
    assert!(accepted);
    unsafe {
        let _: () = objc2::msg_send![&*target, performGrapeMailCommand: &*settings];
    }
    assert_eq!(ui.get_active_tab(), SETTINGS);
    open_about_for_smoke_test();
    assert!(ui.get_about_visible());
    assert!(!ui.get_about_version().is_empty());
    ui.invoke_select_tab(previous);
}

fn open_about_for_smoke_test() {
    let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    let app_menu = app
        .mainMenu()
        .unwrap()
        .itemAtIndex(0)
        .unwrap()
        .submenu()
        .unwrap();
    let about = app_menu
        .itemWithTitle(&NSString::from_str("About GrapeMail"))
        .expect("custom About command");
    assert_eq!(
        app_menu
            .itemArray()
            .iter()
            .filter(|item| item.title().to_string() == "About GrapeMail")
            .count(),
        1
    );
    assert_eq!(about.action(), Some(sel!(performGrapeMailCommand:)));
    let target = about.target().expect("live About target");
    unsafe {
        let _: () = objc2::msg_send![&*target, performGrapeMailCommand: &*about];
    }
}

pub fn verify_new_mail(ui: &AppWindow) {
    assert!(Command::NewMail.enabled(ui));
    let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    let file = app
        .mainMenu()
        .unwrap()
        .itemWithTitle(&NSString::from_str("File"))
        .unwrap()
        .submenu()
        .unwrap();
    let item = file.itemWithTitle(&NSString::from_str("New Mail")).unwrap();
    assert_eq!(item.keyEquivalent().to_string(), "n");
    assert_eq!(item.keyEquivalentModifierMask(), CMD);
    let target = item.target().unwrap();
    let enabled: bool = unsafe { objc2::msg_send![&*target, validateMenuItem: &*item] };
    assert!(enabled);
    unsafe {
        let _: () = objc2::msg_send![&*target, performGrapeMailCommand: &*item];
    }
}
