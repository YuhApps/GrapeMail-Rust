use std::{cell::Cell, path::PathBuf};

use serde::Deserialize;
use slint::winit_030::winit::window::Window;
use wry::{
    DragDropEvent, Rect, WebView, WebViewBuilder,
    dpi::{LogicalPosition, LogicalSize},
};

use crate::AppWindow;

const PAGE: &str = include_str!("../ui/composer.html");

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Ready,
    Changed,
    Send,
    #[serde(rename = "send-shortcut")]
    SendShortcut,
    #[serde(rename = "editor-click")]
    EditorClick,
}

#[derive(Deserialize)]
pub struct Message {
    pub kind: Kind,
    pub draft: Option<u64>,
    pub request: Option<u64>,
    #[serde(default)]
    pub plain: String,
    #[serde(default)]
    pub html: String,
    #[serde(default)]
    pub oversized: bool,
    #[serde(default)]
    pub plain_mode: bool,
}

pub struct Composer {
    webview: WebView,
    draft: Option<u64>,
    bounds: Option<[i32; 4]>,
    appearance: Option<(bool, bool, [slint::Color; 2], bool)>,
    visible: bool,
}

impl Composer {
    pub fn new(
        window: &Window,
        receive: impl Fn(Message) + 'static,
        attach: impl Fn(Vec<PathBuf>) + 'static,
    ) -> wry::Result<Self> {
        let dragging_files = Cell::new(false);

        let webview = crate::ui_font::add_to(WebViewBuilder::new())
            .with_visible(false)
            .with_focused(false)
            .with_incognito(true)
            .with_html(PAGE.replace("/* ui-font */", crate::ui_font::FACE))
            .with_drag_drop_handler(move |event| match event {
                DragDropEvent::Enter { paths, .. } => {
                    dragging_files.set(!paths.is_empty());
                    dragging_files.get()
                }
                DragDropEvent::Over { .. } => dragging_files.get(),
                DragDropEvent::Leave => dragging_files.replace(false),
                DragDropEvent::Drop { paths, .. } => {
                    dragging_files.set(false);
                    if paths.is_empty() {
                        return false;
                    }
                    attach(paths);
                    true
                }
                _ => false,
            })
            .with_navigation_handler(|url| url == "about:blank")
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_ipc_handler(move |request| {
                let body = request.body();
                if body.len() <= 15_000_000
                    && let Ok(message) = serde_json::from_str::<Message>(body)
                {
                    receive(message);
                }
            })
            .build_as_child(window)?;
        Ok(Self {
            webview,
            draft: None,
            bounds: None,
            appearance: None,
            visible: false,
        })
    }

    pub fn sync(
        &mut self,
        ui: &AppWindow,
        ready: bool,
        draft: u64,
        html: Option<&str>,
        plain_mode: bool,
        parked: impl Iterator<Item = u64>,
    ) -> wry::Result<bool> {
        let visible = ui.get_editor_visible() && ready;
        if !visible {
            if self.visible {
                self.webview.set_visible(false)?;
                self.visible = false;
            }
            return Ok(false);
        }

        if self.draft != Some(draft) {
            let text = serde_json::to_string(ui.get_draft_body().as_str())
                .expect("a string is JSON-serializable");
            let html = serde_json::to_string(&html).expect("a string is JSON-serializable");
            let parked = serde_json::to_string(&parked.collect::<Vec<_>>())
                .expect("draft IDs are JSON-serializable");
            self.webview.evaluate_script(&format!(
                "window.setDraft({draft}, {text}, {html}, {plain_mode}, {parked})"
            ))?;
            self.draft = Some(draft);
        }
        let appearance = (
            ui.get_dark(),
            ui.get_draft_sending(),
            [ui.get_theme_accent(), ui.get_composer_chrome()],
            ui.get_sender_menu_visible(),
        );
        if self.appearance != Some(appearance) {
            self.webview.evaluate_script(&format!(
                "window.setEditorAppearance({}, {}, '{}', '{}', {})",
                appearance.0,
                appearance.1,
                crate::css_color(appearance.2[0]),
                crate::css_color(appearance.2[1]),
                appearance.3
            ))?;
            self.appearance = Some(appearance);
        }
        let bounds = [
            ui.get_editor_x().round() as i32,
            ui.get_editor_y().round() as i32,
            ui.get_editor_width().round().max(1.0) as i32,
            ui.get_editor_height().round().max(1.0) as i32,
        ];
        if self.bounds != Some(bounds) {
            let [x, y, width, height] = bounds;
            self.webview.set_bounds(Rect {
                position: LogicalPosition::new(x, y).into(),
                size: LogicalSize::new(width, height).into(),
            })?;
            self.bounds = Some(bounds);
        }
        if !self.visible {
            self.webview.set_visible(true)?;
            self.visible = true;
        }
        Ok(true)
    }

    pub fn capture(&self, draft: u64, request: u64) -> wry::Result<()> {
        self.webview
            .evaluate_script(&format!("window.captureDraft({draft}, {request})"))
    }
}
