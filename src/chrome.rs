//! Integrate the AppKit window controls with the Slint tab strip.
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use objc2::{AnyThread, MainThreadMarker, rc::Retained};
use objc2_app_kit::{
    NSApplication, NSButton, NSPasteboard, NSPasteboardTypeString, NSScroller, NSScrollerStyle,
    NSSharingServicePicker, NSView, NSWindow, NSWindowButton, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSRectEdge, NSSize, NSString, NSURL};
use slint::{
    ComponentHandle, Timer,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            event::{ElementState, WindowEvent},
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
        },
    },
};

pub fn set_unread_badge(count: i32) {
    if let Some(main) = MainThreadMarker::new() {
        let label = (count > 0).then(|| NSString::from_str(&count.to_string()));
        let dock = NSApplication::sharedApplication(main).dockTile();
        dock.setBadgeLabel(label.as_deref());
        dock.display();
    }
}

pub fn open_mail_link(url: &url::Url) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url.as_str())) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

pub fn copy_mail_link(url: &url::Url) {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    pasteboard.setString_forType(&NSString::from_str(url.as_str()), unsafe {
        NSPasteboardTypeString
    });
}

pub fn share_mail_link(
    view: &NSView,
    url: &url::Url,
    x: f64,
    y: f64,
) -> Option<Retained<NSSharingServicePicker>> {
    MainThreadMarker::new()?;
    let url = NSURL::URLWithString(&NSString::from_str(url.as_str()))?;
    let items = NSArray::from_slice(&[&*url]);
    // NSURL supports NSPasteboardWriting, as required by the sharing picker.
    let picker = unsafe {
        NSSharingServicePicker::initWithItems(
            NSSharingServicePicker::alloc(),
            items.cast_unchecked(),
        )
    };
    let size = view.bounds().size;
    let y = if view.isFlipped() { y } else { size.height - y };
    let anchor = NSRect::new(
        NSPoint::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height)),
        NSSize::new(1.0, 1.0),
    );
    picker.showRelativeToRect_ofView_preferredEdge(anchor, view, NSRectEdge::MaxY);
    Some(picker)
}

#[derive(Clone, Copy)]
struct OriginalLayout {
    band_height: f64,
    button_origins: [NSPoint; 3],
}

pub fn install(
    ui: &crate::AppWindow,
    strip_height: f64,
    left_inset: f64,
    observe_badge_permission: bool,
    dismiss_labels: impl Fn(Option<(f32, f32)>) + 'static,
    drop_files: impl Fn(Vec<PathBuf>) + 'static,
) {
    let window = ui.window();
    update_scroller_style(ui);
    let original = Rc::new(Cell::new(None));
    window.with_winit_window(|native| {
        apply_to_appkit_view(native, strip_height, left_inset, &original)
    });

    let weak = ui.as_weak();
    let startup = ui.as_weak();
    let startup_layout = original.clone();
    // AppKit can lay out the title bar again after the window is first shown.
    Timer::single_shot(Duration::from_millis(100), move || {
        if let Some(ui) = startup.upgrade() {
            ui.window().with_winit_window(|native| {
                apply_to_appkit_view(native, strip_height, left_inset, &startup_layout);
            });
        }
    });

    let drop_files = Rc::new(drop_files);
    let dropped_paths = Rc::new(RefCell::new(Vec::new()));
    let mut swipe = crate::swipe::Swipe::default();
    window.on_winit_window_event(move |_, event| {
        if observe_badge_permission
            && matches!(event, WindowEvent::Focused(true))
            && let Some(ui) = weak.upgrade()
        {
            crate::notifications::refresh_badge_permission(&ui);
            if ui.get_active_tab() == crate::SETTINGS {
                crate::mailto::refresh_default(&ui);
            }
        }
        if let WindowEvent::DroppedFile(path) = event
            && weak.upgrade().is_some_and(|ui| ui.get_editor_visible())
        {
            let mut pending = dropped_paths.borrow_mut();
            if pending.is_empty() {
                let (paths, drop_files) = (dropped_paths.clone(), drop_files.clone());
                Timer::single_shot(Duration::ZERO, move || {
                    let files = std::mem::take(&mut *paths.borrow_mut());
                    drop_files(files);
                });
            }
            pending.push(path.clone());
            return EventResult::PreventDefault;
        }
        match event {
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } => dismiss_labels(swipe.cursor()),
            WindowEvent::Focused(false) => dismiss_labels(None),
            _ => {}
        }
        if matches!(
            event,
            WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Focused(true)
        ) {
            let original = original.clone();
            let weak = weak.clone();
            // AppKit can reposition the buttons during a resize or fullscreen transition.
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    ui.window().with_winit_window(|native| {
                        apply_to_appkit_view(native, strip_height, left_inset, &original);
                    });
                }
            });
        }
        weak.upgrade().map_or(EventResult::Propagate, |ui| {
            if matches!(
                event,
                WindowEvent::Focused(true)
                    | WindowEvent::MouseWheel {
                        phase: slint::winit_030::winit::event::TouchPhase::Started,
                        ..
                    }
            ) {
                update_scroller_style(&ui);
            }
            swipe.event(&ui, event)
        })
    });
}

fn update_scroller_style(ui: &crate::AppWindow) {
    if let Some(main_thread) = objc2::MainThreadMarker::new() {
        ui.set_scrollers_always_visible(
            NSScroller::preferredScrollerStyle(main_thread) == NSScrollerStyle::Legacy,
        );
    }
}

fn apply_to_appkit_view(
    handle: &impl HasWindowHandle,
    strip_height: f64,
    left_inset: f64,
    original: &Cell<Option<OriginalLayout>>,
) {
    let Ok(handle) = handle.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    // SAFETY: Called on the Slint main thread with a live winit window handle.
    let content = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let Some(window) = content.window() else {
        return;
    };
    let Some(buttons) = traffic_lights(&window) else {
        return;
    };
    // SAFETY: The hierarchy is queried on the main thread. AppKit retains the
    // native views while the window exists, and superview() returns retained views.
    let band = unsafe { buttons[0].superview().and_then(|view| view.superview()) };
    let Some(band) = band else { return };
    let frame = band.frame();
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        if let Some(saved) = original.take() {
            let top = frame.origin.y + frame.size.height;
            band.setFrame(NSRect::new(
                NSPoint::new(frame.origin.x, top - saved.band_height),
                objc2_foundation::NSSize::new(frame.size.width, saved.band_height),
            ));
            for (button, origin) in buttons.iter().zip(saved.button_origins) {
                button.setFrameOrigin(origin);
            }
        }
        return;
    }

    if original.get().is_none() {
        original.set(Some(OriginalLayout {
            band_height: frame.size.height,
            button_origins: buttons.each_ref().map(|button| button.frame().origin),
        }));
    }
    // Anchor the title band and button centers to the full-size Slint content
    // view. The title buttons live in a nested AppKit coordinate space.
    let Some(band_parent) = (unsafe { band.superview() }) else {
        return;
    };
    let bounds = content.bounds();
    let top = if content.isFlipped() {
        bounds.origin.y
    } else {
        bounds.origin.y + bounds.size.height
    };
    let top_in_parent = content
        .convertPoint_toView(NSPoint::new(bounds.origin.x, top), Some(&band_parent))
        .y;
    let y = if band_parent.isFlipped() {
        top_in_parent
    } else {
        top_in_parent - strip_height
    };
    if frame.size.height != strip_height || frame.origin.y != y {
        let mut adjusted = frame;
        adjusted.size.height = strip_height;
        adjusted.origin.y = y;
        band.setFrame(adjusted);
    }

    let close_frame = buttons[0].convertRect_toView(buttons[0].bounds(), Some(content));
    let horizontal_shift = bounds.origin.x + left_inset - close_frame.origin.x;
    let center_y = top
        + if content.isFlipped() {
            strip_height / 2.0
        } else {
            -strip_height / 2.0
        };
    for button in buttons {
        let Some(parent) = (unsafe { button.superview() }) else {
            continue;
        };
        let frame = button.frame();
        let center = NSPoint::new(
            frame.origin.x + frame.size.width / 2.0,
            frame.origin.y + frame.size.height / 2.0,
        );
        let current = parent.convertPoint_toView(center, Some(content));
        let target = content.convertPoint_toView(
            NSPoint::new(current.x + horizontal_shift, center_y),
            Some(&parent),
        );
        let origin = NSPoint::new(
            frame.origin.x + target.x - center.x,
            frame.origin.y + target.y - center.y,
        );
        if (frame.origin.x - origin.x).abs() > 0.01 || (frame.origin.y - origin.y).abs() > 0.01 {
            button.setFrameOrigin(origin);
        }
    }
}

fn traffic_lights(window: &NSWindow) -> Option<[Retained<NSButton>; 3]> {
    let [Some(close), Some(minimize), Some(zoom)] = [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ]
    .map(|kind| window.standardWindowButton(kind)) else {
        return None;
    };
    Some([close, minimize, zoom])
}

pub fn verify_traffic_lights(ui: &crate::AppWindow) {
    ui.window()
        .with_winit_window(|native| {
            let handle = native.window_handle().expect("native macOS window");
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                panic!("expected AppKit")
            };
            let content = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
            let buttons = traffic_lights(&content.window().expect("attached window"))
                .expect("traffic lights");
            let bounds = content.bounds();
            let frames =
                buttons.map(|button| button.convertRect_toView(button.bounds(), Some(content)));
            let left = frames[0].origin.x - bounds.origin.x;
            assert!(
                (left - f64::from(ui.get_traffic_light_left())).abs() < 0.5,
                "close button inset: {left}"
            );
            for frame in frames {
                let center_from_bottom = frame.origin.y + frame.size.height / 2.0 - bounds.origin.y;
                let center_from_top = if content.isFlipped() {
                    center_from_bottom
                } else {
                    bounds.size.height - center_from_bottom
                };
                assert!(
                    (center_from_top - f64::from(ui.get_title_strip_height()) / 2.0).abs() < 0.5,
                    "traffic light center: {center_from_top}"
                );
            }
        })
        .expect("winit window");
}

pub fn request_close_for_smoke_test(ui: &crate::AppWindow) {
    ui.window()
        .with_winit_window(|native| {
            let handle = native.window_handle().expect("native macOS window");
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                panic!("expected AppKit")
            };
            // The winit adapter keeps the AppKit view alive for this callback.
            let content = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
            content
                .window()
                .expect("attached window")
                .performClose(None);
        })
        .expect("winit window");
}
