use std::{fs, io::Write, path::Path};

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use crate::{AppWindow, NotificationSound, SwipeAction, SyncInterval, UndoSendDelay};

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Accent {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Indigo,
    Purple,
    Pink,
    #[default]
    Black,
}

impl Accent {
    fn at(index: i32) -> Self {
        [
            Self::Red,
            Self::Orange,
            Self::Yellow,
            Self::Green,
            Self::Blue,
            Self::Indigo,
            Self::Purple,
            Self::Pink,
            Self::Black,
        ]
        .get(index as usize)
        .copied()
        .unwrap_or_default()
    }
}

fn read_accent<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Accent, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StoredAccent {
        Named(Accent),
        Legacy(i32),
    }

    Ok(match StoredAccent::deserialize(deserializer)? {
        StoredAccent::Named(accent) => accent,
        // Legacy index zero was also recorded whenever other defaults changed.
        StoredAccent::Legacy(1) => Accent::Blue,
        StoredAccent::Legacy(2) => Accent::Green,
        StoredAccent::Legacy(3) => Accent::Pink,
        StoredAccent::Legacy(4) => Accent::Orange,
        StoredAccent::Legacy(_) => Accent::Black,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SwipeAction", rename_all = "kebab-case")]
enum StoredSwipeAction {
    ReadStatus,
    Archive,
    Star,
    Trash,
    Disabled,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SyncInterval", rename_all = "kebab-case")]
enum StoredSyncInterval {
    ThirtySeconds,
    OneMinute,
    TwoMinutes,
    FiveMinutes,
    TenMinutes,
    FifteenMinutes,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "UndoSendDelay", rename_all = "kebab-case")]
enum StoredUndoSendDelay {
    FiveSeconds,
    TenSeconds,
    FifteenSeconds,
    TwentySeconds,
    ThirtySeconds,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    dark: bool,
    compact: bool,
    previews: bool,
    bottom: bool,
    compose_in_dialog: bool,
    #[serde(with = "StoredUndoSendDelay")]
    undo_send_delay: UndoSendDelay,
    #[serde(deserialize_with = "read_accent")]
    accent: Accent,
    #[serde(with = "StoredSwipeAction")]
    swipe_left: SwipeAction,
    #[serde(with = "StoredSwipeAction")]
    swipe_right: SwipeAction,
    #[serde(with = "StoredSyncInterval")]
    sync_interval: SyncInterval,
    show_dock_badge: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            dark: false,
            compact: false,
            previews: true,
            bottom: false,
            compose_in_dialog: false,
            undo_send_delay: UndoSendDelay::TenSeconds,
            accent: Accent::Black,
            swipe_left: SwipeAction::Archive,
            swipe_right: SwipeAction::ReadStatus,
            sync_interval: SyncInterval::TwoMinutes,
            show_dock_badge: true,
        }
    }
}

pub(crate) fn legacy_notification_sound(path: &Path) -> NotificationSound {
    fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
        .and_then(|settings| {
            NotificationSound::from_key(settings.get("notification_sound")?.as_str()?)
        })
        .unwrap_or(NotificationSound::SystemDefault)
}

pub fn bind(ui: &AppWindow) {
    let Ok(directory) = crate::gmail::app_data() else {
        return;
    };
    bind_file(ui, directory.join("preferences.json"));
}

pub(crate) fn bind_file(ui: &AppWindow, path: std::path::PathBuf) {
    let settings = fs::read(&path)
        .ok()
        .and_then(|data| serde_json::from_slice::<Preferences>(&data).ok())
        .unwrap_or_default();
    ui.set_dark(settings.dark);
    ui.set_compact(settings.compact);
    ui.set_previews(settings.previews);
    ui.set_bottom(settings.bottom);
    ui.set_compose_in_dialog(settings.compose_in_dialog);
    ui.set_undo_send_delay(settings.undo_send_delay);
    ui.set_accent_index(settings.accent as i32);
    ui.set_swipe_left(settings.swipe_left);
    ui.set_swipe_right(settings.swipe_right);
    ui.set_sync_interval(settings.sync_interval);
    ui.set_show_dock_badge(settings.show_dock_badge);

    let saved = std::cell::Cell::new(settings);
    let weak = ui.as_weak();
    ui.on_preferences_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let current = Preferences {
            dark: ui.get_dark(),
            compact: ui.get_compact(),
            previews: ui.get_previews(),
            bottom: ui.get_bottom(),
            compose_in_dialog: ui.get_compose_in_dialog(),
            undo_send_delay: ui.get_undo_send_delay(),
            accent: Accent::at(ui.get_accent_index()),
            swipe_left: ui.get_swipe_left(),
            swipe_right: ui.get_swipe_right(),
            sync_interval: ui.get_sync_interval(),
            show_dock_badge: ui.get_show_dock_badge(),
        };
        if current != saved.get() {
            match save(&path, current) {
                Ok(()) => saved.set(current),
                Err(error) => eprintln!("Could not save GrapeMail preferences: {error}"),
            }
        }
    });
}

fn save(path: &Path, settings: Preferences) -> std::io::Result<()> {
    let directory = path.parent().expect("application support directory");
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(file.as_file_mut(), &settings)?;
    file.as_file_mut().write_all(b"\n")?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_saved_preferences_and_defaults_for_missing_keys() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("preferences.json");
        let partial: Preferences = serde_json::from_str(r#"{"dark":true}"#).unwrap();
        assert!(partial.dark && partial.previews && !partial.compact && !partial.bottom);
        assert!(!partial.compose_in_dialog);
        assert_eq!(partial.undo_send_delay, UndoSendDelay::TenSeconds);
        assert!(partial.accent == Accent::Black);
        assert_eq!(partial.swipe_left, SwipeAction::Archive);
        assert_eq!(partial.swipe_right, SwipeAction::ReadStatus);
        assert_eq!(partial.sync_interval, SyncInterval::TwoMinutes);
        assert!(partial.show_dock_badge);
        let old_default: Preferences = serde_json::from_str(r#"{"accent":0}"#).unwrap();
        let old_blue: Preferences = serde_json::from_str(r#"{"accent":1}"#).unwrap();
        assert!(old_default.accent == Accent::Black && old_blue.accent == Accent::Blue);
        save(&path, partial).unwrap();
        let updated = Preferences {
            compact: true,
            bottom: true,
            compose_in_dialog: true,
            undo_send_delay: UndoSendDelay::FifteenSeconds,
            accent: Accent::Green,
            swipe_left: SwipeAction::Star,
            swipe_right: SwipeAction::Disabled,
            sync_interval: SyncInterval::TenMinutes,
            show_dock_badge: false,
            ..partial
        };
        save(&path, updated).unwrap();
        let restored: Preferences = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(restored == updated);
    }
}
