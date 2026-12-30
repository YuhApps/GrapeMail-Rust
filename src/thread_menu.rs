use crate::{MessageAction, gmail::FolderAction};

#[derive(serde::Serialize)]
pub struct Item {
    #[serde(skip)]
    pub action: Option<MessageAction>,
    title: std::borrow::Cow<'static, str>,
    icon: &'static str,
    destructive: bool,
}

macro_rules! item {
    ($action:ident, $title:literal, $icon:literal $(, $destructive:literal)?) => {
        Item {
            action: Some(MessageAction::$action),
            title: $title.into(),
            icon: include_str!(concat!("../ui/icons/lucide/", $icon, ".svg")),
            destructive: item!(@destructive $($destructive)?),
        }
    };
    (@destructive $value:literal) => { $value };
    (@destructive) => { false };
}

pub fn folder_item(action: FolderAction) -> Item {
    let (title, icon) = match action {
        FolderAction::MarkInboxRead => (
            "Mark All as Read",
            include_str!("../ui/icons/lucide/mail-open.svg"),
        ),
        FolderAction::EmptySpam => ("Empty Spam", include_str!("../ui/icons/lucide/trash.svg")),
        FolderAction::EmptyTrash => ("Empty Trash", include_str!("../ui/icons/lucide/trash.svg")),
    };
    Item {
        action: None,
        title: title.into(),
        icon,
        destructive: action != FolderAction::MarkInboxRead,
    }
}

pub fn items(
    unread: bool,
    starred: bool,
    in_inbox: Option<bool>,
    in_trash: bool,
    snoozed: Option<bool>,
) -> Vec<Item> {
    let mut items = vec![
        if unread {
            item!(Read, "Mark read", "mail-open")
        } else {
            item!(Read, "Mark unread", "mail")
        },
        if starred {
            item!(Star, "Unstar", "star-solid")
        } else {
            item!(Star, "Star", "star")
        },
    ];
    if let Some(in_inbox) = in_inbox {
        items.push(if in_inbox {
            item!(Archive, "Archive", "archive")
        } else {
            item!(Archive, "Move to Inbox", "inbox")
        });
    }
    if let Some(snoozed) = snoozed {
        if snoozed {
            items.push(item!(Snooze, "Reschedule snooze", "clock"));
            items.push(item!(Unsnooze, "Bring back now", "undo-2"));
        } else {
            items.push(item!(Snooze, "Snooze", "clock"));
        }
    }
    items.push(if in_trash {
        item!(Trash, "Restore from Trash", "undo-2")
    } else {
        item!(Trash, "Move to Trash", "trash", true)
    });
    items
}

pub fn snooze_items(rescheduling: bool) -> Vec<Item> {
    let clock = include_str!("../ui/icons/lucide/clock.svg");
    let mut items: Vec<_> = crate::snooze::PRESETS
        .iter()
        .map(|&(_, title)| Item {
            action: None,
            title: title.into(),
            icon: clock,
            destructive: false,
        })
        .collect();
    items.push(Item {
        action: None,
        title: "Custom date and time".into(),
        icon: clock,
        destructive: false,
    });
    if rescheduling {
        items.push(item!(Unsnooze, "Bring back now", "undo-2"));
    }
    items
}

pub fn sender_item(title: String) -> Item {
    Item {
        action: None,
        title: title.into(),
        icon: include_str!("../ui/icons/lucide/ban.svg"),
        destructive: false,
    }
}
