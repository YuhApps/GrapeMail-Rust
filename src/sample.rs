use crate::{MailRow, ThreadMode};

pub const THREADS_PER_ACCOUNT: usize = 12_000;

pub struct Message {
    pub row: MailRow,
    pub folder: i32,
    pub labels: i32,
    pub starred: bool,
    pub spam_restore: i32,
    pub trash_restore: i32,
    pub story: usize,
}

struct Story {
    sender: &'static str,
    subject: &'static str,
    preview: &'static str,
    body: &'static str,
    plain: &'static str,
    email: &'static str,
    cc: &'static str,
}

const STORIES: &[Story] = &[
    Story {
        sender: "Maya Chen",
        email: "maya@example.test",
        cc: "oliver@example.test",
        plain: "Hi George,\n\nI booked a table for noon on Sunday. The café is across from the park, so we can go for a walk afterward if the weather holds.\n\nSee you there!\nMaya",
        subject: "Sunday lunch plans",
        preview: "I booked a table for noon.",
        body: "<p>Hi George,</p><p>I booked a table for noon on Sunday. The café is across from the park, so we can go for a walk afterward if the weather holds.</p><p>See you there!<br>Maya</p>",
    },
    Story {
        sender: "Atlas Books",
        email: "orders@example.test",
        cc: "",
        plain: "Good news, George. Your order has shipped.\n\nThe Quiet City — quantity 1\nA Field Guide to Clouds — quantity 1\n\nExpected delivery is Tuesday.",
        subject: "Your order is on its way",
        preview: "Your two books have shipped.",
        body: "<p>Good news, George. Your order has shipped.</p><table><thead><tr><th>Item</th><th>Quantity</th></tr></thead><tbody><tr><td>The Quiet City</td><td>1</td></tr><tr><td>A Field Guide to Clouds</td><td>1</td></tr></tbody></table><p>Expected delivery is Tuesday.</p>",
    },
    Story {
        sender: "Oliver Tran",
        email: "oliver@example.test",
        cc: "maya@example.test",
        plain: "Here are a few shots from the trip. I especially like the one by the lighthouse.\n\nCan you send me your favorite when you have a minute?\n\nSee you next week,\nOliver",
        subject: "Photos from the coast",
        preview: "Here are a few shots from the trip.",
        body: "<p>Here are a few shots from the trip. I especially like the one by the lighthouse.</p><blockquote>Can you send me your favorite when you have a minute?</blockquote><p>See you next week,<br>Oliver</p>",
    },
    Story {
        sender: "Anika Rao",
        email: "anika@example.test",
        cc: "luca@example.test, dana@example.test",
        plain: "Hi George,\n\nI added the latest notes for Tuesday’s design review. Could you take a look at the account tabs before we meet?\n\n• Tab labels and unread badges\n• Keyboard focus in the reading pane\n• Scrolling while new mail arrives\n\nThanks,\nAnika",
        subject: "Design review on Tuesday",
        preview: "I added the latest notes.",
        body: "<p>Hi George,</p><p>I added the latest notes for Tuesday’s design review. Could you take a look at the account tabs before we meet?</p><ul><li>Tab labels and unread badges</li><li>Keyboard focus in the reading pane</li><li>Scrolling while new mail arrives</li></ul><p>Thanks,<br>Anika</p>",
    },
    Story {
        sender: "Luca Moretti",
        email: "luca@example.test",
        cc: "anika@example.test",
        plain: "The new package is ready for review. Please run the latest build and let me know if you notice any change in scrolling with the reader open.\n\nThanks,\nLuca",
        subject: "Desktop build is ready",
        preview: "The new package is available for review.",
        body: "<p>The new package is ready for review. Please run the latest build and let me know if you notice any change in scrolling with the reader open.</p><p>Thanks,<br>Luca</p>",
    },
    Story {
        sender: "Dana Cho",
        email: "dana@example.test",
        cc: "anika@example.test",
        plain: "Here are the notes from the handoff. I grouped them by topic so they’re easier to review.",
        subject: "Project notes and handoff",
        preview: "Here are the notes for each part of the handoff.",
        body: "<p>Here are the notes from the handoff. I grouped them by topic so they’re easier to review.</p>",
    },
];

pub fn generate(account: usize) -> Vec<Message> {
    let mut messages = (0..THREADS_PER_ACCOUNT)
        .map(|index| {
            let story = account * 3 + index % 3;
            let item = &STORIES[story];
            let time = match index {
                0 => "10:42",
                1 => "9:16",
                2..=16 => "Yesterday",
                _ => "Last week",
            };
            let subject = if index < 3 {
                item.subject.to_owned()
            } else {
                format!("{} · {}", item.subject, index + 1)
            };
            Message {
                row: MailRow {
                    id: index as i32,
                    sender: item.sender.into(),
                    subject: subject.into(),
                    preview: item.preview.into(),
                    time: time.into(),
                    unread: index < [12, 4][account],
                    archived: false,
                    starred: index % 9 == 0,
                },
                folder: 0,
                labels: if index % 3 == 1 { 2 } else { 1 },
                starred: index % 9 == 0,
                spam_restore: 0,
                trash_restore: 0,
                story,
            }
        })
        .collect::<Vec<_>>();
    for folder in [2, 3] {
        let mut row = messages[0].row.clone();
        row.id = messages.len() as i32;
        row.subject = if folder == 2 {
            "Re: Weekend plans"
        } else {
            "Notes for next week"
        }
        .into();
        row.unread = false;
        messages.push(Message {
            row,
            folder,
            labels: 1,
            starred: false,
            spam_restore: 0,
            trash_restore: 0,
            story: account * 3,
        });
    }
    messages
}

pub fn incoming(id: i32, account: usize) -> Message {
    Message {
        row: MailRow {
            id,
            sender: STORIES[account * 3].sender.into(),
            subject: format!("New sample message {}", id - THREADS_PER_ACCOUNT as i32 - 1).into(),
            preview: "This message arrived during the scroll test.".into(),
            time: "Now".into(),
            unread: true,
            archived: false,
            starred: false,
        },
        folder: 0,
        labels: 1,
        starred: false,
        spam_restore: 0,
        trash_restore: 0,
        story: account * 3,
    }
}

const HANDOFF_NOTE: &str = "Review the notes, try the workflow, and record any feedback before the next design review. The team can work through the comments together.";

impl Message {
    pub fn in_folder(&self, folder: i32) -> bool {
        match folder {
            1 => self.starred && !matches!(self.folder, 7 | 8),
            4 | 5 => (self.labels & (1 << (folder - 4))) != 0 && matches!(self.folder, 0 | 6),
            folder => self.folder == folder,
        }
    }

    pub fn recipients(&self, all: bool) -> String {
        let story = &STORIES[self.story];
        if all && !story.cc.is_empty() {
            format!("{}, {}", story.email, story.cc)
        } else {
            story.email.to_owned()
        }
    }

    pub fn forward_body(&self) -> String {
        let story = &STORIES[self.story];
        let mut body = format!(
            "\n\n---------- Forwarded message ----------\nFrom: {} <{}>\nSubject: {}\n\n{}",
            self.row.sender, story.email, self.row.subject, story.plain
        );
        if self.story == 5 {
            for section in 1..=24 {
                use std::fmt::Write;
                let _ = write!(body, "\n\nHandoff item {section}\n{HANDOFF_NOTE}");
            }
        }
        body
    }
}

struct EarlierNote {
    sender: &'static str,
    time: &'static str,
    summary: &'static str,
    body: &'static str,
}

const LUNCH_HISTORY: &[EarlierNote] = &[
    EarlierNote {
        sender: "Maya Chen",
        time: "Thursday · 4:15 PM",
        summary: "Would Sunday work for lunch?",
        body: "<p>Hi George and Oliver,</p><p>Would Sunday work for lunch? I can call the café near the park if noon suits you both.</p><p>Maya</p>",
    },
    EarlierNote {
        sender: "Oliver Tran",
        time: "Friday · 9:04 AM",
        summary: "Noon works for me.",
        body: "<p>Noon works for me. If the weather is nice, we could take the path around the lake after lunch.</p><p>Oliver</p>",
    },
];

const REVIEW_HISTORY: &[EarlierNote] = &[
    EarlierNote {
        sender: "Anika Rao",
        time: "Thursday · 2:40 PM",
        summary: "Can we set aside time for the desktop review?",
        body: "<p>Can we set aside time for the desktop review next Tuesday? I’d like us to try the inbox and reading pane together.</p><p>Anika</p>",
    },
    EarlierNote {
        sender: "Luca Moretti",
        time: "Friday · 11:12 AM",
        summary: "Tuesday works. I’ll bring the latest Mac build.",
        body: "<p>Tuesday works. I’ll bring the latest Mac build so we can test the tab strip and the reading pane side by side.</p><p>Luca</p>",
    },
];

fn message_card(sender: &str, time: &str, preview: &str, body: &str, open: bool) -> String {
    let open = if open { " open" } else { "" };
    let initial = sender.chars().next().unwrap_or('G');
    format!(
        r#"<details{open}><summary><span class="avatar" aria-hidden="true">{initial}</span><span class="identity"><span class="message-heading"><strong>{sender}</strong><small class="timestamp">{time}</small></span><small class="collapsed-preview">{preview}</small></span></summary><div class="message-body">{body}</div></details>"#
    )
}

pub fn html(message: &Message, dark: bool, mode: ThreadMode) -> String {
    let (background, ink, muted, line, accent, preview) = if dark {
        (
            "#242032", "#f1ecfb", "#b7afca", "#463d57", "#c8aaff", "#d0bde9",
        )
    } else {
        (
            "#fff", "#252039", "#625c74", "#e4deec", "#6039aa", "#554774",
        )
    };
    let subject = &message.row.subject;
    let sender = &message.row.sender;
    let time = &message.row.time;
    let story = &STORIES[message.story];
    let body = story.body;
    let email = story.email;
    let copied = if story.cc.is_empty() {
        String::new()
    } else {
        format!(" · Cc {}", story.cc)
    };
    let extra = if message.story == 5 {
        (1..=24)
            .map(|section| format!("<h2>Handoff item {section}</h2><p>{HANDOFF_NOTE}</p>"))
            .collect::<String>()
    } else {
        String::new()
    };

    let history = if message.row.id as usize >= THREADS_PER_ACCOUNT {
        &[][..]
    } else {
        match message.story {
            0 => LUNCH_HISTORY,
            3 => REVIEW_HISTORY,
            _ => &[],
        }
    };
    let mut cards = String::new();
    for earlier in history {
        cards.push_str(&message_card(
            earlier.sender,
            earlier.time,
            earlier.summary,
            earlier.body,
            mode == ThreadMode::All,
        ));
    }
    let latest_body =
        format!(r#"<small class="metadata">{email} · To me{copied}</small>{body}{extra}"#);
    cards.push_str(&message_card(
        sender,
        time,
        &message.row.preview,
        &latest_body,
        mode != ThreadMode::Collapsed,
    ));

    // All body markup comes from constants. There is no remote resource loader.
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src grapemail-font:; base-uri 'none'; form-action 'none'">
<style>
{font_face}
html{{background:{background};color:{ink};font:15px/1.55 "Google Sans Flex",system-ui}}
body{{max-width:70ch;margin:0;padding:24px clamp(18px,4vw,38px) 40px;overflow-wrap:anywhere}}
h1{{font-size:22px;letter-spacing:-.035em;line-height:1.18;margin:0 0 18px}}
h2{{font-size:17px;margin-top:24px}}
details{{border:1px solid {line};border-radius:9px;margin:0 0 9px}}
summary{{display:flex;align-items:center;gap:10px;min-height:34px;padding:11px 13px;cursor:pointer;list-style:none}}
summary::-webkit-details-marker{{display:none}}
summary::after{{content:"";width:6px;height:6px;flex:none;border:solid {muted};border-width:0 1.5px 1.5px 0;transform:rotate(45deg);margin-left:4px}}
details[open] summary::after{{transform:rotate(225deg)}}
summary:focus-visible{{outline:2px solid {accent};outline-offset:-2px;border-radius:9px}}
.identity{{min-width:0;flex:1;display:grid}}
.message-heading{{display:flex;align-items:baseline;justify-content:space-between;gap:12px;min-width:0}}
.message-heading strong,.collapsed-preview,.timestamp{{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}
.collapsed-preview{{padding-top:6px;color:{preview}}}
details[open] .collapsed-preview{{display:none}}
.timestamp{{flex:none;max-width:65%;text-align:right}}
.avatar{{display:grid;place-items:center;flex:none;width:34px;height:34px;border-radius:50%;background:{line};color:{accent};font-weight:700}}
small{{color:{muted}}}
.metadata{{display:block;padding-bottom:13px;margin-bottom:15px;border-bottom:1px solid {line}}}
.message-body{{padding:0 15px 4px}}
p{{margin:0 0 14px}} blockquote{{border-left:3px solid {line};margin:12px 0;padding-left:14px;color:{muted}}}
table{{border-collapse:collapse;width:100%;margin:16px 0}} th,td{{border-bottom:1px solid {line};text-align:left;padding:8px}}
</style></head><body><h1>{subject}</h1>{cards}</body></html>"#,
        font_face = crate::ui_font::FACE
    )
}
