use slint::{ComponentHandle, winit_030::winit::window::Window};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{Rect, WebView, WebViewBuilder, WebViewExtMacOS};

use crate::AppWindow;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Appearance {
    pub dark: bool,
    pub menu_hover: slint::Color,
}

impl Appearance {
    pub fn from_ui(ui: &AppWindow) -> Self {
        Self {
            dark: ui.get_dark(),
            menu_hover: ui.get_theme_hover_tint(),
        }
    }
}

pub enum Event {
    Menu(MenuEvent),
    Message(MessageAction),
    Download(DownloadAttachment),
}

pub enum Focus {
    Unread(Vec<String>),
    Last,
    Message(String),
}

#[derive(serde::Deserialize)]
struct LinkCommand {
    link: String,
    action: LinkAction,
    x: f64,
    y: f64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum LinkAction {
    Open,
    Copy,
    Share,
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum MenuEvent {
    Ready {
        menu: u64,
    },
    Dismiss {
        menu: u64,
    },
    Toggle(LabelToggle),
    Resize {
        menu: u64,
        height: u32,
    },
    Activate {
        menu: u64,
        index: usize,
        #[serde(default)]
        custom: Option<String>,
    },
}

#[derive(serde::Deserialize)]
pub struct LabelToggle {
    pub menu: u64,
    pub label: String,
    pub checked: bool,
}

#[derive(serde::Serialize)]
pub struct SnoozeMenu {
    pub date: String,
    pub time: String,
    pub current: Option<String>,
    pub custom_index: usize,
}

#[derive(serde::Serialize)]
pub struct LabelOption {
    pub id: String,
    pub name: String,
    pub checked: bool,
}

#[derive(serde::Deserialize)]
pub struct DownloadAttachment {
    pub tab: i32,
    pub thread: String,
    pub message: String,
    pub attachment: Option<String>,
    pub all: bool,
}

#[derive(serde::Deserialize)]
pub struct MessageAction {
    pub tab: i32,
    pub thread: String,
    pub message: String,
    pub trash_folder: bool,
    pub action: MessageActionKind,
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageActionKind {
    Reply,
    Read,
    Unread,
    Forward,
    Delete,
    BlockSender,
    UnblockSender,
}

impl MessageActionKind {
    pub fn compose_mode(self) -> Option<crate::ComposeMode> {
        match self {
            Self::Reply => Some(crate::ComposeMode::Reply),
            Self::Forward => Some(crate::ComposeMode::Forward),
            _ => None,
        }
    }
}

pub struct Reader {
    webview: WebView,
    menu_view: WebView,
    popup: Option<(u64, bool)>,
    snooze_bounds: Option<(Geometry, f32)>,
    geometry: Option<Geometry>,
    last_html: String,
    visible: bool,
    test_link_opened: Option<Rc<Cell<bool>>>,
}

#[derive(Clone, Copy, PartialEq)]
struct Geometry {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Geometry {
    fn from_ui(ui: &AppWindow) -> Self {
        Self {
            x: ui.get_reader_x().round(),
            y: ui.get_reader_y().round(),
            width: ui.get_reader_width().round().max(1.0),
            height: ui.get_reader_height().round().max(1.0),
        }
    }

    fn bounds(self) -> Rect {
        Rect {
            position: LogicalPosition::new(self.x as f64, self.y as f64).into(),
            size: LogicalSize::new(self.width as f64, self.height as f64).into(),
        }
    }
}

impl Reader {
    pub fn new(
        ui: &AppWindow,
        window: &Window,
        receive: impl Fn(Event) + 'static,
    ) -> wry::Result<Self> {
        let receive = Rc::new(receive);
        let message = receive.clone();
        let share_view = Rc::new(RefCell::new(None::<objc2::rc::Weak<objc2_app_kit::NSView>>));
        let share_anchor = share_view.clone();
        let share_picker = RefCell::new(None);
        let test_link_opened = ui.get_sample_mode().then(|| Rc::new(Cell::new(false)));
        let test_link = test_link_opened.clone();
        let test_popup = test_link_opened.clone();
        let test_ipc_link = test_link_opened.clone();
        let webview = crate::ui_font::add_to(WebViewBuilder::new())
            .with_visible(false)
            .with_incognito(true)
            .with_navigation_handler(move |url| {
                if let Some(url) = crate::email_preview::external_mail_link(&url)
                    .or_else(|| crate::email_preview::decode_mail_link(&url))
                {
                    open_reader_link(&url, test_link.as_deref());
                }
                matches!(url.as_str(), "about:blank" | "about:srcdoc")
            })
            .with_new_window_req_handler(move |url, _| {
                if let Some(url) = crate::email_preview::external_mail_link(&url)
                    .or_else(|| crate::email_preview::decode_mail_link(&url))
                {
                    open_reader_link(&url, test_popup.as_deref());
                }
                wry::NewWindowResponse::Deny
            })
            .with_ipc_handler(move |request| {
                if request.body().len() <= 13_000
                    && let Ok(command) = serde_json::from_str::<LinkCommand>(request.body())
                    && let Some(url) = crate::email_preview::external_mail_link(&command.link)
                        .or_else(|| crate::email_preview::decode_mail_link(&command.link))
                {
                    match command.action {
                        LinkAction::Open => open_reader_link(&url, test_ipc_link.as_deref()),
                        LinkAction::Copy => crate::chrome::copy_mail_link(&url),
                        LinkAction::Share => {
                            if let Some(view) = share_anchor
                                .borrow()
                                .as_ref()
                                .and_then(objc2::rc::Weak::load)
                            {
                                share_picker.replace(crate::chrome::share_mail_link(
                                    &view, &url, command.x, command.y,
                                ));
                            }
                        }
                    }
                    return;
                }
                if request.body().len() > 512 {
                    return;
                }
                if let Ok(action) = serde_json::from_str::<MessageAction>(request.body()) {
                    message(Event::Message(action));
                } else if let Ok(download) =
                    serde_json::from_str::<DownloadAttachment>(request.body())
                {
                    message(Event::Download(download));
                }
            })
            .with_bounds(Geometry::from_ui(ui).bounds())
            .build_as_child(window)?;
        *share_view.borrow_mut() = Some(objc2::rc::Weak::new(&webview.webview()));

        // Build the overlay as a younger sibling so it can cross the reading pane's top edge.
        let menu_view = crate::ui_font::add_to(WebViewBuilder::new())
            .with_visible(false)
            .with_focused(false)
            .with_transparent(true)
            .with_incognito(true)
            .with_navigation_handler(|url| url == "about:blank")
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_ipc_handler(move |request| {
                if request.body().len() <= 512
                    && let Ok(event) = serde_json::from_str::<MenuEvent>(request.body())
                {
                    receive(Event::Menu(event));
                }
            })
            .build_as_child(window)?;

        Ok(Self {
            webview,
            menu_view,
            popup: None,
            snooze_bounds: None,
            geometry: None,
            last_html: String::new(),
            visible: false,
            test_link_opened,
        })
    }

    pub fn sync_geometry(&mut self, ui: &AppWindow) -> wry::Result<()> {
        let visible = ui.get_reader_visible();
        let geometry = Geometry::from_ui(ui);
        if visible && self.geometry != Some(geometry) {
            self.close_menu();
            self.webview.set_bounds(geometry.bounds())?;
            self.geometry = Some(geometry);
        }
        if self.visible != visible {
            if !visible {
                self.close_menu();
            }
            self.webview.set_visible(visible)?;
            self.visible = visible;
        }
        Ok(())
    }

    pub fn load(&mut self, html: String, reopen: bool) -> wry::Result<()> {
        if reopen || self.last_html != html {
            self.close_menu();
            self.webview.load_html(&html)?;
            self.last_html = html;
        }
        Ok(())
    }

    pub fn show_labels(
        &mut self,
        ui: &AppWindow,
        menu: u64,
        right: f32,
        bottom: f32,
        choices: &[LabelOption],
    ) -> wry::Result<bool> {
        if self.popup.is_some() {
            self.close_menu();
            return Ok(false);
        }

        let size = ui.window().size();
        let scale = ui.window().scale_factor();
        let window_width = size.width as f32 / scale;
        let window_height = size.height as f32 / scale;
        let inset = 8.0;
        let width = 254.0_f32.min(window_width);
        // The visible card starts two points below its button. The extra transparent
        // area around it lets the overlay draw its shadow across the pane divider.
        let y = (bottom + 2.0 - inset).max(0.0);
        let height = (choices.len().max(1) as f32 * 32.0 + 30.0)
            .min(306.0)
            .min((window_height - y).max(1.0));
        let x = (right + inset - width).clamp(0.0, (window_width - width).max(0.0));
        self.menu_view.set_bounds(
            Geometry {
                x,
                y,
                width,
                height,
            }
            .bounds(),
        )?;

        let payload = serde_json::json!({
            "menu": menu,
            "dark": ui.get_dark(),
            "choices": choices,
            "accent": crate::css_color(ui.get_theme_accent()),
            "hover": crate::css_color(ui.get_theme_wash()),
            "icons": [
                include_str!("../ui/icons/lucide/tag.svg"),
                include_str!("../ui/icons/lucide/tag-solid.svg"),
            ],
        })
        .to_string()
        .replace('<', r"\u003c");
        let script = include_str!("../ui/label-menu.js");
        let html = format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; font-src grapemail-font:; script-src 'nonce-grapemail-labels'"><style>{}</style></head><body>
            <script nonce="grapemail-labels">const labelData = {payload};{script}</script></body></html>"#,
            crate::ui_font::FACE
        );
        self.menu_view.load_html(&html)?;
        self.popup = Some((menu, false));
        Ok(true)
    }

    pub fn show_context_menu(
        &mut self,
        ui: &AppWindow,
        menu: u64,
        cursor: (f32, f32),
        items: &[crate::thread_menu::Item],
        enabled: bool,
        label: &'static str,
    ) -> wry::Result<()> {
        self.show_action_menu(ui, menu, cursor, items, enabled, label, None)
    }

    pub fn show_snooze_menu(
        &mut self,
        ui: &AppWindow,
        menu: u64,
        anchor: (f32, f32),
        snooze: &SnoozeMenu,
    ) -> wry::Result<()> {
        let items = crate::thread_menu::snooze_items(snooze.current.is_some());
        self.show_action_menu(
            ui,
            menu,
            anchor,
            &items,
            true,
            "Snooze thread",
            Some(snooze),
        )
    }

    fn show_action_menu(
        &mut self,
        ui: &AppWindow,
        menu: u64,
        cursor: (f32, f32),
        items: &[crate::thread_menu::Item],
        enabled: bool,
        label: &'static str,
        snooze: Option<&SnoozeMenu>,
    ) -> wry::Result<()> {
        self.close_menu();
        let size = ui.window().size();
        let scale = ui.window().scale_factor();
        let (window_width, window_height) = (size.width as f32 / scale, size.height as f32 / scale);
        let width = if snooze.is_some() {
            264.0_f32
        } else if label == "Sender actions" {
            366.0_f32
        } else {
            221.0_f32
        }
        .min(window_width);
        let heading_height = if snooze.and_then(|snooze| snooze.current.as_ref()).is_some() {
            26.0
        } else {
            0.0
        };
        let height = (items.len() as f32 * 33.0 + 28.0 + heading_height).min(window_height);
        let (cursor_x, cursor_y) = cursor;
        let x = (cursor_x - 8.0).clamp(0.0, window_width - width);
        let y = if cursor_y + height - 8.0 <= window_height {
            cursor_y - 8.0
        } else {
            cursor_y + 8.0 - height
        }
        .clamp(0.0, window_height - height);
        let bounds = Geometry {
            x,
            y,
            width,
            height,
        };
        self.menu_view.set_bounds(bounds.bounds())?;

        let payload = serde_json::json!({
            "menu": menu, "dark": ui.get_dark(), "items": items, "enabled": enabled, "snooze": snooze,
        })
        .to_string()
        .replace('<', r"\u003c");
        let html = format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; font-src grapemail-font:; script-src 'nonce-grapemail-thread-menu'">
<style>{}{}{} .mail-menu{{--menu-hover:{}}}</style></head><body><div class="mail-menu" role="menu" aria-label="{label}"></div>
<script nonce="grapemail-thread-menu">const threadData = {payload};{}</script></body></html>"#,
            crate::ui_font::FACE,
            include_str!("../ui/mail-menu.css"),
            include_str!("../ui/thread-menu.css"),
            crate::css_color(ui.get_theme_hover_tint()),
            include_str!("../ui/thread-menu.js"),
        );
        self.menu_view.load_html(&html)?;
        self.popup = Some((menu, false));
        self.snooze_bounds = snooze.map(|_| (bounds, window_height));
        Ok(())
    }

    pub fn resize_snooze_menu(&self, menu: u64, height: u32) {
        let Some((mut bounds, window_height)) = self.snooze_bounds else {
            return;
        };
        if height > 0 && self.popup.is_some_and(|(active, _)| active == menu) {
            bounds.height = (height as f32).min(window_height);
            bounds.y = bounds.y.min(window_height - bounds.height);
            let _ = self.menu_view.set_bounds(bounds.bounds());
        }
    }

    pub fn show_snooze_error(&self, menu: u64, error: &str) {
        if self.menu_visible(menu) {
            let message = serde_json::to_string(error).expect("a string is JSON-serializable");
            let _ = self
                .menu_view
                .evaluate_script(&format!("showSnoozeError({message})"));
        }
    }

    pub fn menu_visible(&self, menu: u64) -> bool {
        self.popup == Some((menu, true))
    }

    pub fn menu_ready(&mut self, menu: u64) {
        if self.popup == Some((menu, false)) && self.menu_view.set_visible(true).is_ok() {
            self.popup = Some((menu, true));
            let _ = self.menu_view.focus();
        }
    }

    pub fn dismiss_menu(&mut self, menu: u64) {
        if self.popup.is_some_and(|(active, _)| active == menu) {
            self.close_menu();
        }
    }

    pub fn close_menu(&mut self) {
        self.snooze_bounds = None;
        if self.popup.take().is_some() {
            let _ = self.menu_view.set_visible(false);
        }
    }

    pub fn verify_snooze_fixture(
        &self,
        callback: impl Fn(String) + Send + 'static,
    ) -> wry::Result<()> {
        assert!(
            self.visible && self.popup.is_some_and(|(_, visible)| visible),
            "the Snooze menu and the message preview must both be visible"
        );
        self.menu_view.evaluate_script_with_callback(
            r#"(() => {
                const buttons = [...document.querySelectorAll('[role="menuitem"]')];
                const labels = buttons.map(button => [...button.childNodes]
                    .filter(node => node.nodeType === Node.TEXT_NODE).map(node => node.textContent).join("").trim());
                const background = getComputedStyle(document.body).backgroundColor;
                if (labels.length !== 7 || labels[0] !== "5 min" || labels[6] !== "Custom date and time"
                    || background !== "rgba(0, 0, 0, 0)") return { labels, background };
                toggleCustomSnooze();
                const form = document.getElementById("snooze-custom");
                const hasDate = form?.elements.namedItem("date").value === threadData.snooze.date;
                const hasTime = form?.elements.namedItem("time").value === threadData.snooze.time;
                const inline = buttons.every(button => button.isConnected)
                    && buttons[6].nextElementSibling === form && !form?.hidden
                    && buttons[6].getAttribute("aria-expanded") === "true";
                const submit = form?.querySelector('[type="submit"]')?.textContent === "Set snooze";
                return hasDate && hasTime && inline && submit ? true : { hasDate, hasTime, inline, submit };
            })()"#,
            callback,
        )
    }

    pub fn verify_snooze_bounds(
        &self,
        callback: impl Fn(String) + Send + 'static,
    ) -> wry::Result<()> {
        self.menu_view.evaluate_script_with_callback(
            r#"(() => {
                const bounds = document.querySelector(".snooze-menu").getBoundingClientRect();
                const form = document.getElementById("snooze-custom");
                return !form.hidden && bounds.bottom <= innerHeight;
            })()"#,
            callback,
        )
    }

    pub fn verify_label_fixture(
        &self,
        callback: impl Fn(String) + Send + 'static,
    ) -> wry::Result<()> {
        assert!(
            self.popup.is_some_and(|(_, visible)| visible),
            "label overlay never became visible"
        );
        self.menu_view.evaluate_script_with_callback(
            r#"(() => {
                const choices = document.querySelectorAll('[role="checkbox"]');
                const bounds = document.getElementById("grapemail-label-menu").getBoundingClientRect();
                if (bounds.top !== 8 || bounds.height < 76) return false;
                return choices.length === 2 && choices[0].getAttribute("aria-checked") === "true"
                    && choices[1].getAttribute("aria-checked") === "false"
                    && choices[1].querySelector("span")?.textContent === "<Other label>";
            })()"#,
            callback,
        )
    }

    pub fn verify_preview_fixture(
        &self,
        callback: impl Fn(String) + Send + 'static,
    ) -> wry::Result<()> {
        let date = chrono::DateTime::parse_from_rfc2822("Mon, 7 Dec 2026 01:57:36 +0700")
            .unwrap()
            .with_timezone(&chrono::Local);
        let checks = r#"(() => {
                const frame = document.querySelector("iframe[data-email]");
                const doc = frame?.contentDocument;
                const hero = doc?.querySelector(".fixture");
                const href = hero?.querySelector("a")?.getAttribute("href");
                if (href === "https://example.test/mail-link") sendLinkAction("open", href);
                const image = doc?.querySelector("img[data-test],img[alt='Inline fixture']");
                const remote = doc?.querySelector("img[alt='Remote fixture']");
                const htmlRenders = hero && frame.contentWindow.getComputedStyle(hero).color === "rgb(171, 18, 52)"
                    && image?.naturalWidth === 1 && remote && !remote.hasAttribute("src")
                    && frame.getBoundingClientRect().height >= 420;
                const plainBody = document.querySelector(".plain-body");
                const textFrame = document.querySelectorAll("iframe[data-email]")[1];
                const evenPadding = [plainBody, textFrame.parentElement].every(body => {
                    const style = getComputedStyle(body);
                    return [style.paddingTop, style.paddingRight, style.paddingBottom, style.paddingLeft]
                        .every(side => side === "12px");
                });
                const uiFont = [...document.fonts].some(font => font.family.includes("Google Sans Flex")
                    && font.status === "loaded") && getComputedStyle(document.querySelector("h1")).fontFamily.includes("Google Sans Flex");
                const fontSizes = getComputedStyle(document.querySelector("h1")).fontSize === "22px"
                    && getComputedStyle(plainBody.querySelector("pre")).fontSize === "13px"
                    && textFrame.contentWindow.getComputedStyle(textFrame.contentDocument.body).fontSize === "13px"
                    && frame.contentWindow.getComputedStyle(hero).fontSize === "14px";
                const quote = textFrame.contentDocument.querySelector(".gmail_quote blockquote");
                const quoteFits = quote?.textContent.includes("Original plain-text reply")
                    && quote.getBoundingClientRect().bottom <= textFrame.clientHeight;
                const body = textFrame.parentElement.getBoundingClientRect();
                const frameBounds = textFrame.getBoundingClientRect();
                const iframeInset = frameBounds.left - body.left === 12 && body.right - frameBounds.right === 12
                    && frameBounds.top - body.top === 13 && body.bottom - frameBounds.bottom === 12;
                const plainMessage = plainBody.closest("details");
                const file = plainMessage.querySelector(".attachment-download");
                const attachmentsAndAvatar = file?.getAttribute("aria-label") === "Download fixture.pdf"
                    && file?.dataset.attachment === "1"
                    && plainMessage.querySelector(".sender-avatar")?.textContent === "PS";
                const trigger = plainMessage.querySelector('button[data-message="plain-fixture"]');
                const menu = document.getElementById("message-menu");
                openMessageMenu(trigger);
                const download = menu.querySelector('[data-action="download-attachments"]');
                const messageActions = trigger?.getAttribute("aria-expanded") === "true"
                    && menu?.matches(":popover-open") && menu.querySelectorAll("button:not([hidden]):not([data-sender-command])").length === 5
                    && menu.querySelector('[data-action="unread"]')?.textContent.includes("Mark unread from here")
                    && download?.textContent.includes("Download all attachments") && !download.disabled
                    && Boolean(window.ipc?.postMessage);
                menu.hidePopover();
                const fullDate = plainMessage.querySelector(".timestamp-full");
                const compactDate = plainMessage.querySelector(".timestamp-compact");
                const expandedDate = getComputedStyle(fullDate).display !== "none"
                    && getComputedStyle(compactDate).display === "none"
                    && fullDate.textContent === "__FULL_DATE__"
                    && fullDate.closest(".timestamp").title === "__FULL_DATE__";
                plainMessage.open = false;
                const collapsedDate = getComputedStyle(fullDate).display === "none"
                    && getComputedStyle(compactDate).display !== "none"
                    && compactDate.textContent === "__COMPACT_DATE__";
                const header = plainMessage.querySelector(".message-heading");
                const sender = header.querySelector("strong").getBoundingClientRect();
                const date = header.querySelector(".timestamp").getBoundingClientRect();
                const snippet = getComputedStyle(plainMessage.querySelector(".collapsed-preview"));
                const collapsedLayout = getComputedStyle(header).display === "flex" && date.left >= sender.right
                    && date.bottom > sender.top && date.top < sender.bottom
                    && snippet.paddingTop === "6px" && snippet.color === "rgb(85, 71, 116)";
                plainMessage.open = true;
                const checks = { htmlRenders, uiFont, fontSizes, evenPadding, iframeInset,
                    quoteFits, collapsedLayout, expandedDate, collapsedDate, messageActions, attachmentsAndAvatar };
                const failed = Object.keys(checks).filter(key => !checks[key]);
                return failed.length ? failed : true;
            })()"#
            .replace("__FULL_DATE__", &date.format("%a, %-d %b %Y %H:%M:%S").to_string())
            .replace("__COMPACT_DATE__", &date.format("%d/%m/%y %H:%M").to_string());
        self.webview
            .evaluate_script_with_callback(&checks, callback)
    }

    pub fn fixture_link_opened(&self) -> bool {
        self.test_link_opened
            .as_ref()
            .is_some_and(|value| value.get())
    }

    pub fn verify_notification_fixture(
        &self,
        callback: impl Fn(String) + Send + 'static,
    ) -> wry::Result<()> {
        self.webview.evaluate_script_with_callback(
            r#"(() => {
            const message = document.getElementById("notification-message");
            const top = message?.getBoundingClientRect().top;
            const end = document.documentElement.scrollHeight - innerHeight;
            const expanded = document.querySelectorAll("details[open]").length;
            const correct = message?.open && message.querySelector("[data-message='styled-fixture']");
            const reached = top >= -2 && top < innerHeight && (top <= 2 || scrollY >= end - 2);
            return correct && expanded === 1 && reached
                ? true : { correct: Boolean(correct), expanded, top, scrollY, end, height: innerHeight };
        })()"#,
            callback,
        )
    }

    pub fn visible(&self) -> bool {
        self.visible
    }
}

fn open_reader_link(url: &url::Url, test: Option<&Cell<bool>>) {
    if let Some(test) = test {
        test.set(url.as_str() == "https://example.test/mail-link");
    } else {
        crate::chrome::open_mail_link(url);
    }
}
