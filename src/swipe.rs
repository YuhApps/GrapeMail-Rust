//! Route trackpad swipes and elastic scrolling over the sidebar and message list.
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use slint::{
    ComponentHandle, Model, Timer, TimerMode,
    winit_030::{
        EventResult,
        winit::event::{MouseScrollDelta, TouchPhase, WindowEvent},
    },
};

use crate::{AppWindow, FIRST_GMAIL_TAB, SwipeAction};

const REVEAL_WIDTH: f32 = 118.0;
const REVEAL_THRESHOLD: f32 = 48.0;
const EDGE_REBOUND_DELAY: Duration = Duration::from_millis(65);
const SCROLL_IDLE: Duration = Duration::from_millis(110);

#[derive(Default)]
pub struct Swipe {
    cursor: Option<(f32, f32)>,
    axis: Axis,
    horizontal_end: Option<Instant>,
    messages: ElasticScroll,
    folders: ElasticScroll,
}

#[derive(Clone, Copy)]
enum Pane {
    Messages,
    Folders,
}

impl Pane {
    fn position(self, ui: &AppWindow) -> (f32, f32, f32) {
        match self {
            Self::Messages => (
                ui.get_list_offset(),
                ui.get_list_scroll_range(),
                ui.get_list_overshoot(),
            ),
            Self::Folders => (
                ui.get_sidebar_offset(),
                ui.get_sidebar_scroll_range(),
                ui.get_sidebar_overshoot(),
            ),
        }
    }

    fn set_offset(self, ui: &AppWindow, offset: f32) {
        match self {
            Self::Messages => {
                ui.set_list_offset(offset);
                ui.invoke_flash_list_scroller();
            }
            Self::Folders => {
                ui.set_sidebar_offset(offset);
                ui.invoke_flash_sidebar_scroller();
            }
        }
    }

    fn set_pull(self, ui: &AppWindow, pull: f32, springing: bool) {
        match self {
            Self::Messages => {
                ui.set_list_springing(springing);
                ui.set_list_overshoot(pull);
            }
            Self::Folders => {
                ui.set_sidebar_springing(springing);
                ui.set_sidebar_overshoot(pull);
            }
        }
    }

    fn spring_to_edge(self, ui: &AppWindow) {
        if self.position(ui).2 != 0.0 {
            self.set_pull(ui, 0.0, true);
        }
    }
}

#[derive(Default)]
struct ElasticScroll {
    timeout: Timer,
    edge: Cell<f32>,
    last_delta: Cell<Option<Instant>>,
}

impl ElasticScroll {
    fn start_touch(&self) {
        if self
            .last_delta
            .get()
            .is_none_or(|previous| previous.elapsed() >= Duration::from_millis(40))
        {
            self.edge.set(0.0);
        }
    }

    fn scroll(&self, ui: &AppWindow, pane: Pane, delta: f32) {
        let now = Instant::now();
        if self
            .last_delta
            .replace(Some(now))
            .is_none_or(|previous| now.duration_since(previous) >= SCROLL_IDLE)
        {
            self.edge.set(0.0);
        }

        let (offset, range, overshoot) = pane.position(ui);
        let target = offset + overshoot + delta;
        let bounded = target.clamp(-range, 0.0);
        let pull = (target - bounded).clamp(-350.0, 350.0);
        pane.set_offset(ui, bounded);

        // Winit merges touch and momentum phases on macOS. Once an edge is
        // rebounding, ignore the rest of the outward momentum at that edge.
        if pull != 0.0 && overshoot == 0.0 && self.edge.get() == pull.signum() {
            return;
        }

        pane.set_pull(ui, pull, false);
        if pull == 0.0 {
            self.edge.set(0.0);
            self.timeout.stop();
        } else if !self.timeout.running() {
            self.edge.set(pull.signum());
            let weak = ui.as_weak();
            self.timeout
                .start(TimerMode::SingleShot, EDGE_REBOUND_DELAY, move || {
                    if let Some(ui) = weak.upgrade() {
                        pane.spring_to_edge(&ui);
                    }
                });
        }
    }

    fn finish(&self, ui: &AppWindow, pane: Pane) {
        self.timeout.stop();
        pane.spring_to_edge(ui);
    }
}

#[derive(Default)]
enum Axis {
    #[default]
    Pending,
    Vertical,
    Horizontal {
        id: i32,
        offset: f32,
    },
    Momentum,
}

pub fn clear(ui: &AppWindow) {
    ui.set_swipe_offset(0.0);
    ui.set_swipe_id(-1);
}

pub fn reveal(ui: &AppWindow, id: i32, direction: i32) {
    let (min, max) = swipe_limits(ui);
    if (direction < 0 && min == 0.0) || (direction > 0 && max == 0.0) {
        clear(ui);
        return;
    }
    ui.set_swipe_id(id);
    ui.set_swipe_offset(REVEAL_WIDTH * direction as f32);
}

fn swipe_limits(ui: &AppWindow) -> (f32, f32) {
    (
        if ui.get_effective_swipe_left() == SwipeAction::Disabled {
            0.0
        } else {
            -REVEAL_WIDTH
        },
        if ui.get_effective_swipe_right() == SwipeAction::Disabled {
            0.0
        } else {
            REVEAL_WIDTH
        },
    )
}

impl Swipe {
    pub fn cursor(&self) -> Option<(f32, f32)> {
        self.cursor
    }

    pub fn event(&mut self, ui: &AppWindow, event: &WindowEvent) -> EventResult {
        let scale = ui.window().scale_factor();
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x as f32 / scale, position.y as f32 / scale));
            }
            WindowEvent::CursorLeft { .. } => self.cursor = None,
            WindowEvent::Focused(false) => {
                self.axis = Axis::Pending;
                self.finish_vertical_scroll(ui);
                self.messages.edge.set(0.0);
                self.folders.edge.set(0.0);
                clear(ui);
            }
            WindowEvent::MouseWheel {
                delta: MouseScrollDelta::PixelDelta(delta),
                phase,
                ..
            } => {
                let x = delta.x as f32 / scale;
                let y = delta.y as f32 / scale;
                // A new touch can announce itself before sending a nonzero delta.
                if *phase == TouchPhase::Started && x == 0.0 && y == 0.0 {
                    self.messages.start_touch();
                    self.folders.start_touch();
                }
                let gesture = self.scroll(ui, x, y, *phase);
                if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                    self.finish_vertical_scroll(ui);
                } else if gesture == EventResult::Propagate
                    && (matches!(self.axis, Axis::Vertical) || y.abs() >= x.abs())
                    && self.scroll_vertically(ui, y)
                {
                    return EventResult::PreventDefault;
                }
                return gesture;
            }
            WindowEvent::MouseWheel { .. } => {
                self.finish_vertical_scroll(ui);
                self.messages.edge.set(0.0);
                self.folders.edge.set(0.0);
                clear(ui);
            }
            _ => {}
        }
        EventResult::Propagate
    }

    pub fn scroll(&mut self, ui: &AppWindow, x: f32, y: f32, phase: TouchPhase) -> EventResult {
        if !matches!(ui.get_active_tab(), 0 | 1 | FIRST_GMAIL_TAB..)
            || ui.get_composer()
            || ui.get_picker()
        {
            self.axis = Axis::Pending;
            return EventResult::Propagate;
        }
        if phase == TouchPhase::Started {
            self.axis = if self
                .horizontal_end
                .is_some_and(|time| time.elapsed() < Duration::from_millis(100))
                && x.abs() >= y.abs()
            {
                Axis::Momentum
            } else {
                Axis::Pending
            };
            self.horizontal_end = None;
        }
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            let axis = std::mem::take(&mut self.axis);
            return match axis {
                Axis::Horizontal { id, offset } if ui.get_swipe_id() == id => {
                    if phase == TouchPhase::Cancelled || offset.abs() < REVEAL_THRESHOLD {
                        clear(ui);
                    } else {
                        ui.set_swipe_offset(REVEAL_WIDTH.copysign(offset));
                    }
                    self.horizontal_end = Some(Instant::now());
                    EventResult::PreventDefault
                }
                Axis::Momentum => EventResult::PreventDefault,
                _ => EventResult::Propagate,
            };
        }
        if matches!(self.axis, Axis::Pending) {
            if x.abs() > y.abs() * 1.35 && x.abs() >= 1.0 {
                let Some(id) = self.row_at_cursor(ui) else {
                    return EventResult::Propagate;
                };
                let offset = if ui.get_swipe_id() == id {
                    ui.get_swipe_offset()
                } else {
                    0.0
                };
                ui.set_swipe_id(id);
                self.axis = Axis::Horizontal { id, offset };
            } else if y.abs() >= 1.0 {
                self.axis = Axis::Vertical;
                clear(ui);
            }
        }
        match &mut self.axis {
            Axis::Horizontal { id, offset } if ui.get_swipe_id() == *id => {
                let (min, max) = swipe_limits(ui);
                *offset = (*offset + x).clamp(min, max);
                ui.set_swipe_offset(*offset);
                EventResult::PreventDefault
            }
            Axis::Momentum => EventResult::PreventDefault,
            _ => EventResult::Propagate,
        }
    }

    fn scroll_vertically(&self, ui: &AppWindow, delta: f32) -> bool {
        if delta == 0.0
            || !matches!(ui.get_active_tab(), 0 | 1 | FIRST_GMAIL_TAB..)
            || ui.get_composer()
            || ui.get_picker()
        {
            return false;
        }
        if self.list_cursor(ui).is_some() {
            self.messages.scroll(ui, Pane::Messages, delta);
        } else if self.over_folders(ui) {
            self.folders.scroll(ui, Pane::Folders, delta);
        } else {
            return false;
        }
        true
    }

    fn finish_vertical_scroll(&self, ui: &AppWindow) {
        self.messages.finish(ui, Pane::Messages);
        self.folders.finish(ui, Pane::Folders);
    }

    fn over_folders(&self, ui: &AppWindow) -> bool {
        let Some((x, y)) = self.cursor else {
            return false;
        };
        let local_y = y - ui.get_sidebar_list_y();
        ui.get_active_tab() >= FIRST_GMAIL_TAB
            && x >= 0.0
            && x < ui.get_sidebar_list_width()
            && local_y >= 0.0
            && local_y < ui.get_sidebar_list_height()
    }

    fn list_cursor(&self, ui: &AppWindow) -> Option<f32> {
        let (x, y) = self.cursor?;
        let local_x = x - ui.get_list_x();
        let local_y = y - ui.get_list_y();
        (local_x >= 0.0
            && local_x < ui.get_list_area_width() - 10.0
            && local_y >= 0.0
            && local_y < ui.get_list_area_height())
        .then_some(local_y)
    }

    fn row_at_cursor(&self, ui: &AppWindow) -> Option<i32> {
        let local_y = self.list_cursor(ui)?;
        let index = ((local_y - ui.get_list_offset()) / ui.get_mail_row_height()).floor() as usize;
        ui.get_messages().row_data(index).map(|row| row.id)
    }

    pub fn check_elastic_edges(ui: &AppWindow) {
        let swipe = Self {
            cursor: Some((ui.get_list_x() + 50.0, ui.get_list_y() + 20.0)),
            ..Self::default()
        };
        let saved = ui.get_list_offset();
        ui.set_list_offset(0.0);
        assert!(swipe.scroll_vertically(ui, 30.0));
        assert_eq!(ui.get_list_offset(), 0.0);
        assert!(ui.get_list_overshoot() > 0.0);
        swipe.finish_vertical_scroll(ui);
        assert_eq!(ui.get_list_overshoot(), 0.0);
        for _ in 0..16 {
            assert!(swipe.scroll_vertically(ui, 2.0));
            assert_eq!(ui.get_list_overshoot(), 0.0);
            assert!(ui.get_list_springing());
        }
        assert!(swipe.scroll_vertically(ui, -8.0));
        assert_eq!(ui.get_list_offset(), -8.0);
        assert!(ui.get_list_scroll_range() > 0.0);
        ui.set_list_offset(-ui.get_list_scroll_range());
        assert!(swipe.scroll_vertically(ui, -30.0));
        assert!(ui.get_list_overshoot() < 0.0);
        swipe.finish_vertical_scroll(ui);
        assert_eq!(ui.get_list_overshoot(), 0.0);
        assert!(swipe.scroll_vertically(ui, -2.0));
        assert_eq!(ui.get_list_overshoot(), 0.0);
        swipe
            .messages
            .last_delta
            .set(Some(Instant::now() - SCROLL_IDLE));
        assert!(swipe.scroll_vertically(ui, -12.0));
        assert!(ui.get_list_overshoot() < 0.0);
        swipe.finish_vertical_scroll(ui);
        ui.set_list_offset(saved);
    }

    pub fn check_folder_edges(ui: &AppWindow) {
        let items = ui.get_gmail_custom_folders();
        let folders = (0..32)
            .map(|index| crate::GmailFolder {
                id: format!("fixture-{index}").into(),
                name: format!("Folder {index}").into(),
                icon: 8,
                custom: true,
                unread: 0,
            })
            .collect::<Vec<_>>();
        ui.set_gmail_custom_folders(slint::ModelRc::new(slint::VecModel::from(folders)));

        let always_visible = ui.get_scrollers_always_visible();
        ui.set_scrollers_always_visible(false);
        let overlay_width = ui.get_sidebar_list_width();
        ui.set_scrollers_always_visible(true);
        assert_eq!(overlay_width - ui.get_sidebar_list_width(), 14.0);
        ui.set_scrollers_always_visible(always_visible);

        let saved = ui.get_sidebar_offset();
        let saved_message_offset = ui.get_list_offset();
        let top = ui.get_sidebar_list_y();
        let mut swipe = Self {
            cursor: Some((50.0, top - 5.0)),
            ..Self::default()
        };
        assert!(!swipe.scroll_vertically(ui, 30.0), "New mail stays fixed");
        swipe.cursor = Some((50.0, top + 20.0));

        ui.set_sidebar_offset(0.0);
        assert!(swipe.scroll_vertically(ui, 30.0));
        assert_eq!(ui.get_sidebar_offset(), 0.0);
        assert!(ui.get_sidebar_overshoot() > 0.0);
        swipe.finish_vertical_scroll(ui);
        assert!(ui.get_sidebar_springing());
        assert_eq!(ui.get_sidebar_overshoot(), 0.0);
        assert!(swipe.scroll_vertically(ui, 2.0));
        assert_eq!(
            ui.get_sidebar_overshoot(),
            0.0,
            "ignore outward momentum during rebound"
        );

        let bottom = -ui.get_sidebar_scroll_range();
        assert!(bottom < 0.0);
        ui.set_sidebar_offset(bottom);
        assert!(swipe.scroll_vertically(ui, -30.0));
        assert_eq!(ui.get_sidebar_offset(), bottom);
        assert!(ui.get_sidebar_overshoot() < 0.0);
        swipe.finish_vertical_scroll(ui);
        assert_eq!(ui.get_sidebar_overshoot(), 0.0);
        assert_eq!(ui.get_list_offset(), saved_message_offset);
        assert_eq!(ui.get_list_overshoot(), 0.0);

        ui.set_gmail_custom_folders(items);
        ui.set_sidebar_offset(saved);
    }

    // Exercise the same path as native wheel phases without synthesizing macOS input.
    pub fn check_first_row(ui: &AppWindow, direction: f32) {
        let mut swipe = Self {
            cursor: Some((ui.get_list_x() + 50.0, ui.get_list_y() + 20.0)),
            ..Self::default()
        };
        let row = swipe.row_at_cursor(ui).expect("first sample row");
        assert_eq!(
            swipe.scroll(ui, 0.0, 25.0, TouchPhase::Started),
            EventResult::Propagate
        );
        assert_eq!(ui.get_swipe_id(), -1);
        swipe.scroll(ui, 0.0, 0.0, TouchPhase::Ended);
        assert_eq!(
            swipe.scroll(ui, 72.0 * direction, 2.0, TouchPhase::Started),
            EventResult::PreventDefault
        );
        assert_eq!(
            swipe.scroll(ui, 0.0, 0.0, TouchPhase::Ended),
            EventResult::PreventDefault
        );
        assert_eq!(ui.get_swipe_id(), row);
        assert_eq!(ui.get_swipe_offset(), REVEAL_WIDTH * direction);
    }
}
