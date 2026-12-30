mod about;
mod attachments;
mod chrome;
mod composer;
mod draft_recovery;
mod email_preview;
mod gmail;
mod mac_menu;
mod mac_wake;
mod mailto;
mod notifications;
mod preferences;
mod reader;
mod sample;
mod snooze;
mod swipe;
mod thread_menu;
mod ui_font;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    error::Error,
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

use slint::{
    ComponentHandle, Model, Timer, VecModel,
    winit_030::{WinitWindowAccessor, winit::platform::macos::WindowAttributesExtMacOS},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use reader::Reader;
use sample::{Message, THREADS_PER_ACCOUNT};

slint::include_modules!();

const SETTINGS: i32 = 2;
const DRAFT: i32 = 3;
fn is_draft_tab(key: i32) -> bool {
    key == DRAFT || key < -1
}
const FIRST_GMAIL_TAB: i32 = 4;
const NO_TAB: i32 = -1;

#[derive(Clone, Copy)]
enum MessageAction {
    Read,
    Archive,
    Star,
    Spam,
    Trash,
    Snooze,
    Unsnooze,
    Labels(i32),
}

enum AccountAction {
    Rename(String),
    NotificationSound(NotificationSound),
    Reconnect,
    Remove,
}

struct Account {
    name: String,
    messages: Vec<Message>,
    unread: i32,
    folder: i32,
    query: String,
    selected: i32,
    offset: f32,
}

type ReaderSelection = (i32, i32, reader::Appearance, ThreadMode, u64, bool, bool);

struct ThreadMenuTarget {
    menu: u64,
    tab: i32,
    row: i32,
    thread: Option<String>,
    items: Vec<thread_menu::Item>,
    anchor: (f32, f32),
}

struct ReaderFocus {
    tab: i32,
    thread: String,
    focus: reader::Focus,
}

#[derive(Default)]
struct GmailPage {
    loaded: bool,
    pending: bool,
    next: Option<String>,
}

#[derive(Clone)]
enum ThreadTarget {
    Sample {
        tab: i32,
        row: i32,
    },
    Gmail {
        tab: i32,
        email: String,
        thread: String,
    },
}

#[derive(PartialEq)]
struct RemoteImageRequest {
    thread: String,
    urls: Vec<String>,
}

struct GmailView {
    snapshot: gmail::Snapshot,
    settings_busy: bool,
    removing: bool,
    settings_error: String,
    status: String,
    syncing: bool,
    thread_writes: HashMap<String, usize>,
    folder_writing: bool,
    folder: String,
    pages: HashMap<String, GmailPage>,
    selected: Option<String>,
    query: String,
    offset: f32,
    revision: u64,
    reader_requested: Option<String>,
    remote_pending: Option<RemoteImageRequest>,
    remote_completed: Option<(RemoteImageRequest, email_preview::ImageData)>,
    profile_photo: slint::Image,
    photo_lookups: HashSet<String>,
    sender_photos: email_preview::ImageData,
}

impl GmailView {
    fn selected_thread_writing(&self) -> bool {
        self.removing
            || self
                .selected
                .as_ref()
                .is_some_and(|thread| self.thread_writes.contains_key(thread))
    }

    fn snoozed_until(&self, id: &str) -> Option<i64> {
        self.snapshot
            .snoozes
            .get(id)
            .filter(|snooze| snooze.resumed_at.is_none())
            .map(|snooze| snooze.until)
    }

    fn can_snooze(&self, thread: &gmail::CachedThread) -> bool {
        !self.removing
            && !matches!(self.folder.as_str(), "SPAM" | "TRASH" | "DRAFT")
            && thread.in_folder("INBOX")
    }

    fn allows_remote_images(&self) -> bool {
        !matches!(self.folder.as_str(), "SPAM" | "TRASH")
    }

    fn remote_result(&self, thread: &str) -> Option<&email_preview::ImageData> {
        self.remote_completed
            .as_ref()
            .filter(|(request, _)| self.allows_remote_images() && request.thread == thread)
            .map(|(_, images)| images)
    }
}

struct ComposerDraft {
    account: i32,
    generation: u64,
    title: slint::SharedString,
    from: slint::SharedString,
    gmail: bool,
    outgoing: gmail::Outgoing,
    saved: bool,
    show_bcc: bool,
    body_valid: bool,
    loading_files: bool,
    file_error: slint::SharedString,
    capturing: bool,
    sending: bool,
    send_error: slint::SharedString,
}

struct PendingSend {
    account: i32,
    draft: draft_recovery::Draft,
    deadline: Instant,
}

struct Mailbox {
    gmail: BTreeMap<i32, GmailView>,
    next_gmail_tab: i32,
    accounts: Vec<Account>,
    account: usize,
    tabs: Vec<i32>,
    rows: Rc<VecModel<MailRow>>,
    draft_account: Option<i32>,
    draft_context: gmail::MailContext,
    draft_generation: u64,
    draft_html: Option<String>,
    draft_plain_mode: bool,
    draft_files: Vec<attachments::FileAttachment>,
    draft_tab: Option<i32>,
    next_draft_tab: i32,
    next_draft_generation: u64,
    drafts: BTreeMap<i32, ComposerDraft>,
    closed_drafts: Vec<i32>,
    pending_sends: BTreeMap<u64, PendingSend>,
    recovery: Option<draft_recovery::Store>,
    recovery_ids: BTreeMap<u64, String>,
    gmail_requests: Option<Sender<gmail::Request>>,
    reader_focus: Option<ReaderFocus>,
    reader_open: u64,
    pending_folder_delete: Option<(i32, String, gmail::FolderAction)>,
}

impl Mailbox {
    fn new(smoke_test: bool) -> Self {
        let sample_count = if smoke_test { 2 } else { 0 };
        let accounts = (0..sample_count)
            .map(|index| Account {
                name: ["George (Personal)", "George (Work)"][index].to_owned(),
                messages: sample::generate(index),
                unread: [12, 4][index],
                folder: 0,
                query: String::new(),
                selected: 0,
                offset: 0.0,
            })
            .collect();
        Self {
            gmail: BTreeMap::new(),
            next_gmail_tab: FIRST_GMAIL_TAB,
            accounts,
            account: 0,
            tabs: (0..sample_count as i32).collect(),
            rows: Rc::new(VecModel::default()),
            draft_account: None,
            draft_context: gmail::MailContext::New,
            draft_generation: 0,
            draft_html: None,
            draft_plain_mode: false,
            draft_files: Vec::new(),
            draft_tab: None,
            next_draft_tab: -2,
            next_draft_generation: 0,
            drafts: BTreeMap::new(),
            closed_drafts: Vec::new(),
            pending_sends: BTreeMap::new(),
            recovery: None,
            recovery_ids: BTreeMap::new(),
            gmail_requests: None,
            reader_focus: None,
            reader_open: 0,
            pending_folder_delete: None,
        }
    }

    fn update_tabs(&self, ui: &AppWindow) {
        let total_unread = self
            .gmail
            .values()
            .map(|view| view.snapshot.inbox_unread_count())
            .fold(0i32, i32::saturating_add);
        if ui.get_dock_unread_count() != total_unread {
            ui.set_dock_unread_count(total_unread);
            notifications::update_dock_badge(ui);
        }
        if let Some(view) = self.gmail_view(ui.get_active_tab()) {
            ui.set_inbox_count(view.snapshot.inbox_unread_count());
        }
        let mut accounts: Vec<_> = self
            .accounts
            .iter()
            .enumerate()
            .map(|(index, account)| WorkspaceTab {
                key: index as i32,
                name: account.name.as_str().into(),
                badge: match account.unread {
                    0 => "".into(),
                    1..=999 => account.unread.to_string().into(),
                    _ => "999+".into(),
                },
                work: index == 1,
                photo: slint::Image::default(),
            })
            .collect();
        accounts.extend(self.gmail.iter().map(|(&key, view)| {
            let snapshot = &view.snapshot;
            let unread = snapshot.inbox_unread_count();
            WorkspaceTab {
                key,
                name: if let Some(nickname) = &snapshot.details.nickname {
                    nickname.as_str().into()
                } else if self.gmail.values().any(|other| {
                    other.snapshot.email != snapshot.email
                        && other
                            .snapshot
                            .details
                            .nickname
                            .as_deref()
                            .unwrap_or(&other.snapshot.name)
                            == snapshot.name
                }) {
                    snapshot.email.as_str().into()
                } else {
                    snapshot.name.as_str().into()
                },
                badge: if unread == 0 {
                    "".into()
                } else {
                    unread.to_string().into()
                },
                work: false,
                photo: view.profile_photo.clone(),
            }
        }));
        let settings_accounts: Vec<_> = self
            .gmail
            .iter()
            .map(|(&key, view)| {
                let snapshot = &view.snapshot;
                SettingsAccountSummary {
                    key,
                    name: snapshot
                        .details
                        .nickname
                        .as_deref()
                        .unwrap_or(&snapshot.name)
                        .into(),
                    email: snapshot.email.as_str().into(),
                    photo: view.profile_photo.clone(),
                }
            })
            .collect();
        let sender_choices = settings_accounts
            .iter()
            .map(|account| {
                if account.name == account.email {
                    account.email.clone()
                } else {
                    format!("{} ({})", account.name, account.email).into()
                }
            })
            .collect::<Vec<slint::SharedString>>();
        if !ui
            .get_draft_sender_choices()
            .iter()
            .eq(sender_choices.iter().cloned())
        {
            ui.set_draft_sender_choices(slint::ModelRc::new(VecModel::from(sender_choices)));
        }
        self.update_draft_sender_index(ui);
        if ui
            .get_settings_accounts()
            .iter()
            .ne(settings_accounts.iter().cloned())
        {
            ui.set_settings_accounts(slint::ModelRc::new(VecModel::from(settings_accounts)));
        }
        ui.set_gmail_count(self.gmail.len() as i32);
        ui.set_can_reopen_draft(!self.closed_drafts.is_empty());
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|&key| match key {
                SETTINGS => Some(WorkspaceTab {
                    key,
                    name: "Settings".into(),
                    badge: "".into(),
                    work: false,
                    photo: slint::Image::default(),
                }),
                key if is_draft_tab(key) => Some(WorkspaceTab {
                    key,
                    name: self
                        .drafts
                        .get(&key)
                        .map_or_else(|| ui.get_draft_title(), |draft| draft.title.clone()),
                    badge: "".into(),
                    work: false,
                    photo: slint::Image::default(),
                }),
                _ => accounts.iter().find(|tab| tab.key == key).cloned(),
            })
            .collect();
        ui.set_accounts(slint::ModelRc::new(VecModel::from(accounts)));
        ui.set_tabs(slint::ModelRc::new(VecModel::from(tabs)));
        self.update_account_details(ui);
    }

    fn rebuild_inbox(&self, ui: &AppWindow) {
        swipe::clear(ui);
        let account = &self.accounts[self.account];
        let query = account.query.to_lowercase();
        let baseline = THREADS_PER_ACCOUNT + 2;
        // Keep simulated live deliveries at the top while existing IDs remain stable.
        let order = account.messages[baseline..]
            .iter()
            .rev()
            .chain(&account.messages[..baseline]);
        let rows: Vec<_> = order
            .filter(|message| {
                message.in_folder(account.folder)
                    && (query.is_empty()
                        || [
                            &message.row.sender,
                            &message.row.subject,
                            &message.row.preview,
                        ]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query)))
            })
            .map(|message| message.row.clone())
            .collect();
        let selected = rows
            .iter()
            .any(|row| row.id == account.selected)
            .then_some(account.selected)
            .unwrap_or(-1);
        self.rows.set_vec(rows);
        ui.set_folder(account.folder);
        ui.set_search(account.query.as_str().into());
        ui.set_inbox_count(account.unread);
        ui.set_selected_id(selected);
        ui.set_list_offset(account.offset);
        self.update_reader_actions(ui);
    }

    fn rebuild_gmail(&mut self, ui: &AppWindow, key: i32) {
        swipe::clear(ui);
        let view = self.gmail.get_mut(&key).expect("known Gmail tab");
        let snapshot = &view.snapshot;
        let query = view.query.to_lowercase();
        let today = chrono::Local::now().date_naive();
        let trash_folder = view.folder == "TRASH";
        let mut threads: Vec<_> = snapshot
            .threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| {
                let active = view.snoozed_until(&thread.id).is_some();
                let visible = match view.folder.as_str() {
                    snooze::FOLDER => active,
                    "INBOX" => !active && thread.in_folder("INBOX"),
                    folder => thread.in_folder(folder),
                };
                visible
                    && (query.is_empty()
                        || [&thread.sender, &thread.subject, &thread.preview]
                            .iter()
                            .any(|text| text.to_lowercase().contains(&query)))
            })
            .collect();
        match view.folder.as_str() {
            snooze::FOLDER => threads.sort_by_key(|(_, thread)| view.snoozed_until(&thread.id)),
            "INBOX" if !snapshot.snoozes.is_empty() => threads.sort_by_key(|(_, thread)| {
                let resumed = snapshot
                    .snoozes
                    .get(&thread.id)
                    .and_then(|snooze| snooze.resumed_at);
                std::cmp::Reverse(resumed.unwrap_or(thread.latest_ms).max(thread.latest_ms))
            }),
            _ => {}
        }
        let rows: Vec<_> = threads
            .into_iter()
            .map(|(id, thread)| MailRow {
                id: id as i32,
                sender: thread.sender.as_str().into(),
                subject: thread.subject.as_str().into(),
                preview: thread.preview.as_str().into(),
                time: if view.folder == snooze::FOLDER {
                    view.snoozed_until(&thread.id)
                        .map(|until| snooze::local_time(until, "%d %b %H:%M"))
                        .unwrap_or_default()
                        .into()
                } else {
                    thread.date_label(today, trash_folder).into()
                },
                unread: thread.unread,
                archived: !thread.in_folder("INBOX"),
                starred: thread.labels.contains("STARRED"),
            })
            .collect();
        let selected = rows
            .iter()
            .find(|row| view.selected.as_ref() == Some(&snapshot.threads[row.id as usize].id))
            .or_else(|| rows.first());
        let selected_id = selected.map_or(-1, |row| row.id);
        view.selected = selected.map(|row| snapshot.threads[row.id as usize].id.clone());
        self.rows.set_vec(rows);
        ui.set_search(view.query.as_str().into());
        ui.set_inbox_count(snapshot.inbox_unread_count());
        ui.set_selected_id(selected_id);
        ui.set_list_offset(view.offset);
        ui.set_folder(match view.folder.as_str() {
            "SENT" => 2,
            "DRAFT" => 3,
            "ARCHIVE" => 6,
            "SPAM" => 7,
            "TRASH" => 8,
            _ => 0,
        });
        self.update_gmail_actions(ui, key, selected_id);
    }

    fn update_gmail_actions(&self, ui: &AppWindow, key: i32, id: i32) {
        let Some(view) = self.gmail_view(key) else {
            return;
        };
        ui.set_gmail_thread_writing(view.selected_thread_writing());
        let actions = view
            .snapshot
            .threads
            .get(id as usize)
            .map(|thread| ReaderActions {
                unread: thread.unread,
                starred: thread.labels.contains("STARRED"),
                can_change_sender_block: !view.removing
                    && view.folder != "TRASH"
                    && thread.block_candidates().any(|(_, sender, spam)| {
                        !sender.eq_ignore_ascii_case(&view.snapshot.email)
                            && if view.folder == "SPAM" {
                                spam && view.snapshot.blocked_senders.contains_key(&sender)
                            } else {
                                !view.snapshot.blocked_senders.contains_key(&sender)
                            }
                    }),
                can_snooze: view.can_snooze(thread),
                snoozed: view.snoozed_until(&thread.id).is_some(),
                folder: if view.folder == "SPAM" || view.folder == "TRASH" || view.folder == "DRAFT"
                {
                    8
                } else if thread.in_folder("INBOX") {
                    0
                } else {
                    6
                },
                labels: i32::from(
                    view.snapshot
                        .labels
                        .iter()
                        .any(|label| label.kind == "user" && thread.labels.contains(&label.id)),
                ),
            })
            .unwrap_or_default();
        ui.set_reader_actions(actions);
    }

    fn send_gmail_request(&self, request: gmail::Request) -> bool {
        self.gmail_requests
            .as_ref()
            .is_some_and(|sender| sender.send(request).is_ok())
    }

    fn prepare_reader(&mut self, ui: &AppWindow) {
        let key = ui.get_active_tab();
        let Some(view) = self.gmail_view_mut(key) else {
            return;
        };
        let thread = view.snapshot.threads.get(ui.get_selected_id() as usize);
        let selected = thread.map(|thread| &thread.id);
        if view.reader_requested.as_ref() != selected {
            view.reader_requested = None;
        }
        let Some(thread) = thread.filter(|thread| thread.needs_reader_data()) else {
            return;
        };
        if view.reader_requested.is_none() {
            let email = view.snapshot.email.clone();
            let thread = thread.id.clone();
            if self.send_gmail_request(gmail::Request::ReadPreview {
                email,
                thread: thread.clone(),
            }) {
                self.gmail_view_mut(key).unwrap().reader_requested = Some(thread);
            }
        }
    }

    fn request_sender_photos(&mut self, ui: &AppWindow) {
        if !ui.get_reader_visible() {
            return;
        }
        let tab = ui.get_active_tab();
        let Some(view) = self.gmail_view(tab) else {
            return;
        };
        if !view.allows_remote_images() {
            return;
        }
        let Some(thread) = view.snapshot.threads.get(ui.get_selected_id() as usize) else {
            return;
        };
        let senders: HashSet<_> = thread
            .sender_addresses(view.folder == "TRASH")
            .filter(|sender| {
                !view.photo_lookups.contains(sender)
                    && !sender.eq_ignore_ascii_case(&view.snapshot.email)
                    && !sender.ends_with("@gmail.com")
            })
            .collect();
        if !senders.is_empty()
            && self.send_gmail_request(gmail::Request::SenderPhotos {
                email: view.snapshot.email.clone(),
                senders: senders.iter().cloned().collect(),
            })
        {
            self.gmail_view_mut(tab)
                .unwrap()
                .photo_lookups
                .extend(senders);
        }
    }

    fn download_attachment(
        &self,
        ui: &AppWindow,
        download: &reader::DownloadAttachment,
    ) -> Option<(String, Option<String>)> {
        if ui.get_active_tab() != download.tab || !ui.get_reader_visible() {
            return None;
        }
        let view = self.gmail_view(download.tab)?;
        if matches!(view.folder.as_str(), "SPAM" | "TRASH") {
            return None;
        }
        let thread = view.snapshot.threads.get(ui.get_selected_id() as usize)?;
        if thread.id != download.thread {
            return None;
        }
        let name = if let Some(part) = &download.attachment {
            Some(thread.attachment_name(&download.message, part)?.to_owned())
        } else {
            if !download.all || !thread.has_downloadable_attachments(&download.message) {
                return None;
            }
            None
        };
        Some((view.snapshot.email.clone(), name))
    }

    fn request_remote_images(&mut self, ui: &AppWindow, retry: bool) {
        if !ui.get_reader_visible() {
            return;
        }
        let key = ui.get_active_tab();
        let Some(view) = self.gmail_view(key) else {
            return;
        };
        if !view.allows_remote_images() || view.remote_pending.is_some() {
            return;
        }
        let Some(thread) = view.snapshot.threads.get(ui.get_selected_id() as usize) else {
            return;
        };
        let request = RemoteImageRequest {
            thread: thread.id.clone(),
            urls: thread.remote_urls(),
        };
        if request.urls.is_empty()
            || view
                .remote_completed
                .as_ref()
                .is_some_and(|(previous, images)| {
                    previous == &request && (!retry || !images.is_empty())
                })
        {
            return;
        }
        if self.send_gmail_request(gmail::Request::LoadRemoteImages {
            email: view.snapshot.email.clone(),
            thread: request.thread.clone(),
            urls: request.urls.clone(),
        }) {
            self.gmail_view_mut(key).unwrap().remote_pending = Some(request);
        }
    }

    fn request_gmail_folder(&mut self, ui: &AppWindow, older: bool) {
        let key = ui.get_active_tab();
        let Some(view) = self.gmail_view(key) else {
            return;
        };
        let folder = view.folder.clone();
        let email = view.snapshot.email.clone();
        if folder == snooze::FOLDER {
            return;
        }
        let page = view.pages.get(&folder);
        if page.is_some_and(|page| page.pending || (page.loaded && !older)) {
            return;
        }
        let next = if older {
            let Some(next) = page.and_then(|page| page.next.clone()) else {
                return;
            };
            Some(next)
        } else {
            None
        };
        if self.send_gmail_request(gmail::Request::Folder {
            email: email.clone(),
            folder: folder.clone(),
            page: next,
        }) {
            self.gmail_view_mut(key)
                .expect("active Gmail tab")
                .pages
                .entry(folder)
                .or_default()
                .pending = true;
            self.update_gmail_sidebar(ui);
        }
    }

    fn modify_gmail(
        &mut self,
        ui: &AppWindow,
        email: String,
        thread: String,
        patch: gmail::ThreadPatch,
    ) -> bool {
        if patch.add_label_ids.is_empty() && patch.remove_label_ids.is_empty() {
            return false;
        }
        self.change_gmail_thread(ui, email, thread, gmail::ThreadChange::Labels(patch))
    }

    fn change_gmail_thread(
        &mut self,
        ui: &AppWindow,
        email: String,
        thread: String,
        change: gmail::ThreadChange,
    ) -> bool {
        let Some(key) = self.gmail_key(&email) else {
            return false;
        };
        if self.gmail_view(key).is_some_and(|view| view.removing) {
            return false;
        }
        // The Gmail worker applies writes in order so each cache snapshot includes earlier writes.
        let sent = self.send_gmail_request(gmail::Request::Modify {
            email: email.clone(),
            thread: thread.clone(),
            change,
        });
        if sent {
            let view = self.gmail_view_mut(key).expect("known Gmail tab");
            *view.thread_writes.entry(thread).or_default() += 1;
        }
        self.set_gmail_status(
            ui,
            &email,
            if sent {
                "Updating Gmail…"
            } else {
                "Gmail sync stopped. Reopen GrapeMail to retry."
            }
            .into(),
            false,
        );
        sent
    }

    fn request_folder_action(&mut self, ui: &AppWindow, tab: i32, action: gmail::FolderAction) {
        if tab != ui.get_active_tab() || self.pending_folder_delete.is_some() {
            return;
        }
        let Some(view) = self
            .gmail_view(tab)
            .filter(|view| !view.folder_writing && !view.removing)
        else {
            return;
        };
        let email = view.snapshot.email.clone();
        let folder = match action {
            gmail::FolderAction::MarkInboxRead => {
                self.change_gmail_folder(ui, tab, &email, action);
                return;
            }
            gmail::FolderAction::EmptySpam => "Spam",
            gmail::FolderAction::EmptyTrash => "Trash",
        };
        ui.set_empty_folder_account(email.as_str().into());
        self.pending_folder_delete = Some((tab, email, action));
        ui.set_empty_folder_name(folder.into());
    }

    fn change_gmail_folder(
        &mut self,
        ui: &AppWindow,
        key: i32,
        email: &str,
        action: gmail::FolderAction,
    ) {
        if !self.gmail_view(key).is_some_and(|view| {
            view.snapshot.email == email && !view.folder_writing && !view.removing
        }) {
            return;
        }
        let sent = self.send_gmail_request(gmail::Request::ChangeFolder {
            email: email.into(),
            action,
        });
        if let Some(view) = self.gmail_view_mut(key) {
            view.folder_writing = sent;
        }
        let status = if sent {
            match action {
                gmail::FolderAction::MarkInboxRead => "Marking Inbox as read…",
                gmail::FolderAction::EmptySpam => "Emptying Spam…",
                gmail::FolderAction::EmptyTrash => "Emptying Trash…",
            }
        } else {
            "Gmail sync stopped. Reopen GrapeMail to retry."
        };
        self.set_gmail_status(ui, email, status.into(), false);
    }

    fn finish_gmail_write(
        &mut self,
        ui: &AppWindow,
        email: &str,
        thread: Option<&str>,
        status: String,
    ) {
        let Some(view) = self
            .gmail_key(email)
            .and_then(|key| self.gmail_view_mut(key))
        else {
            return;
        };
        if let Some(thread) = thread {
            if let Some(pending) = view.thread_writes.get_mut(thread) {
                *pending -= 1;
                if *pending == 0 {
                    view.thread_writes.remove(thread);
                }
            }
        } else {
            view.folder_writing = false;
        }
        self.set_gmail_status(ui, email, status, false);
    }

    fn change_sender_block(&self, tab: i32, thread: &str, message: &str, blocked: bool) {
        let Some(view) = self.gmail_view(tab).filter(|view| !view.removing) else {
            return;
        };
        let Some((sender, spam)) = view
            .snapshot
            .threads
            .iter()
            .find(|item| item.id == thread)
            .and_then(|item| item.sender_for_message(message))
        else {
            return;
        };
        if sender.eq_ignore_ascii_case(&view.snapshot.email)
            || (blocked == view.snapshot.blocked_senders.contains_key(&sender))
            || (!blocked && !(view.folder == "SPAM" && spam))
        {
            return;
        }
        self.send_gmail_request(gmail::Request::SetBlockedSender {
            email: view.snapshot.email.clone(),
            sender,
            blocked,
            restore: (!blocked).then(|| (thread.to_owned(), message.to_owned())),
        });
    }

    fn act_on_reader_message(&mut self, ui: &AppWindow, action: reader::MessageAction) {
        use reader::MessageActionKind;

        if action.tab != ui.get_active_tab() || !ui.get_reader_visible() {
            return;
        }
        let Some(view) = self.gmail_view(action.tab) else {
            return;
        };
        let trash_folder = view.folder == "TRASH";
        let Some(thread) = view
            .snapshot
            .threads
            .get(ui.get_selected_id() as usize)
            .filter(|thread| {
                action.trash_folder == trash_folder
                    && thread.id == action.thread
                    && thread.has_message(&action.message, trash_folder)
            })
        else {
            return;
        };
        if matches!(
            action.action,
            MessageActionKind::BlockSender | MessageActionKind::UnblockSender
        ) {
            self.change_sender_block(
                action.tab,
                &action.thread,
                &action.message,
                matches!(action.action, MessageActionKind::BlockSender),
            );
            return;
        }
        if let Some(mode) = action.action.compose_mode() {
            if !ui.get_draft_preparing() {
                self.request_gmail_draft(ui, action.tab, Some(action.message), mode);
            }
            return;
        }
        if view.thread_writes.contains_key(&thread.id) {
            return;
        }
        let change = match action.action {
            MessageActionKind::Read | MessageActionKind::Unread => gmail::ThreadChange::ReadFrom {
                messages: thread.message_ids_from(&action.message, trash_folder),
                unread: matches!(action.action, MessageActionKind::Unread),
            },
            MessageActionKind::Delete => gmail::ThreadChange::Trash {
                message: Some(action.message),
                restore: trash_folder,
            },
            _ => return,
        };
        self.change_gmail_thread(ui, view.snapshot.email.clone(), action.thread, change);
    }

    fn snooze_menu(&self, tab: i32, row: i32) -> Option<(String, reader::SnoozeMenu)> {
        let view = self.gmail_view(tab)?;
        let thread = view
            .snapshot
            .threads
            .get(row as usize)
            .filter(|thread| view.can_snooze(thread))?;
        let due = view.snoozed_until(&thread.id);
        let custom = due.unwrap_or_else(|| {
            (chrono::Local::now() + chrono::Duration::hours(1)).timestamp_millis()
        });
        Some((
            thread.id.clone(),
            reader::SnoozeMenu {
                date: snooze::local_time(custom, "%Y-%m-%d"),
                time: snooze::local_time(custom, "%H:%M"),
                current: due.map(|until| snooze::local_time(until, "%a, %d %b at %H:%M")),
                custom_index: snooze::PRESETS.len(),
            },
        ))
    }

    fn submit_snooze_menu(
        &mut self,
        ui: &AppWindow,
        tab: i32,
        thread: &str,
        index: usize,
        custom: Option<&str>,
    ) -> Result<(), &'static str> {
        let now = chrono::Local::now();
        let until = match snooze::PRESETS.get(index) {
            Some((choice, _)) => Some(snooze::deadline(*choice, "", now)?),
            None if index == snooze::PRESETS.len() => Some(snooze::deadline(
                SnoozeTime::Custom,
                custom.unwrap_or_default(),
                now,
            )?),
            None if index == snooze::PRESETS.len() + 1 => None,
            _ => return Err("Choose a snooze time."),
        };
        self.change_snooze(ui, tab, thread, until)
            .then_some(())
            .ok_or("Could not update the snooze.")
    }

    fn change_snooze(&mut self, ui: &AppWindow, tab: i32, id: &str, until: Option<i64>) -> bool {
        let Some(view) = self.gmail_view(tab) else {
            return false;
        };
        if view.removing || (until.is_none() && view.snoozed_until(id).is_none()) {
            return false;
        }
        let email = view.snapshot.email.clone();
        let sent = self.send_gmail_request(gmail::Request::SetSnooze {
            email: email.clone(),
            thread: id.to_owned(),
            until,
        });
        if !sent {
            self.set_gmail_status(
                ui,
                &email,
                "Could not update snooze. Reopen GrapeMail to retry.".into(),
                false,
            );
        }
        sent
    }

    fn has_draft(&self, ui: &AppWindow) -> bool {
        self.draft_account.is_some_and(|_| {
            ui.get_draft_saved()
                || ui.get_can_resume_draft()
                || !ui.get_draft_to().is_empty()
                || !ui.get_draft_cc().is_empty()
                || !ui.get_draft_bcc().is_empty()
                || !ui.get_draft_subject().is_empty()
                || !ui.get_draft_body().is_empty()
                || !ui.get_draft_body_valid()
                || ui.get_draft_loading_files()
                || !self.draft_files.is_empty()
        })
    }

    fn request_gmail_draft(
        &mut self,
        ui: &AppWindow,
        tab: i32,
        message: Option<String>,
        mode: ComposeMode,
    ) {
        let Some(view) = self.gmail_view(tab) else {
            return;
        };
        let Some(thread) = view.snapshot.threads.get(ui.get_selected_id() as usize) else {
            return;
        };
        let email = view.snapshot.email.clone();
        let sent = self.send_gmail_request(gmail::Request::PrepareDraft {
            tab,
            email: email.clone(),
            thread: thread.id.clone(),
            message,
            mode,
        });
        ui.set_draft_preparing(sent);
        let status = if sent {
            "Opening the message…"
        } else {
            "Gmail sync stopped. Reopen GrapeMail to retry."
        };
        self.set_gmail_status(ui, &email, status.into(), false);
    }

    fn act_on_gmail(&mut self, ui: &AppWindow, id: i32, action: MessageAction) {
        let Some(view) = self.gmail_view(ui.get_active_tab()) else {
            return;
        };
        let Some(thread) = view.snapshot.threads.get(id as usize) else {
            return;
        };
        if view.thread_writes.contains_key(&thread.id) {
            return;
        }
        if matches!(action, MessageAction::Trash) {
            self.change_gmail_thread(
                ui,
                view.snapshot.email.clone(),
                thread.id.clone(),
                gmail::ThreadChange::Trash {
                    message: None,
                    restore: view.folder == "TRASH",
                },
            );
            return;
        }
        let (label, add) = match action {
            MessageAction::Read => ("UNREAD", !thread.unread),
            MessageAction::Star => ("STARRED", !thread.labels.contains("STARRED")),
            MessageAction::Archive
                if !matches!(view.folder.as_str(), "TRASH" | "SPAM" | "DRAFT") =>
            {
                ("INBOX", !thread.in_folder("INBOX"))
            }
            _ => return,
        };
        let mut patch = gmail::ThreadPatch::default();
        if add {
            patch.add_label_ids.push(label.into());
        } else {
            patch.remove_label_ids.push(label.into());
        }
        self.modify_gmail(ui, view.snapshot.email.clone(), thread.id.clone(), patch);
    }

    fn reset_composer(&mut self, ui: &AppWindow) {
        self.next_draft_generation += 1;
        self.draft_generation = self.next_draft_generation;
        self.draft_html = None;
        self.draft_plain_mode = false;
        self.draft_files.clear();
        ui.set_draft_undo_seconds(0);
        ui.set_draft_on_disk(false);
        ui.set_draft_bcc("".into());
        ui.set_draft_show_bcc(false);
        ui.set_draft_loading_files(false);
        ui.set_draft_file_error("".into());
        ui.set_draft_editor_ready(false);
        ui.set_draft_body_valid(true);
        self.update_draft_files(ui);
    }

    fn save_outgoing(&self, ui: &AppWindow) -> gmail::Outgoing {
        gmail::Outgoing {
            to: ui.get_draft_to().to_string(),
            cc: ui.get_draft_cc().to_string(),
            bcc: ui.get_draft_bcc().to_string(),
            subject: ui.get_draft_subject().to_string(),
            body: ui.get_draft_body().to_string(),
            html: self.draft_html.clone(),
            plain_mode: self.draft_plain_mode,
            files: self.draft_files.clone(),
            context: self.draft_context.clone(),
        }
    }

    fn park_draft(&mut self, ui: &AppWindow) {
        let (Some(tab), Some(account)) = (self.draft_tab.take(), self.draft_account.take()) else {
            return;
        };
        self.drafts.insert(
            tab,
            ComposerDraft {
                account,
                generation: self.draft_generation,
                title: ui.get_draft_title(),
                from: ui.get_compose_from(),
                gmail: ui.get_draft_gmail(),
                outgoing: self.save_outgoing(ui),
                saved: ui.get_draft_saved(),
                show_bcc: ui.get_draft_show_bcc(),
                body_valid: ui.get_draft_body_valid(),
                loading_files: ui.get_draft_loading_files(),
                file_error: ui.get_draft_file_error(),
                capturing: ui.get_draft_capturing(),
                sending: ui.get_draft_sending(),
                send_error: ui.get_draft_send_error(),
            },
        );
    }

    fn new_draft_slot(&mut self, ui: &AppWindow, account: i32) {
        self.park_draft(ui);
        let tab = if self.drafts.contains_key(&DRAFT) {
            let tab = self.next_draft_tab;
            self.next_draft_tab -= 1;
            tab
        } else {
            DRAFT
        };
        self.reset_composer(ui);
        self.draft_tab = Some(tab);
        self.draft_account = Some(account);
        self.draft_context = gmail::MailContext::New;
        ui.set_draft_saved(false);
        ui.set_draft_capturing(false);
        ui.set_draft_sending(false);
        ui.set_draft_send_error("".into());
    }

    fn restore_draft(&mut self, ui: &AppWindow, tab: i32) {
        if self.draft_tab == Some(tab) {
            return;
        }
        let Some(draft) = self.drafts.remove(&tab) else {
            return;
        };
        self.park_draft(ui);
        self.draft_tab = Some(tab);
        self.draft_account = Some(draft.account);
        self.draft_generation = draft.generation;
        ui.set_draft_on_disk(self.recovery_ids.contains_key(&draft.generation));
        ui.set_draft_editor_ready(false);
        ui.set_draft_title(draft.title);
        ui.set_compose_from(draft.from);
        ui.set_draft_gmail(draft.gmail);
        ui.set_draft_to(draft.outgoing.to.into());
        ui.set_draft_cc(draft.outgoing.cc.into());
        ui.set_draft_bcc(draft.outgoing.bcc.into());
        ui.set_draft_subject(draft.outgoing.subject.into());
        ui.set_draft_body(draft.outgoing.body.into());
        ui.set_draft_saved(draft.saved);
        ui.set_draft_show_bcc(draft.show_bcc);
        ui.set_draft_body_valid(draft.body_valid);
        ui.set_draft_loading_files(draft.loading_files);
        ui.set_draft_file_error(draft.file_error);
        ui.set_draft_capturing(draft.capturing);
        ui.set_draft_sending(draft.sending);
        self.update_pending_send_ui(ui, Instant::now());
        ui.set_draft_send_error(draft.send_error);
        self.draft_html = draft.outgoing.html;
        self.draft_plain_mode = draft.outgoing.plain_mode;
        self.draft_files = draft.outgoing.files;
        self.draft_context = draft.outgoing.context;
        ui.set_draft_threaded(matches!(
            self.draft_context,
            gmail::MailContext::Reply { .. }
        ));
        ui.set_draft_attachments(self.draft_context.attachment_count() as i32);
        self.update_draft_files(ui);
        self.update_draft_sender_index(ui);
    }

    fn update_draft_files(&self, ui: &AppWindow) {
        let rows = self
            .draft_files
            .iter()
            .map(|file| {
                let bytes = file.bytes.len();
                let size = if bytes >= 1_000_000 {
                    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
                } else if bytes >= 1_000 {
                    format!("{:.1} KB", bytes as f64 / 1_000.0)
                } else {
                    format!("{bytes} B")
                };
                DraftFile {
                    name: file.name.as_str().into(),
                    size: size.into(),
                }
            })
            .collect::<Vec<_>>();
        ui.set_draft_files(slint::ModelRc::new(VecModel::from(rows)));
    }

    fn open_gmail_draft(
        &mut self,
        ui: &AppWindow,
        tab: i32,
        mode: ComposeMode,
        draft: gmail::Outgoing,
    ) {
        let Some(from) = self
            .gmail_view(tab)
            .filter(|view| !view.removing)
            .map(|view| view.snapshot.email.clone())
        else {
            return;
        };
        self.new_draft_slot(ui, tab);
        ui.set_compose_from(from.into());
        self.update_draft_sender_index(ui);
        ui.set_draft_gmail(true);
        ui.set_draft_title(compose_title(mode).into());
        ui.set_draft_to(draft.to.into());
        ui.set_draft_cc(draft.cc.into());
        ui.set_draft_show_bcc(!draft.bcc.is_empty());
        ui.set_draft_bcc(draft.bcc.into());
        ui.set_draft_subject(draft.subject.into());
        ui.set_draft_body(draft.body.into());
        self.draft_html = draft.html;
        self.draft_plain_mode = draft.plain_mode;
        self.draft_files = draft.files;
        self.update_draft_files(ui);
        ui.set_draft_send_error("".into());
        ui.set_draft_threaded(matches!(draft.context, gmail::MailContext::Reply { .. }));
        ui.set_draft_attachments(draft.context.attachment_count() as i32);
        self.draft_context = draft.context;
        ui.set_picker(false);
        ui.set_composer(true);
    }

    fn update_draft_sender_index(&self, ui: &AppWindow) {
        let index = self
            .gmail
            .keys()
            .position(|key| Some(*key) == self.draft_account);
        ui.set_draft_sender_index(index.map_or(0, |index| index as i32));
    }

    fn new_draft_sender(&self, active: i32) -> Option<i32> {
        let preferred = if is_draft_tab(active) {
            self.draft_account
        } else {
            Some(active)
        };
        preferred
            .filter(|key| self.gmail_view(*key).is_some_and(|view| !view.removing))
            .or_else(|| {
                self.gmail
                    .iter()
                    .find_map(|(&key, view)| (!view.removing).then_some(key))
            })
    }

    fn draft_busy(&self, ui: &AppWindow, tab: i32) -> bool {
        if self.draft_tab == Some(tab) {
            return ui.get_draft_sending() || ui.get_draft_capturing();
        }
        self.drafts
            .get(&tab)
            .is_some_and(|draft| draft.sending || draft.capturing)
    }

    fn draft_loaded(&self, generation: u64) -> bool {
        self.draft_tab.is_some() && self.draft_generation == generation
    }

    fn parked_draft(&mut self, generation: u64) -> Option<&mut ComposerDraft> {
        self.drafts
            .values_mut()
            .find(|draft| draft.generation == generation)
    }

    fn finish_capture(&mut self, ui: &AppWindow, generation: u64, error: Option<&str>) {
        if self.draft_loaded(generation) {
            ui.set_draft_capturing(false);
            if let Some(error) = error {
                ui.set_draft_send_error(error.into());
            }
        } else if let Some(draft) = self.parked_draft(generation) {
            draft.capturing = false;
            if let Some(error) = error {
                draft.send_error = error.into();
            }
        }
    }

    fn submit_draft(&mut self, ui: &AppWindow, generation: u64) {
        let loaded = self.draft_loaded(generation);
        let (account, outgoing, title, show_bcc) = if loaded {
            let Some(account) = self.draft_account else {
                return;
            };
            if ui.get_draft_sending() {
                return;
            }
            (
                account,
                self.save_outgoing(ui),
                ui.get_draft_title(),
                ui.get_draft_show_bcc(),
            )
        } else {
            let Some(draft) = self.parked_draft(generation) else {
                return;
            };
            if draft.sending {
                return;
            }
            (
                draft.account,
                draft.outgoing.clone(),
                draft.title.clone(),
                draft.show_bcc,
            )
        };
        let Some(view) = self.gmail_view(account).filter(|view| !view.removing) else {
            self.set_draft_send_state(ui, generation, false, "Choose a connected Gmail account.");
            return;
        };
        let draft = draft_recovery::Draft {
            email: view.snapshot.email.clone(),
            title: title.to_string(),
            show_bcc,
            outgoing,
        };
        if let Err(error) = self.save_recovery(generation, &draft) {
            eprintln!("Could not save pending GrapeMail draft: {error}");
            self.set_draft_send_state(
                ui,
                generation,
                false,
                "Could not save the draft for Undo Send. Try again.",
            );
            return;
        }
        if loaded {
            ui.set_draft_on_disk(true);
        }
        let now = Instant::now();
        let delay = match ui.get_undo_send_delay() {
            UndoSendDelay::FiveSeconds => 5,
            UndoSendDelay::TenSeconds => 10,
            UndoSendDelay::FifteenSeconds => 15,
            UndoSendDelay::TwentySeconds => 20,
            UndoSendDelay::ThirtySeconds => 30,
        };
        self.pending_sends.insert(
            generation,
            PendingSend {
                account,
                draft,
                deadline: now + Duration::from_secs(delay),
            },
        );
        self.set_draft_send_state(ui, generation, true, "");
        self.update_pending_send_ui(ui, now);
    }

    fn set_draft_send_state(
        &mut self,
        ui: &AppWindow,
        generation: u64,
        sending: bool,
        error: &str,
    ) {
        if self.draft_loaded(generation) {
            ui.set_draft_sending(sending);
            ui.set_draft_send_error(error.into());
        } else if let Some(draft) = self.parked_draft(generation) {
            draft.sending = sending;
            draft.send_error = error.into();
        }
    }

    fn update_pending_send_ui(&self, ui: &AppWindow, now: Instant) {
        ui.set_pending_sends(!self.pending_sends.is_empty());
        let seconds = self
            .pending_sends
            .get(&self.draft_generation)
            .map_or(0, |send| {
                // Round up so Undo stays visible until the send is dispatched.
                let remaining = send.deadline.saturating_duration_since(now);
                (remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)).max(1) as i32
            });
        ui.set_draft_undo_seconds(seconds);
    }

    fn dispatch_pending_sends(&mut self, ui: &AppWindow, now: Instant) {
        let due: Vec<_> = self
            .pending_sends
            .iter()
            .filter_map(|(&generation, send)| (send.deadline <= now).then_some(generation))
            .collect();
        for generation in due {
            let pending = self
                .pending_sends
                .remove(&generation)
                .expect("pending send");
            let error = if !self
                .gmail_view(pending.account)
                .is_some_and(|view| !view.removing)
            {
                "Choose a connected Gmail account."
            } else if let Err(error) = self.remove_recovery(generation) {
                eprintln!("Could not clear pending GrapeMail draft: {error}");
                "Could not clear the draft recovery copy. Try Send again."
            } else if self.send_gmail_request(gmail::Request::Send {
                draft: generation,
                email: pending.draft.email.clone(),
                outgoing: pending.draft.outgoing.clone(),
            }) {
                if self.draft_loaded(generation) {
                    ui.set_draft_on_disk(false);
                }
                continue;
            } else {
                let saved = self.save_recovery(generation, &pending.draft);
                if let Err(error) = &saved {
                    eprintln!("Could not recover a draft when Gmail sync stopped: {error}");
                }
                if self.draft_loaded(generation) {
                    ui.set_draft_on_disk(saved.is_ok());
                }
                "Gmail sync stopped. Reopen GrapeMail to retry."
            };
            self.set_draft_send_state(ui, generation, false, error);
        }
        self.update_pending_send_ui(ui, now);
    }

    fn undo_pending_send(&mut self, ui: &AppWindow) {
        let generation = self.draft_generation;
        if self.pending_sends.remove(&generation).is_some() {
            self.set_draft_send_state(ui, generation, false, "");
            self.update_pending_send_ui(ui, Instant::now());
        }
    }

    fn save_recovery(
        &mut self,
        generation: u64,
        draft: &draft_recovery::Draft,
    ) -> std::io::Result<()> {
        let store = self
            .recovery
            .as_ref()
            .ok_or_else(|| std::io::Error::other("Draft recovery is unavailable"))?;
        let id = match self.recovery_ids.get(&generation) {
            Some(id) => id.clone(),
            None => draft_recovery::Store::new_id()?,
        };
        store.save(&id, draft)?;
        self.recovery_ids.insert(generation, id);
        Ok(())
    }

    fn remove_recovery(&mut self, generation: u64) -> std::io::Result<()> {
        if let Some(id) = self.recovery_ids.get(&generation) {
            let store = self.recovery.as_ref().expect("draft recovery store");
            store.remove(id)?;
            self.recovery_ids.remove(&generation);
        }
        Ok(())
    }

    fn restore_recovery(&mut self, ui: &AppWindow) {
        let Some(store) = &self.recovery else { return };
        let drafts = match store.load() {
            Ok(drafts) => drafts,
            Err(error) => {
                eprintln!("Could not read GrapeMail’s recovered drafts: {error}");
                return;
            }
        };
        let mut restored = false;
        for (id, draft) in drafts {
            if self.recovery_ids.values().any(|existing| *existing == id) {
                continue;
            }
            let Some(account) = self.gmail_key(&draft.email) else {
                continue;
            };
            // Keep the primary draft slot available for the next new composer.
            let tab = self.next_draft_tab;
            self.next_draft_tab -= 1;
            self.next_draft_generation += 1;
            let generation = self.next_draft_generation;
            self.recovery_ids.insert(generation, id);
            self.drafts.insert(
                tab,
                ComposerDraft {
                    account,
                    generation,
                    title: draft.title.into(),
                    from: draft.email.into(),
                    gmail: true,
                    outgoing: draft.outgoing,
                    saved: true,
                    show_bcc: draft.show_bcc,
                    body_valid: true,
                    loading_files: false,
                    file_error: "".into(),
                    capturing: false,
                    sending: false,
                    send_error: "".into(),
                },
            );
            self.tabs.push(tab);
            restored = true;
        }
        if restored {
            self.update_tabs(ui);
        }
    }

    fn open_new_draft_tab(&mut self, ui: &AppWindow, tab: i32, draft: gmail::Outgoing) {
        self.open_gmail_draft(ui, tab, ComposeMode::Fresh, draft);
        ui.set_can_resume_draft(true);
        ui.set_composer(false);
        self.open_tab(ui, self.draft_tab.expect("new draft"));
    }

    fn label_choices(&self, ui: &AppWindow) -> Option<(ThreadTarget, Vec<reader::LabelOption>)> {
        let tab = ui.get_active_tab();
        let row = ui.get_selected_id();
        if let Some(view) = self.gmail_view(tab) {
            let thread = view.snapshot.threads.get(row as usize)?;
            if view.removing || view.thread_writes.contains_key(&thread.id) {
                return None;
            }
            let mut choices: Vec<_> = view
                .snapshot
                .labels
                .iter()
                .filter(|label| label.kind == "user")
                .map(|label| reader::LabelOption {
                    id: label.id.clone(),
                    name: label.name.clone(),
                    checked: thread.labels.contains(&label.id),
                })
                .collect();
            choices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            return Some((
                ThreadTarget::Gmail {
                    tab,
                    email: view.snapshot.email.clone(),
                    thread: thread.id.clone(),
                },
                choices,
            ));
        }
        if !matches!(tab, 0 | 1) || row < 0 {
            return None;
        }
        let value = ui.get_reader_actions().labels;
        let choices = [(1, "Plans"), (2, "Receipts")]
            .into_iter()
            .map(|(bit, name)| reader::LabelOption {
                id: bit.to_string(),
                name: name.into(),
                checked: value & bit != 0,
            })
            .collect();
        Some((ThreadTarget::Sample { tab, row }, choices))
    }

    fn toggle_message_label(
        &mut self,
        ui: &AppWindow,
        target: ThreadTarget,
        id: &str,
        checked: bool,
    ) -> bool {
        match target {
            ThreadTarget::Sample { tab, row }
                if ui.get_active_tab() == tab && ui.get_selected_id() == row =>
            {
                let Ok(bit) = id.parse::<i32>() else {
                    return false;
                };
                let current = ui.get_reader_actions().labels;
                let mask = if checked {
                    current | bit
                } else {
                    current & !bit
                };
                self.act_on_message(ui, row, MessageAction::Labels(mask));
                true
            }
            ThreadTarget::Gmail { tab, email, thread } if ui.get_active_tab() == tab => {
                let Some(view) = self.gmail_view_mut(tab) else {
                    return false;
                };
                if !view
                    .snapshot
                    .threads
                    .get(ui.get_selected_id() as usize)
                    .is_some_and(|selected| selected.id == thread)
                {
                    return false;
                }
                let mut patch = gmail::ThreadPatch::default();
                if checked {
                    patch.add_label_ids.push(id.into());
                } else {
                    patch.remove_label_ids.push(id.into());
                }
                self.modify_gmail(ui, email, thread, patch)
            }
            _ => false,
        }
    }

    fn gmail_view(&self, key: i32) -> Option<&GmailView> {
        self.gmail.get(&key)
    }

    fn gmail_view_mut(&mut self, key: i32) -> Option<&mut GmailView> {
        self.gmail.get_mut(&key)
    }

    fn gmail_key(&self, email: &str) -> Option<i32> {
        self.gmail.iter().find_map(|(&key, view)| {
            view.snapshot
                .email
                .eq_ignore_ascii_case(email)
                .then_some(key)
        })
    }

    fn update_gmail_sidebar(&self, ui: &AppWindow) {
        if let Some(view) = self.gmail_view(ui.get_active_tab()) {
            ui.set_gmail_sync_status(view.status.as_str().into());
            ui.set_gmail_syncing(view.syncing);
            ui.set_gmail_thread_writing(view.selected_thread_writing());
            ui.set_gmail_folder_id(view.folder.as_str().into());
            let page = view.pages.get(&view.folder);
            ui.set_gmail_folder_loading(page.is_some_and(|page| page.pending));
            ui.set_gmail_more(page.is_some_and(|page| page.next.is_some()));
        }
    }

    fn update_gmail_folders(&self, ui: &AppWindow) {
        let Some(view) = self.gmail_view(ui.get_active_tab()) else {
            return;
        };
        let folders: Vec<_> = [
            ("INBOX", "Inbox", 0),
            ("STARRED", "Starred", 1),
            (snooze::FOLDER, "Snoozed", 9),
            ("SENT", "Sent", 2),
            ("DRAFT", "Drafts", 3),
            ("ARCHIVE", "Archive", 4),
            ("SPAM", "Spam", 5),
            ("TRASH", "Trash", 6),
            ("ALL_MAIL", "All Mail", 7),
        ]
        .into_iter()
        .map(|(id, name, icon)| GmailFolder {
            id: id.into(),
            name: name.into(),
            icon,
            custom: false,
            unread: if matches!(id, "SPAM" | "TRASH") {
                view.snapshot
                    .labels
                    .iter()
                    .find(|label| label.id == id)
                    .and_then(|label| label.threads_unread)
                    .unwrap_or_else(|| {
                        view.snapshot
                            .threads
                            .iter()
                            .filter(|thread| thread.unread_in_protected_folder(id))
                            .count() as i32
                    })
            } else {
                0
            },
        })
        .collect();
        let entry = |id: &str, name: &str| GmailFolder {
            id: id.into(),
            name: name.into(),
            unread: 0,
            icon: 8,
            custom: true,
        };
        let categories: Vec<_> = gmail::CATEGORIES
            .into_iter()
            .filter(|(id, _)| {
                view.snapshot
                    .labels
                    .iter()
                    .any(|label| label.id == *id && label.kind == "system")
            })
            .map(|(id, name)| entry(id, name))
            .collect();
        let mut labels: Vec<_> = view
            .snapshot
            .labels
            .iter()
            .filter(|label| label.kind == "user")
            .collect();
        labels.sort_by_key(|label| label.name.to_lowercase());
        let custom: Vec<_> = labels
            .into_iter()
            .map(|label| entry(&label.id, &label.name))
            .collect();
        ui.set_gmail_categories(slint::ModelRc::new(VecModel::from(categories)));
        ui.set_gmail_custom_folders(slint::ModelRc::new(VecModel::from(custom)));
        ui.set_gmail_folders(slint::ModelRc::new(VecModel::from(folders)));
    }

    fn set_gmail_status(&mut self, ui: &AppWindow, email: &str, status: String, syncing: bool) {
        if let Some(view) = self
            .gmail_key(email)
            .and_then(|key| self.gmail_view_mut(key))
        {
            view.status = status;
            view.syncing = syncing;
            self.update_gmail_sidebar(ui);
            self.update_account_details(ui);
        }
    }

    fn update_account_details(&self, ui: &AppWindow) {
        let mut senders: Vec<slint::SharedString> = self
            .gmail_view(ui.get_account_details_key())
            .into_iter()
            .flat_map(|view| view.snapshot.blocked_senders.keys())
            .map(|sender| sender.as_str().into())
            .collect();
        senders.sort();
        if !ui.get_blocked_senders().iter().eq(senders.iter().cloned()) {
            ui.set_blocked_senders(slint::ModelRc::new(VecModel::from(senders)));
        }

        let Some(view) = self.gmail_view(ui.get_account_details_key()) else {
            return;
        };
        let account = &view.snapshot;
        let last_sync = account
            .details
            .last_sync
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|date| {
                date.with_timezone(&chrono::Local)
                    .format("%d %b %Y · %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| "No sync recorded yet".into());
        ui.set_account_details(AccountDetailsView {
            email: account.email.as_str().into(),
            google_name: account.name.as_str().into(),
            last_sync: last_sync.into(),
            status: view.status.as_str().into(),
            error: view.settings_error.as_str().into(),
            syncing: view.syncing,
            busy: view.settings_busy,
            notification_sound: account.details.notification_sound,
        });
    }

    fn select_account_details(&self, ui: &AppWindow, key: i32) {
        let Some(view) = self.gmail_view(key) else {
            return;
        };
        ui.set_account_name_input(
            view.snapshot
                .details
                .nickname
                .as_deref()
                .unwrap_or("")
                .into(),
        );
        ui.set_account_remove_confirming(false);
        ui.set_account_details_key(key);
        self.update_account_details(ui);
    }

    fn refresh_account(&mut self, ui: &AppWindow, key: i32) {
        let Some(view) = self.gmail_view(key) else {
            return;
        };
        if view.syncing || view.settings_busy || ui.get_gmail_busy() {
            return;
        }
        let email = view.snapshot.email.clone();
        let sent = self.send_gmail_request(gmail::Request::Refresh(email.clone()));
        let status = if sent {
            "Syncing Gmail…"
        } else {
            "Gmail sync stopped. Reopen GrapeMail to retry."
        };
        self.set_gmail_status(ui, &email, status.into(), sent);
    }

    fn change_account(&mut self, ui: &AppWindow, action: AccountAction) {
        let key = ui.get_account_details_key();
        let Some(view) = self.gmail_view(key) else {
            return;
        };
        if ui.get_active_tab() != SETTINGS || view.settings_busy || ui.get_gmail_busy() {
            return;
        }
        let email = view.snapshot.email.clone();
        let reconnect = matches!(action, AccountAction::Reconnect);
        let request = match action {
            AccountAction::Rename(nickname) => gmail::Request::Rename { email, nickname },
            AccountAction::NotificationSound(sound) => {
                if view.snapshot.details.notification_sound == sound {
                    return;
                }
                gmail::Request::SetNotificationSound { email, sound }
            }
            AccountAction::Reconnect => gmail::Request::Reconnect(email),
            AccountAction::Remove => {
                if !ui.get_account_remove_confirming() {
                    return;
                }
                if self.draft_account == Some(key)
                    || self.drafts.values().any(|draft| draft.account == key)
                {
                    self.gmail_view_mut(key).unwrap().settings_error =
                        "Send or discard this account’s open draft before removing it.".into();
                    self.update_account_details(ui);
                    return;
                }
                gmail::Request::Remove(email)
            }
        };
        let removing = matches!(&request, gmail::Request::Remove(_));
        let sent = self.send_gmail_request(request);
        let view = self.gmail_view_mut(key).unwrap();
        view.settings_busy = sent;
        view.removing = sent && removing;
        view.settings_error = if sent {
            String::new()
        } else {
            "Gmail sync stopped. Reopen GrapeMail to retry.".into()
        };
        if reconnect && sent {
            view.status = "Waiting for Google sign-in…".into();
            ui.set_gmail_busy(true);
        }
        self.update_account_details(ui);
    }

    fn account_change_finished(&mut self, ui: &AppWindow, email: &str, error: Option<String>) {
        if let Some(key) = self.gmail_key(email) {
            let view = self.gmail_view_mut(key).unwrap();
            view.settings_busy = false;
            view.removing = false;
            view.settings_error = error.unwrap_or_default();
            self.update_account_details(ui);
        }
    }

    fn finish_notification_sound(
        &mut self,
        ui: &AppWindow,
        email: &str,
        result: Result<NotificationSound, String>,
    ) {
        if let Ok(sound) = &result
            && let Some(view) = self
                .gmail_key(email)
                .and_then(|key| self.gmail_view_mut(key))
        {
            let previous = view.snapshot.details.notification_sound;
            view.snapshot.details.notification_sound = *sound;
            if sound.enabled()
                && (!previous.enabled()
                    || (previous == NotificationSound::NoSound
                        && *sound != NotificationSound::NoSound))
            {
                notifications::update_permission(ui, true);
            }
        }
        self.account_change_finished(ui, email, result.err());
    }

    fn remove_gmail(&mut self, ui: &AppWindow, email: &str) {
        let Some(key) = self.gmail_key(email) else {
            return;
        };
        if ui.get_account_details_key() == key {
            ui.set_account_details_key(NO_TAB);
            ui.set_account_remove_confirming(false);
        }
        ui.set_gmail_status("Account removed from GrapeMail.".into());
        let canceled: Vec<_> = self
            .pending_sends
            .iter()
            .filter_map(|(&generation, send)| (send.account == key).then_some(generation))
            .collect();
        for generation in canceled {
            self.pending_sends.remove(&generation);
            self.set_draft_send_state(ui, generation, false, "This Gmail account was removed.");
        }
        self.update_pending_send_ui(ui, Instant::now());
        if self.draft_account == Some(key) {
            self.draft_account = None;
            self.reset_composer(ui);
        }
        self.gmail.remove(&key);
        self.close_tab(ui, key);
        self.update_tabs(ui);
    }

    fn install_gmail(&mut self, ui: &AppWindow, snapshot: gmail::Snapshot) -> i32 {
        if let Some(key) = self.gmail_key(&snapshot.email) {
            let view = self.gmail_view_mut(key).expect("known Gmail tab");
            if view.snapshot != snapshot {
                let labels_changed = view.snapshot.labels != snapshot.labels;
                let label_definitions_changed = labels_changed
                    && !view
                        .snapshot
                        .labels
                        .iter()
                        .map(|label| (&label.id, &label.name, &label.kind))
                        .eq(snapshot
                            .labels
                            .iter()
                            .map(|label| (&label.id, &label.name, &label.kind)));
                let content_changed = view.snapshot.threads != snapshot.threads
                    || view.snapshot.blocked_senders != snapshot.blocked_senders
                    || view.snapshot.snoozes != snapshot.snoozes
                    || label_definitions_changed;
                view.revision += u64::from(content_changed);
                view.snapshot = snapshot;
                if ui.get_active_tab() == key {
                    if content_changed {
                        view.offset = ui.get_list_offset();
                        self.rebuild_gmail(ui, key);
                    }
                    if content_changed || labels_changed {
                        self.update_gmail_folders(ui);
                    }
                }
                self.update_tabs(ui);
            }
            key
        } else {
            let key = self.next_gmail_tab;
            self.next_gmail_tab += 1;
            self.gmail.insert(
                key,
                GmailView {
                    snapshot,
                    settings_busy: false,
                    removing: false,
                    settings_error: String::new(),
                    status: "Cached inbox available.".into(),
                    syncing: false,
                    thread_writes: HashMap::new(),
                    folder_writing: false,
                    folder: "INBOX".into(),
                    pages: HashMap::new(),
                    selected: None,
                    query: String::new(),
                    offset: 0.0,
                    revision: 1,
                    reader_requested: None,
                    remote_pending: None,
                    remote_completed: None,
                    profile_photo: slint::Image::default(),
                    photo_lookups: HashSet::new(),
                    sender_photos: HashMap::new(),
                },
            );
            self.update_tabs(ui);
            key
        }
    }

    fn add_cached_gmail(&mut self, ui: &AppWindow, snapshot: gmail::Snapshot, photo: Option<&str>) {
        let already_open = self.gmail_key(&snapshot.email).is_some();
        let key = self.install_gmail(ui, snapshot);
        if let Some(data) = photo
            && let Some(image) = decode_profile_photo(data)
            && let Some(view) = self.gmail_view_mut(key)
        {
            view.profile_photo = image;
            view.sender_photos
                .insert(view.snapshot.email.to_ascii_lowercase(), data.to_owned());
            view.revision += u64::from(already_open);
        }
        if ui.get_active_tab() == NO_TAB && self.tabs.is_empty() {
            self.open_tab(ui, key);
        } else if !self.tabs.contains(&key) {
            self.tabs.push(key);
            self.update_tabs(ui);
        }
    }

    fn open_tab(&mut self, ui: &AppWindow, key: i32) {
        let current = ui.get_active_tab();
        if ((0..2).contains(&key) && self.accounts.get(key as usize).is_none())
            || (key >= FIRST_GMAIL_TAB && self.gmail_view(key).is_none())
            || (is_draft_tab(key) && self.draft_tab != Some(key) && !self.drafts.contains_key(&key))
        {
            return;
        }
        if key != current {
            self.pending_folder_delete = None;
            ui.set_empty_folder_name("".into());
            ui.set_blocked_senders_open(false);
            self.reader_focus = None;
        }
        if let Some(view) = self.gmail_view_mut(current) {
            view.offset = ui.get_list_offset();
        }
        if (0..2).contains(&current) {
            self.accounts[self.account].offset = ui.get_list_offset();
        }
        if key != NO_TAB && !self.tabs.contains(&key) {
            self.tabs.push(key);
        }
        if is_draft_tab(key) {
            self.restore_draft(ui, key);
            self.closed_drafts.retain(|closed| *closed != key);
            ui.set_composer(false);
        }
        if (0..2).contains(&key) && (current != key || self.account != key as usize) {
            self.account = key as usize;
            self.rebuild_inbox(ui);
        }
        if key >= FIRST_GMAIL_TAB && current != key {
            self.rebuild_gmail(ui, key);
        }
        if current == SETTINGS && key != SETTINGS {
            ui.set_gmail_credential_editor(false);
            ui.set_gmail_credential_error("".into());
            ui.set_account_details_key(NO_TAB);
            ui.set_account_remove_confirming(false);
        }
        swipe::clear(ui);
        ui.set_active_tab(key);
        if key == SETTINGS {
            mailto::refresh_default(ui);
        }
        self.update_gmail_sidebar(ui);
        if key >= FIRST_GMAIL_TAB {
            self.update_gmail_folders(ui);
            self.request_gmail_folder(ui, false);
        }
        ui.set_picker(false);
        self.update_tabs(ui);
        if let Some(index) = self.tabs.iter().position(|&tab| tab == key) {
            ui.invoke_reveal_tab(index as i32);
        }
    }

    fn open_notification(&mut self, ui: &AppWindow, target: &notifications::Target) -> bool {
        let Some(key) = self.gmail_key(&target.email) else {
            return false;
        };
        let view = self.gmail_view_mut(key).unwrap();
        let Some(thread) = view
            .snapshot
            .threads
            .iter()
            .find(|thread| thread.id == target.thread)
        else {
            return false;
        };
        let visible = thread.has_message(&target.message, false);
        let trash = !visible && thread.has_message(&target.message, true);
        if !visible && !trash {
            return false;
        }
        view.folder = if trash {
            "TRASH"
        } else if view.snoozed_until(&thread.id).is_some() {
            snooze::FOLDER
        } else if thread.in_folder("INBOX") {
            "INBOX"
        } else if thread.in_folder("SPAM") && !thread.in_folder("ALL_MAIL") {
            "SPAM"
        } else {
            "ALL_MAIL"
        }
        .into();
        view.query.clear();
        view.selected = Some(target.thread.clone());
        if ui.get_active_tab() == key {
            self.rebuild_gmail(ui, key);
            self.update_gmail_folders(ui);
            self.update_gmail_sidebar(ui);
        } else {
            self.open_tab(ui, key);
        }
        self.reader_focus = Some(ReaderFocus {
            tab: key,
            thread: target.thread.clone(),
            focus: reader::Focus::Message(target.message.clone()),
        });
        self.reader_open += 1;
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| row.id == ui.get_selected_id())
        {
            ui.invoke_reveal_row(index as i32);
        }
        true
    }

    fn close_tab(&mut self, ui: &AppWindow, key: i32) {
        let Some(index) = self.tabs.iter().position(|&tab| tab == key) else {
            return;
        };
        self.tabs.remove(index);
        if key == ui.get_active_tab() {
            let next = self
                .tabs
                .get(index)
                .or_else(|| self.tabs.last())
                .copied()
                .unwrap_or(NO_TAB);
            self.open_tab(ui, next);
        } else {
            self.update_tabs(ui);
            if let Some(index) = self.tabs.iter().position(|&tab| tab == ui.get_active_tab()) {
                ui.invoke_reveal_tab(index as i32);
            }
        }
    }

    fn update_reader_actions(&self, ui: &AppWindow) {
        self.update_reader_actions_for(ui, ui.get_selected_id());
    }

    fn update_reader_actions_for(&self, ui: &AppWindow, id: i32) {
        let Some(message) = self.accounts[self.account].messages.get(id as usize) else {
            ui.set_reader_actions(ReaderActions::default());
            return;
        };
        ui.set_reader_actions(ReaderActions {
            unread: message.row.unread,
            starred: message.starred,
            folder: message.folder,
            labels: message.labels,
            can_change_sender_block: false,
            can_snooze: false,
            snoozed: false,
        });
    }

    fn act_on_message(&mut self, ui: &AppWindow, id: i32, action: MessageAction) {
        let account = &mut self.accounts[self.account];
        let Some(message) = account.messages.get_mut(id as usize) else {
            return;
        };
        let was_inbox_unread = message.folder == 0 && message.row.unread;
        match action {
            MessageAction::Read => message.row.unread = !message.row.unread,
            MessageAction::Star => {
                message.starred = !message.starred;
                message.row.starred = message.starred;
            }
            MessageAction::Labels(labels) => message.labels = labels & 3,
            MessageAction::Archive if matches!(message.folder, 0 | 6) => {
                message.folder = if message.folder == 0 { 6 } else { 0 };
            }
            MessageAction::Spam if message.folder != 8 => {
                if message.folder == 7 {
                    message.folder = message.spam_restore;
                } else {
                    message.spam_restore = message.folder;
                    message.folder = 7;
                }
            }
            MessageAction::Trash => {
                if message.folder == 8 {
                    message.folder = message.trash_restore;
                } else {
                    message.trash_restore = message.folder;
                    message.folder = 8;
                }
            }
            _ => return,
        }
        message.row.archived = message.folder == 6;
        let is_inbox_unread = message.folder == 0 && message.row.unread;
        account.unread += i32::from(is_inbox_unread) - i32::from(was_inbox_unread);

        // Actions affect the selected visible row. Keep the rest of the model
        // and the scroll position intact when a row changes or leaves the view.
        if let Some(index) = self.rows.iter().position(|row| row.id == id) {
            if message.in_folder(account.folder) {
                self.rows.set_row_data(index, message.row.clone());
            } else {
                self.rows.remove(index);
                if ui.get_selected_id() == id {
                    account.selected = self
                        .rows
                        .row_data(index)
                        .or_else(|| index.checked_sub(1).and_then(|i| self.rows.row_data(i)))
                        .map_or(-1, |row| row.id);
                    ui.set_selected_id(account.selected);
                }
            }
        }
        if was_inbox_unread != is_inbox_unread {
            ui.set_inbox_count(account.unread);
            self.update_tabs(ui);
        }
        swipe::clear(ui);
        self.update_reader_actions(ui);
    }

    fn simulated_delivery(&mut self, ui: &AppWindow) {
        let account = &mut self.accounts[self.account];
        let message = sample::incoming(account.messages.len() as i32, self.account);
        let row = message.row.clone();
        account.messages.push(message);
        account.unread += 1;
        if ui.get_active_tab() >= FIRST_GMAIL_TAB {
            self.update_tabs(ui);
            return;
        }
        ui.set_inbox_count(account.unread);
        if account.folder == 0 && account.query.is_empty() {
            // An insertion changes the model in place. Adjust the scroll anchor
            // only when the user is already below the first row.
            let offset = if ui.get_active_tab() == self.account as i32 {
                ui.get_list_offset()
            } else {
                account.offset
            };
            self.rows.insert(0, row);
            if offset < -1.0 {
                let row_height = match (ui.get_compact(), ui.get_previews()) {
                    (true, true) => 65.0,
                    (true, false) => 52.0,
                    (false, true) => 78.0,
                    (false, false) => 60.0,
                };
                account.offset = offset - row_height;
                ui.set_list_offset(account.offset);
            }
        } else if account.folder == 4 || !account.query.is_empty() {
            self.rebuild_inbox(ui);
        }
        self.update_tabs(ui);
        self.update_reader_actions(ui);
    }
}

fn css_color(color: slint::Color) -> String {
    let slint::RgbaColor {
        red, green, blue, ..
    } = color.to_argb_u8();
    format!("#{red:02x}{green:02x}{blue:02x}")
}

fn decode_profile_photo(data: &str) -> Option<slint::Image> {
    let (mime, encoded) = data.strip_prefix("data:image/")?.split_once(";base64,")?;
    if encoded.len() > 4 * email_preview::MAX_IMAGE_BYTES / 3 + 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    slint::Image::load_from_data(&bytes, Some(mime)).ok()
}

fn main() -> Result<(), Box<dyn Error>> {
    let smoke_test = std::env::args().any(|arg| arg == "--smoke-test");
    let test_notification = std::env::args().any(|arg| arg == "--test-notification");
    let preview_welcome = std::env::args().any(|arg| arg == "--preview-welcome");
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attributes| {
            attributes
                .with_titlebar_transparent(true)
                .with_title_hidden(true)
                .with_fullsize_content_view(true)
        })
        .select()?;
    let ui = AppWindow::new()?;
    if preview_welcome {
        return show_welcome_preview(&ui);
    }
    let _dock_badge_on_quit = notifications::DockBadgeOnQuit::install(smoke_test);
    let (notification_sender, notification_clicks) = mpsc::channel();
    let _notification_delegate = notifications::install(notification_sender);
    let (mailto_sender, mailto_links) = mpsc::channel();
    let _mailto_handler = mailto::install(mailto_sender);
    let state = Rc::new(RefCell::new(Mailbox::new(smoke_test)));
    ui.set_sample_mode(smoke_test);
    if !smoke_test {
        state.borrow_mut().recovery = gmail::app_data().ok().map(draft_recovery::Store::new);
        preferences::bind(&ui);
    }
    ui.set_messages(state.borrow().rows.clone().into());
    state.borrow().update_tabs(&ui);
    if smoke_test {
        state.borrow().rebuild_inbox(&ui);
    } else {
        ui.set_active_tab(NO_TAB);
    }
    ui.show()?;

    // Winit's AppKit view becomes available once the event loop services show().
    let startup_error = Rc::new(RefCell::new(None));
    let error_slot = startup_error.clone();
    let menu = Rc::new(RefCell::new(None));
    let native_menu = menu.clone();
    let weak = ui.as_weak();
    slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        match attach_reader(
            &ui,
            &state,
            smoke_test,
            notification_clicks,
            mailto_links,
            test_notification,
        )
        .await
        {
            Ok(()) => *native_menu.borrow_mut() = mac_menu::install(&ui),
            Err(error) => {
                *error_slot.borrow_mut() = Some(error);
                let _ = slint::quit_event_loop();
            }
        }
    })?;
    slint::run_event_loop_until_quit()?;
    ui.hide()?;
    let result = startup_error.borrow_mut().take();
    result.map_or(Ok(()), Err)
}

fn show_welcome_preview(ui: &AppWindow) -> Result<(), Box<dyn Error>> {
    ui.set_active_tab(NO_TAB);
    ui.set_gmail_starting(false);
    // Keep the preview's empty model from updating the live Dock badge.
    ui.set_dock_unread_count(0);
    let state = Rc::new(RefCell::new(Mailbox::new(false)));
    bind(ui, &state, &Rc::new(|| {}));
    ui.on_dock_badge_visibility_changed(|| {});
    ui.show()?;
    chrome::install(
        ui,
        f64::from(ui.get_title_strip_height()),
        f64::from(ui.get_traffic_light_left()),
        false,
        |_| {},
        |_| {},
    );
    let weak = ui.as_weak();
    slint::spawn_local(async move {
        if let Some(ui) = weak.upgrade()
            && let Ok(window) = ui.window().winit_window().await
        {
            ui.on_drag_title_strip(move || {
                let _ = window.drag_window();
            });
        }
    })?;
    slint::run_event_loop()?;
    Ok(())
}

async fn attach_reader(
    ui: &AppWindow,
    state: &Rc<RefCell<Mailbox>>,
    smoke_test: bool,
    notification_clicks: Receiver<notifications::Target>,
    mailto_links: Receiver<gmail::Outgoing>,
    test_notification: bool,
) -> Result<(), Box<dyn Error>> {
    let window = ui.window().winit_window().await?;
    let drag_window = window.clone();
    ui.on_drag_title_strip(move || {
        let _ = drag_window.drag_window();
    });
    let drop_files = bind_draft_files(ui, state);
    let sync_composer = bind_composer(ui, state, window.clone(), drop_files.clone());
    let label_target = Rc::new(RefCell::new(
        None::<(u64, ThreadTarget, Vec<reader::LabelOption>)>,
    ));
    let thread_target = Rc::new(RefCell::new(None::<ThreadMenuTarget>));
    let snooze_target = Rc::new(RefCell::new(None::<(u64, i32, String)>));
    let snooze_choice = snooze_target.clone();
    let sender_target = Rc::new(RefCell::new(
        None::<(u64, i32, String, Vec<(String, bool)>)>,
    ));
    let sender_choice = sender_target.clone();
    let thread_choice = thread_target.clone();
    let folder_target = Rc::new(RefCell::new(None::<(u64, i32, gmail::FolderAction)>));
    let folder_choice = folder_target.clone();
    let captured = label_target.clone();
    let menu_overlay = Rc::new(RefCell::new(std::rc::Weak::<RefCell<Reader>>::new()));
    let overlay = menu_overlay.clone();
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    let reader = Rc::new(RefCell::new(Reader::new(ui, &window, move |event| {
        let Some(ui) = weak.upgrade() else { return };
        match event {
            reader::Event::Menu(reader::MenuEvent::Ready { menu }) => {
                if let Some(reader) = overlay.borrow().upgrade() {
                    reader.borrow_mut().menu_ready(menu);
                }
            }
            reader::Event::Menu(reader::MenuEvent::Dismiss { menu }) => {
                if let Some(reader) = overlay.borrow().upgrade() {
                    reader.borrow_mut().dismiss_menu(menu);
                }
            }
            reader::Event::Menu(reader::MenuEvent::Resize { menu, height }) => {
                if let Some(reader) = overlay.borrow().upgrade() {
                    reader.borrow().resize_snooze_menu(menu, height);
                }
            }
            reader::Event::Menu(reader::MenuEvent::Toggle(action)) => {
                if !overlay
                    .borrow()
                    .upgrade()
                    .is_some_and(|reader| reader.borrow().menu_visible(action.menu))
                {
                    return;
                }
                if let Some((menu, target, choices)) = &*captured.borrow()
                    && *menu == action.menu
                    && choices.iter().any(|choice| choice.id == action.label)
                    && ui.get_reader_visible()
                {
                    mailbox.borrow_mut().toggle_message_label(
                        &ui,
                        target.clone(),
                        &action.label,
                        action.checked,
                    );
                }
            }
            reader::Event::Menu(reader::MenuEvent::Activate {
                menu,
                index,
                custom,
            }) => {
                let Some(reader) = overlay.borrow().upgrade() else {
                    return;
                };
                if !reader.borrow().menu_visible(menu) {
                    return;
                }
                let sender = sender_choice
                    .borrow_mut()
                    .take()
                    .filter(|(id, _, _, _)| *id == menu);
                if let Some((_, tab, thread, options)) = sender {
                    reader.borrow_mut().close_menu();
                    if ui.get_active_tab() == tab
                        && let Some((message, blocked)) = options.get(index)
                    {
                        mailbox
                            .borrow()
                            .change_sender_block(tab, &thread, message, *blocked);
                    }
                    return;
                }
                let target = snooze_choice
                    .borrow()
                    .as_ref()
                    .filter(|(id, _, _)| *id == menu)
                    .cloned();
                if let Some((_, tab, thread)) = target {
                    if ui.get_active_tab() != tab {
                        reader.borrow_mut().close_menu();
                        return;
                    }
                    let result = mailbox.borrow_mut().submit_snooze_menu(
                        &ui,
                        tab,
                        &thread,
                        index,
                        custom.as_deref(),
                    );
                    match result {
                        Ok(()) => reader.borrow_mut().close_menu(),
                        Err(error) if index == snooze::PRESETS.len() => {
                            reader.borrow().show_snooze_error(menu, error)
                        }
                        Err(_) => reader.borrow_mut().close_menu(),
                    }
                    return;
                }
                reader.borrow_mut().close_menu();
                if let Some((_, tab, action)) = folder_choice
                    .borrow_mut()
                    .take()
                    .filter(|(active, ..)| *active == menu)
                {
                    if index != 0 || tab != ui.get_active_tab() {
                        return;
                    }
                    let (weak, mailbox) = (ui.as_weak(), mailbox.clone());
                    Timer::single_shot(Duration::ZERO, move || {
                        let Some(ui) = weak.upgrade() else { return };
                        mailbox.borrow_mut().request_folder_action(&ui, tab, action);
                    });
                    return;
                }
                let Some(ThreadMenuTarget {
                    tab,
                    row,
                    thread,
                    items,
                    anchor,
                    ..
                }) = thread_choice
                    .borrow_mut()
                    .take()
                    .filter(|target| target.menu == menu)
                else {
                    return;
                };
                if ui.get_active_tab() != tab {
                    return;
                }
                let id = if let Some(thread_id) = thread {
                    let state = mailbox.borrow();
                    let Some(index) = state.gmail_view(tab).and_then(|view| {
                        view.snapshot
                            .threads
                            .iter()
                            .position(|thread| thread.id == thread_id)
                    }) else {
                        return;
                    };
                    index as i32
                } else {
                    row
                };
                match items.get(index).and_then(|item| item.action) {
                    Some(MessageAction::Read) => ui.invoke_toggle_read(id),
                    Some(MessageAction::Star) => ui.invoke_toggle_star(id),
                    Some(MessageAction::Archive) => ui.invoke_toggle_archive(id),
                    Some(MessageAction::Trash) => ui.invoke_toggle_trash(id),
                    Some(MessageAction::Snooze) => ui.invoke_open_snooze(id, anchor.0, anchor.1),
                    Some(MessageAction::Unsnooze) => ui.invoke_wake_snooze(id),
                    _ => {}
                }
            }
            reader::Event::Download(download) => {
                let weak = ui.as_weak();
                let mailbox = mailbox.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let Some((email, name)) = mailbox.borrow().download_attachment(&ui, &download)
                    else {
                        return;
                    };
                    let destination = match &name {
                        Some(name) => attachments::save_destination(name),
                        None => attachments::save_folder(),
                    };
                    let Some(destination) = destination else {
                        return;
                    };
                    let mut state = mailbox.borrow_mut();
                    let sent = state.send_gmail_request(gmail::Request::DownloadAttachment {
                        email: email.clone(),
                        message: download.message,
                        part: download.attachment,
                        destination,
                    });
                    let status = if sent {
                        if name.is_some() {
                            "Downloading attachment…"
                        } else {
                            "Downloading attachments…"
                        }
                    } else {
                        "Gmail sync stopped. Reopen GrapeMail to retry."
                    };
                    state.set_gmail_status(&ui, &email, status.into(), false);
                });
            }
            reader::Event::Message(action) => {
                mailbox.borrow_mut().act_on_reader_message(&ui, action);
            }
        }
    })?));
    *menu_overlay.borrow_mut() = Rc::downgrade(&reader);
    let label_anchor = Rc::new(Cell::new(None::<[f32; 4]>));
    let dismiss_anchor = label_anchor.clone();
    let dismiss_reader = Rc::downgrade(&reader);
    chrome::install(
        ui,
        f64::from(ui.get_title_strip_height()),
        f64::from(ui.get_traffic_light_left()),
        !smoke_test,
        move |pointer| {
            let on_trigger = pointer.zip(dismiss_anchor.get()).is_some_and(
                |((px, py), [x, y, width, height])| {
                    px >= x && px < x + width && py >= y && py < y + height
                },
            );
            if !on_trigger && let Some(reader) = dismiss_reader.upgrade() {
                reader.borrow_mut().close_menu();
            }
        },
        move |paths| drop_files(paths),
    );
    let weak = ui.as_weak();
    let mailbox = state.clone();
    let label_reader = reader.clone();
    let menu_id = Rc::new(Cell::new(0_u64));
    let label_menu_id = menu_id.clone();
    ui.on_show_labels(move |x, y, width, height| {
        let Some(ui) = weak.upgrade() else { return };
        let mut reader = label_reader.borrow_mut();
        if !reader.visible() || !ui.get_reader_visible() {
            return;
        }
        if let Some((target, choices)) = mailbox.borrow().label_choices(&ui) {
            let menu = label_menu_id.get() + 1;
            label_menu_id.set(menu);
            match reader.show_labels(&ui, menu, x + width, y + height, &choices) {
                Ok(true) => {
                    label_anchor.set(Some([x, y, width, height]));
                    *label_target.borrow_mut() = Some((menu, target, choices));
                }
                Ok(false) => *label_target.borrow_mut() = None,
                Err(error) => eprintln!("Could not open labels: {error}"),
            }
        }
    });
    let loaded = Rc::new(Cell::new(None));
    let queued = Rc::new(Cell::new(false));
    let opened = Rc::new(Cell::new(0));

    let sync_reader = {
        let state = state.clone();
        let reader = reader.clone();
        let loaded = loaded.clone();
        let queued = queued.clone();
        let weak_ui = ui.as_weak();
        Rc::new(move || {
            if queued.replace(true) {
                return;
            }
            let sync_composer = sync_composer.clone();
            let (state, reader, loaded, queued, opened, weak_ui) = (
                state.clone(),
                reader.clone(),
                loaded.clone(),
                queued.clone(),
                opened.clone(),
                weak_ui.clone(),
            );
            Timer::single_shot(Duration::ZERO, move || {
                queued.set(false);
                let Some(ui) = weak_ui.upgrade() else { return };
                {
                    let mut state = state.borrow_mut();
                    state.prepare_reader(&ui);
                    state.request_remote_images(&ui, false);
                    state.request_sender_photos(&ui);
                }
                let state = state.borrow();
                let mut reader = reader.borrow_mut();
                let gmail = state.gmail_view(ui.get_active_tab());
                let thread =
                    gmail.and_then(|view| view.snapshot.threads.get(ui.get_selected_id() as usize));
                let remote = gmail
                    .zip(thread)
                    .and_then(|(view, thread)| view.remote_result(&thread.id));
                ui.set_gmail_remote_failed(remote.is_some_and(|images| images.is_empty()));
                ui.set_gmail_remote_loading(
                    gmail.is_some_and(|view| view.remote_pending.is_some()),
                );
                let selection = (
                    ui.get_active_tab(),
                    ui.get_selected_id(),
                    reader::Appearance::from_ui(&ui),
                    ui.get_thread_mode(),
                    gmail.map_or(0, |view| view.revision),
                    gmail.is_some_and(GmailView::allows_remote_images),
                    gmail.is_some_and(|view| view.folder == "TRASH"),
                );
                let reopen = opened.get() != state.reader_open;
                if ui.get_reader_visible() && (reopen || loaded.get() != Some(selection)) {
                    let (tab, id, appearance, mode, _, _, _) = selection;
                    let html = if let Some(view) = gmail {
                        thread.map(|thread| {
                            thread.html(
                                appearance,
                                mode,
                                remote,
                                tab,
                                &view.folder,
                                Some(gmail::SenderAvatars {
                                    account: &view.snapshot.email,
                                    images: &view.sender_photos,
                                    blocked: Some(&view.snapshot.blocked_senders),
                                }),
                                state
                                    .reader_focus
                                    .as_ref()
                                    .filter(|target| {
                                        target.tab == tab && target.thread == thread.id
                                    })
                                    .map(|target| &target.focus),
                            )
                        })
                    } else {
                        state
                            .accounts
                            .get(state.account)
                            .and_then(|account| account.messages.get(id as usize))
                            .map(|message| sample::html(message, appearance.dark, mode))
                    };
                    if let Some(html) = html {
                        if let Err(error) = reader.load(html, reopen) {
                            eprintln!("Could not load message: {error}");
                        } else {
                            loaded.set(Some(selection));
                            opened.set(state.reader_open);
                        }
                    }
                }
                if let Err(error) = reader.sync_geometry(&ui) {
                    eprintln!("Could not update the WKWebView: {error}");
                }
                drop(reader);
                drop(state);
                sync_composer();
            });
        })
    };
    {
        let sync = sync_reader.clone();
        ui.on_geometry_changed(move || sync());
    }
    {
        let state = state.clone();
        ui.on_clear_reader_focus(move || state.borrow_mut().reader_focus = None);
    }

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    let menu_reader = reader.clone();
    let folder_menu_id = menu_id.clone();
    ui.on_show_folder_menu(move |folder, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(action) = gmail::FolderAction::for_folder(folder.as_str()) else {
            return;
        };
        let tab = ui.get_active_tab();
        let Some(enabled) = mailbox
            .borrow()
            .gmail_view(tab)
            .map(|view| !view.folder_writing && !view.removing)
        else {
            return;
        };
        let menu = folder_menu_id.get() + 1;
        folder_menu_id.set(menu);
        let item = thread_menu::folder_item(action);
        match menu_reader.borrow_mut().show_context_menu(
            &ui,
            menu,
            (x, y),
            &[item],
            enabled,
            "Folder actions",
        ) {
            Ok(()) => *folder_target.borrow_mut() = Some((menu, tab, action)),
            Err(error) => eprintln!("Could not open folder actions: {error}"),
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    let menu_reader = reader.clone();
    let thread_menu_id = menu_id.clone();
    ui.on_show_thread_menu(move |id, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let tab = ui.get_active_tab();
        let (thread_id, items, enabled) = {
            let state = mailbox.borrow();
            if let Some(view) = state.gmail_view(tab) {
                let Some(thread) = view.snapshot.threads.get(id as usize) else {
                    return;
                };
                let archive = (!matches!(view.folder.as_str(), "TRASH" | "SPAM" | "DRAFT"))
                    .then(|| thread.in_folder("INBOX"));
                (
                    Some(thread.id.clone()),
                    thread_menu::items(
                        thread.unread,
                        thread.labels.contains("STARRED"),
                        archive,
                        view.folder == "TRASH",
                        view.can_snooze(thread)
                            .then(|| view.snoozed_until(&thread.id).is_some()),
                    ),
                    !view.removing && !view.thread_writes.contains_key(&thread.id),
                )
            } else {
                let Some(message) = state
                    .accounts
                    .get(tab as usize)
                    .and_then(|account| account.messages.get(id as usize))
                else {
                    return;
                };
                let archive = matches!(message.folder, 0 | 6).then_some(message.folder == 0);
                (
                    None,
                    thread_menu::items(
                        message.row.unread,
                        message.starred,
                        archive,
                        message.folder == 8,
                        None,
                    ),
                    true,
                )
            }
        };
        let menu = thread_menu_id.get() + 1;
        thread_menu_id.set(menu);
        match menu_reader.borrow_mut().show_context_menu(
            &ui,
            menu,
            (x, y),
            &items,
            enabled,
            "Thread actions",
        ) {
            Ok(()) => {
                *thread_target.borrow_mut() = Some(ThreadMenuTarget {
                    menu,
                    tab,
                    row: id,
                    thread: thread_id,
                    items,
                    anchor: (x, y),
                })
            }
            Err(error) => eprintln!("Could not open thread actions: {error}"),
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    let snooze_reader = reader.clone();
    let snooze_menu_id = menu_id.clone();
    ui.on_open_snooze(move |row, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let tab = ui.get_active_tab();
        let Some((thread, choices)) = mailbox.borrow().snooze_menu(tab, row) else {
            return;
        };
        let menu = snooze_menu_id.get() + 1;
        snooze_menu_id.set(menu);
        match snooze_reader
            .borrow_mut()
            .show_snooze_menu(&ui, menu, (x, y), &choices)
        {
            Ok(()) => *snooze_target.borrow_mut() = Some((menu, tab, thread)),
            Err(error) => eprintln!("Could not open the Snooze menu: {error}"),
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    let sender_reader = reader.clone();
    let sender_menu_id = menu_id.clone();
    ui.on_show_sender_actions(move |x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let tab = ui.get_active_tab();
        let state = mailbox.borrow();
        let Some(view) = state.gmail_view(tab) else {
            return;
        };
        let Some(thread) = view.snapshot.threads.get(ui.get_selected_id() as usize) else {
            return;
        };
        let in_spam = view.folder == "SPAM";
        let mut seen = HashSet::new();
        let mut options = Vec::new();
        let mut items = Vec::new();
        for (message, sender, spam) in thread.block_candidates() {
            let blocked = view.snapshot.blocked_senders.contains_key(&sender);
            if sender.eq_ignore_ascii_case(&view.snapshot.email)
                || (in_spam && !(blocked && spam))
                || (!in_spam && blocked)
                || !seen.insert(sender.clone())
            {
                continue;
            }
            let title = if blocked {
                format!("Unblock and move to Inbox: {sender}")
            } else {
                format!("Block {sender}")
            };
            items.push(thread_menu::sender_item(title));
            options.push((message.to_owned(), !blocked));
        }
        if items.is_empty() {
            return;
        }
        let menu = sender_menu_id.get() + 1;
        sender_menu_id.set(menu);
        if sender_reader
            .borrow_mut()
            .show_context_menu(&ui, menu, (x, y), &items, true, "Sender actions")
            .is_ok()
        {
            *sender_target.borrow_mut() = Some((menu, tab, thread.id.clone(), options));
        }
    });

    bind(ui, state, &sync_reader);
    sync_reader();
    if smoke_test {
        schedule_smoke_test(ui, state, &reader, &loaded, mailto_links);
    } else {
        bind_gmail(
            ui,
            state,
            &sync_reader,
            reader,
            notification_clicks,
            mailto_links,
            test_notification,
        );
    }
    Ok(())
}

fn bind_draft_files(ui: &AppWindow, state: &Rc<RefCell<Mailbox>>) -> Rc<dyn Fn(Vec<PathBuf>)> {
    let (deliver, completed) =
        std::sync::mpsc::channel::<(u64, Result<Vec<attachments::FileAttachment>, String>)>();
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_draft_file_load_finished(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = mailbox.borrow_mut();
        let mut changed = false;
        for (draft, result) in completed.try_iter() {
            if !state.draft_loaded(draft) {
                if let Some(parked) = state.parked_draft(draft) {
                    parked.loading_files = false;
                    match result {
                        Ok(files) => {
                            parked.outgoing.files.extend(files);
                            parked.saved = false;
                        }
                        Err(error) => parked.file_error = error.into(),
                    }
                }
                continue;
            }
            ui.set_draft_loading_files(false);
            match result {
                Ok(files) => {
                    state.draft_files.extend(files);
                    ui.set_draft_saved(false);
                    changed = true;
                }
                Err(error) => ui.set_draft_file_error(error.into()),
            }
        }
        if changed {
            state.update_draft_files(&ui);
        }
    });
    let attach = {
        let (weak, mailbox) = (ui.as_weak(), state.clone());
        Rc::new(move |draft: u64, paths: Vec<PathBuf>| {
            let Some(ui) = weak.upgrade() else { return };
            if paths.is_empty()
                || !ui.get_editor_visible()
                || ui.get_draft_sending()
                || ui.get_draft_capturing()
                || ui.get_draft_loading_files()
            {
                return;
            }
            let state = mailbox.borrow();
            if state.draft_account.is_none() || !state.draft_loaded(draft) {
                return;
            }
            let total = state
                .draft_files
                .iter()
                .map(|file| file.bytes.len() as u64)
                .sum::<u64>();
            let remaining = attachments::MAX_BYTES.saturating_sub(total);
            drop(state);
            ui.set_draft_loading_files(true);
            ui.set_draft_file_error("".into());
            let (deliver, weak) = (deliver.clone(), weak.clone());
            std::thread::spawn(move || {
                let result = attachments::load(&paths, remaining);
                if deliver.send((draft, result)).is_ok() {
                    let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_draft_file_load_finished());
                }
            });
        })
    };
    let (weak, mailbox, add) = (ui.as_weak(), state.clone(), attach.clone());
    ui.on_attach_draft_files(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_draft_sending() || ui.get_draft_capturing() || ui.get_draft_loading_files() {
            return;
        }
        let draft = mailbox.borrow().draft_generation;
        add(draft, attachments::open_files());
    });
    let mailbox = state.clone();
    Rc::new(move |paths| {
        let draft = mailbox.borrow().draft_generation;
        attach(draft, paths);
    })
}

fn bind_composer(
    ui: &AppWindow,
    state: &Rc<RefCell<Mailbox>>,
    window: std::sync::Arc<slint::winit_030::winit::window::Window>,
    drop_files: Rc<dyn Fn(Vec<PathBuf>)>,
) -> Rc<dyn Fn()> {
    let editor = Rc::new(RefCell::new(None::<composer::Composer>));
    let loaded = Rc::new(Cell::new(false));
    let pending_capture = Rc::new(RefCell::new(BTreeMap::new()));
    let capture_id = Cell::new(0_u64);

    let (weak, mailbox, ready, pending) = (
        ui.as_weak(),
        state.clone(),
        loaded.clone(),
        pending_capture.clone(),
    );
    let receive = move |event: composer::Message| {
        let Some(ui) = weak.upgrade() else { return };
        if event.kind == composer::Kind::Ready {
            ready.set(true);
            ui.invoke_geometry_changed();
            return;
        }
        if event.kind == composer::Kind::EditorClick {
            ui.invoke_close_sender_menu();
            return;
        }
        let Some(draft) = event.draft else { return };
        let mut state = mailbox.borrow_mut();
        let loaded = state.draft_loaded(draft);
        if event.kind == composer::Kind::SendShortcut {
            drop(state);
            if loaded {
                ui.invoke_send_gmail_draft();
            }
            return;
        }
        let submit = event.kind == composer::Kind::Send;
        if submit {
            if event.request.is_none() || pending.borrow().get(&draft).copied() != event.request {
                return;
            }
            pending.borrow_mut().remove(&draft);
            state.finish_capture(&ui, draft, None);
        }
        let size_error = "The message body is too long. Shorten it before sending.";
        if loaded {
            if event.oversized || !ui.get_draft_body_valid() {
                ui.set_draft_send_error(if event.oversized { size_error } else { "" }.into());
                ui.set_draft_body_valid(!event.oversized);
            }
            state.draft_plain_mode = event.plain_mode;
            if !event.oversized {
                ui.set_draft_body(event.plain.into());
                state.draft_html = Some(event.html);
                ui.set_draft_saved(false);
            }
        } else if let Some(parked) = state.parked_draft(draft) {
            if event.oversized || !parked.body_valid {
                parked.send_error = if event.oversized { size_error } else { "" }.into();
                parked.body_valid = !event.oversized;
            }
            parked.outgoing.plain_mode = event.plain_mode;
            if !event.oversized {
                parked.outgoing.body = event.plain;
                parked.outgoing.html = Some(event.html);
                parked.saved = false;
            }
        }
        if submit && !event.oversized {
            state.submit_draft(&ui, draft);
        }
    };

    let (weak, mailbox, capture_editor, pending) = (
        ui.as_weak(),
        state.clone(),
        editor.clone(),
        pending_capture.clone(),
    );
    ui.on_send_gmail_draft(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_draft_can_send() {
            return;
        }
        let draft = mailbox.borrow().draft_generation;
        let request = capture_id.get() + 1;
        capture_id.set(request);
        pending.borrow_mut().insert(draft, request);
        ui.set_draft_capturing(true);
        let capture = capture_editor
            .borrow()
            .as_ref()
            .is_some_and(|editor| editor.capture(draft, request).is_ok());
        if !capture {
            pending.borrow_mut().remove(&draft);
            mailbox.borrow_mut().finish_capture(
                &ui,
                draft,
                Some("Could not read the editor. Try Send again."),
            );
            return;
        }
        let (weak, pending, mailbox) = (weak.clone(), pending.clone(), mailbox.clone());
        Timer::single_shot(Duration::from_secs(3), move || {
            if pending.borrow().get(&draft) == Some(&request) {
                pending.borrow_mut().remove(&draft);
                if let Some(ui) = weak.upgrade() {
                    mailbox.borrow_mut().finish_capture(
                        &ui,
                        draft,
                        Some("The editor did not respond. Try Send again."),
                    );
                }
            }
        });
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    let failed = Cell::new(false);
    Rc::new(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut editor = editor.borrow_mut();
        if editor.is_none() && ui.get_editor_visible() && !failed.get() {
            let drop_files = drop_files.clone();
            match composer::Composer::new(&window, receive.clone(), move |paths| drop_files(paths))
            {
                Ok(composer) => *editor = Some(composer),
                Err(_) => {
                    failed.set(true);
                    ui.set_draft_send_error(
                        "Could not open the editor. Reopen GrapeMail and try again.".into(),
                    );
                }
            }
        }
        if let Some(editor) = editor.as_mut() {
            let state = mailbox.borrow();
            match editor.sync(
                &ui,
                loaded.get(),
                state.draft_generation,
                state.draft_html.as_deref(),
                state.draft_plain_mode,
                state.drafts.values().map(|draft| draft.generation),
            ) {
                Ok(ready) => ui.set_draft_editor_ready(ready),
                Err(_) => {
                    ui.set_draft_editor_ready(false);
                    ui.set_draft_send_error("Could not update the editor.".into());
                }
            }
        }
    })
}

fn bind_gmail(
    ui: &AppWindow,
    state: &Rc<RefCell<Mailbox>>,
    sync: &Rc<impl Fn() + 'static>,
    reader: Rc<RefCell<Reader>>,
    notification_clicks: Receiver<notifications::Target>,
    mailto_links: Receiver<gmail::Outgoing>,
    test_notification: bool,
) {
    notifications::refresh_badge_permission(ui);
    let badge_ui = ui.as_weak();
    ui.on_allow_dock_badge(move || {
        if let Some(ui) = badge_ui.upgrade() {
            notifications::request_badge_permission(&ui);
        }
    });
    ui.on_read_credential_clipboard(|| {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
        NSPasteboard::generalPasteboard()
            .stringForType(unsafe { NSPasteboardTypeString })
            .map(|text| text.to_string().into())
            .unwrap_or_default()
    });
    let (requests, events) = gmail::start(ui.get_sync_interval());
    state.borrow_mut().gmail_requests = Some(requests.clone());
    let schedule = requests.clone();
    ui.on_sync_interval_changed(move |interval| {
        let _ = schedule.send(gmail::Request::SetSyncInterval(interval));
    });
    let wake_observer = mac_wake::WakeObserver::new(requests.clone());
    let timer = Rc::new(Timer::default());
    let (weak, mailbox, refresh_reader) = (ui.as_weak(), state.clone(), sync.clone());
    let pending_click = RefCell::new(None);
    let pending_mailto = RefCell::new(VecDeque::new());
    let loading_click = RefCell::new(None);
    let test_pending = Cell::new(test_notification);
    let local_calendar = || {
        let now = chrono::Local::now();
        (now.date_naive(), *now.offset())
    };
    let previous_calendar = Cell::new(local_calendar());
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            let _keep_wake_observer_alive = &wake_observer;
            let Some(ui) = weak.upgrade() else { return };
            let calendar = local_calendar();
            let previous = previous_calendar.replace(calendar);
            if calendar != previous {
                let mut state = mailbox.borrow_mut();
                let tab = ui.get_active_tab();
                if let Some(view) = state.gmail_view_mut(tab) {
                    view.offset = ui.get_list_offset();
                    view.revision += u64::from(calendar.1 != previous.1);
                    state.rebuild_gmail(&ui, tab);
                    if calendar.1 != previous.1 {
                        refresh_reader();
                    }
                }
            }
            for event in events.try_iter() {
                match event {
                    gmail::Event::StartupReady => {
                        ui.set_gmail_starting(false);
                        let mut state = mailbox.borrow_mut();
                        state.restore_recovery(&ui);
                        if state
                            .gmail
                            .values()
                            .any(|view| view.snapshot.details.notification_sound.enabled())
                        {
                            notifications::update_permission(&ui, true);
                        }
                    }
                    gmail::Event::Cached {
                        snapshot,
                        profile_photo,
                    } => {
                        if test_pending.get() && snapshot.details.notification_sound.enabled() {
                            let banner = snapshot
                                .threads
                                .iter()
                                .filter(|thread| thread.in_folder("INBOX"))
                                .find_map(|thread| thread.test_banner(&snapshot.email));
                            if let Some(banner) = banner {
                                test_pending.set(false);
                                notifications::show(
                                    banner,
                                    snapshot.details.notification_sound,
                                    true,
                                );
                            }
                        }
                        let mut state = mailbox.borrow_mut();
                        state.add_cached_gmail(&ui, snapshot, profile_photo.as_deref());
                        refresh_reader();
                    }
                    gmail::Event::ProfilePhoto { email, data } => {
                        let mut state = mailbox.borrow_mut();
                        if let Some(image) = decode_profile_photo(&data)
                            && let Some(view) = state
                                .gmail_key(&email)
                                .and_then(|tab| state.gmail_view_mut(tab))
                        {
                            view.profile_photo = image;
                            view.sender_photos.insert(email.to_ascii_lowercase(), data);
                            view.revision += 1;
                            state.update_tabs(&ui);
                            refresh_reader();
                        }
                    }
                    gmail::Event::CredentialsAvailable => ui.set_gmail_configured(true),
                    gmail::Event::CredentialsSaved => {
                        ui.set_gmail_configured(true);
                        ui.set_gmail_busy(false);
                        ui.set_gmail_credential_error("".into());
                        ui.set_gmail_credential_editor(false);
                        ui.set_gmail_status("Credentials saved in Keychain.".into());
                    }
                    gmail::Event::CredentialsFailed(error) => {
                        ui.set_gmail_busy(false);
                        ui.set_gmail_credential_error(error.into());
                    }
                    gmail::Event::Connected(result) => {
                        ui.set_gmail_busy(false);
                        match result {
                            Ok(snapshot) => {
                                let mut state = mailbox.borrow_mut();
                                let email = snapshot.email.clone();
                                if let Some(view) = state
                                    .gmail_key(&email)
                                    .and_then(|key| state.gmail_view_mut(key))
                                {
                                    view.photo_lookups.clear();
                                }
                                let status =
                                    format!("Synced · {} cached threads", snapshot.threads.len());
                                let key = state.install_gmail(&ui, snapshot);
                                state.restore_recovery(&ui);
                                state.set_gmail_status(&ui, &email, status, false);
                                ui.set_gmail_status(format!("Connected {email}.").into());
                                if ui.get_active_tab() == SETTINGS
                                    && !ui.get_gmail_credential_editor()
                                {
                                    state.open_tab(&ui, key);
                                } else if !state.tabs.contains(&key) {
                                    state.tabs.push(key);
                                    state.update_tabs(&ui);
                                }
                                refresh_reader();
                            }
                            Err(error) => ui.set_gmail_status(error.into()),
                        }
                    }
                    gmail::Event::Renamed { email, result } => {
                        let mut state = mailbox.borrow_mut();
                        match result {
                            Ok(nickname) => {
                                if let Some(key) = state.gmail_key(&email) {
                                    state.gmail_view_mut(key).unwrap().snapshot.details.nickname =
                                        nickname;
                                    if ui.get_account_details_key() == key {
                                        state.select_account_details(&ui, key);
                                    }
                                    state.update_tabs(&ui);
                                }
                                state.account_change_finished(&ui, &email, None);
                            }
                            Err(error) => state.account_change_finished(&ui, &email, Some(error)),
                        }
                    }
                    gmail::Event::NotificationSoundChanged { email, result } => {
                        mailbox
                            .borrow_mut()
                            .finish_notification_sound(&ui, &email, result);
                    }
                    gmail::Event::NewMail(banners) => {
                        let state = mailbox.borrow();
                        for banner in banners {
                            if let Some(view) = state
                                .gmail_key(&banner.target.email)
                                .and_then(|key| state.gmail_view(key))
                            {
                                notifications::show(
                                    banner,
                                    view.snapshot.details.notification_sound,
                                    false,
                                );
                            }
                        }
                    }
                    gmail::Event::NotificationSnapshot { target, result } => {
                        if loading_click.borrow().as_ref() == Some(&target) {
                            loading_click.replace(None);
                            if let Ok(snapshot) = result {
                                mailbox.borrow_mut().install_gmail(&ui, snapshot);
                            }
                            pending_click.replace(Some((target, false)));
                        }
                    }
                    gmail::Event::Reconnected { email, result } => {
                        ui.set_gmail_busy(false);
                        let mut state = mailbox.borrow_mut();
                        match result {
                            Ok(snapshot) => {
                                let status =
                                    format!("Synced · {} cached threads", snapshot.threads.len());
                                let key = state.install_gmail(&ui, snapshot);
                                state.gmail_view_mut(key).unwrap().photo_lookups.clear();
                                state.set_gmail_status(&ui, &email, status, false);
                                state.account_change_finished(&ui, &email, None);
                                refresh_reader();
                            }
                            Err(error) => {
                                state.set_gmail_status(
                                    &ui,
                                    &email,
                                    "Reconnect did not complete.".into(),
                                    false,
                                );
                                state.account_change_finished(&ui, &email, Some(error));
                            }
                        }
                    }
                    gmail::Event::Removed { email, result } => {
                        let mut state = mailbox.borrow_mut();
                        match result {
                            Ok(()) => {
                                state.remove_gmail(&ui, &email);
                                refresh_reader();
                            }
                            Err(error) => state.account_change_finished(&ui, &email, Some(error)),
                        }
                    }
                    gmail::Event::Refreshing(email) => {
                        mailbox.borrow_mut().set_gmail_status(
                            &ui,
                            &email,
                            "Syncing Gmail…".into(),
                            true,
                        );
                    }
                    gmail::Event::Refreshed { email, result } => {
                        let mut state = mailbox.borrow_mut();
                        let status = match result {
                            Ok(snapshot) => {
                                let status =
                                    format!("Synced · {} cached threads", snapshot.threads.len());
                                state.install_gmail(&ui, snapshot);
                                refresh_reader();
                                status
                            }
                            Err(error) => error,
                        };
                        state.set_gmail_status(&ui, &email, status, false);
                    }
                    gmail::Event::FolderLoaded {
                        email,
                        folder,
                        result,
                    } => {
                        let mut state = mailbox.borrow_mut();
                        let Some(key) = state.gmail_key(&email) else {
                            continue;
                        };
                        let view = state.gmail_view_mut(key).expect("known Gmail tab");
                        let page = view.pages.entry(folder).or_default();
                        page.pending = false;
                        match result {
                            Ok((snapshot, next)) => {
                                page.loaded = true;
                                page.next = next;
                                state.install_gmail(&ui, snapshot);
                                state.update_gmail_sidebar(&ui);
                                refresh_reader();
                            }
                            Err(error) => {
                                page.loaded = false;
                                if error == "Gmail API returned HTTP 400." {
                                    page.next = None;
                                }
                                state.set_gmail_status(&ui, &email, error, false);
                            }
                        }
                    }
                    gmail::Event::Modified {
                        email,
                        thread,
                        result,
                    } => {
                        let mut state = mailbox.borrow_mut();
                        let status = match result {
                            Ok(snapshot) => {
                                state.install_gmail(&ui, snapshot);
                                refresh_reader();
                                "Updated in Gmail.".into()
                            }
                            Err(error) => {
                                if state.gmail_view(ui.get_active_tab()).is_some_and(|view| {
                                    view.snapshot.email.eq_ignore_ascii_case(&email)
                                        && view.selected.as_deref() == Some(thread.as_str())
                                }) {
                                    reader.borrow_mut().close_menu();
                                }
                                error
                            }
                        };
                        state.finish_gmail_write(&ui, &email, Some(&thread), status);
                    }
                    gmail::Event::FolderChanged {
                        email,
                        action,
                        status,
                        snapshot,
                    } => {
                        let mut state = mailbox.borrow_mut();
                        if action != gmail::FolderAction::MarkInboxRead
                            && let Some(view) = state
                                .gmail_key(&email)
                                .and_then(|key| state.gmail_view_mut(key))
                        {
                            view.pages.remove(action.folder());
                        }
                        if let Some(snapshot) = snapshot {
                            state.install_gmail(&ui, snapshot);
                        }
                        state.finish_gmail_write(&ui, &email, None, status);
                        refresh_reader();
                    }
                    gmail::Event::BlockedSenderChanged {
                        email,
                        status,
                        snapshot,
                    } => {
                        let mut state = mailbox.borrow_mut();
                        if let Some(snapshot) = snapshot {
                            state.install_gmail(&ui, snapshot);
                            refresh_reader();
                        }
                        state.set_gmail_status(&ui, &email, status, false);
                        if let Some(view) = state
                            .gmail_key(&email)
                            .and_then(|key| state.gmail_view(key))
                        {
                            if ui.get_account_details_key()
                                == state.gmail_key(&email).unwrap_or(NO_TAB)
                            {
                                ui.set_blocked_senders_status(view.status.as_str().into());
                            }
                        }
                    }
                    gmail::Event::SnoozeChanged { email, result } => {
                        let mut state = mailbox.borrow_mut();
                        let status = match result {
                            Ok(snapshot) => {
                                state.install_gmail(&ui, snapshot);
                                refresh_reader();
                                "Snooze updated.".into()
                            }
                            Err(error) => error,
                        };
                        state.set_gmail_status(&ui, &email, status, false);
                    }
                    gmail::Event::SnoozesWoke(snapshot) => {
                        mailbox.borrow_mut().install_gmail(&ui, snapshot);
                        refresh_reader();
                    }
                    gmail::Event::ReaderReady { email, result } => {
                        let mut state = mailbox.borrow_mut();
                        match result {
                            Ok(snapshot) => {
                                state.install_gmail(&ui, snapshot);
                                refresh_reader();
                            }
                            Err(error) => state.set_gmail_status(&ui, &email, error, false),
                        }
                    }
                    gmail::Event::RemoteImagesReady {
                        email,
                        thread,
                        images,
                    } => {
                        let mut state = mailbox.borrow_mut();
                        let Some(view) = state
                            .gmail_key(&email)
                            .and_then(|key| state.gmail_view_mut(key))
                        else {
                            continue;
                        };
                        if view
                            .remote_pending
                            .as_ref()
                            .is_none_or(|request| request.thread != thread)
                        {
                            continue;
                        }
                        let request = view.remote_pending.take().unwrap();
                        view.remote_completed = Some((request, images));
                        view.revision += 1;
                        refresh_reader();
                    }
                    gmail::Event::AttachmentSaved { email, result } => {
                        let status = result.unwrap_or_else(|error| error);
                        mailbox
                            .borrow_mut()
                            .set_gmail_status(&ui, &email, status, false);
                    }
                    gmail::Event::SenderPhotos { email, images } => {
                        if !images.is_empty() {
                            let mut state = mailbox.borrow_mut();
                            if let Some(view) = state
                                .gmail_key(&email)
                                .and_then(|key| state.gmail_view_mut(key))
                            {
                                view.sender_photos.extend(images);
                                view.revision += 1;
                                refresh_reader();
                            }
                        }
                    }
                    gmail::Event::DraftPrepared {
                        tab,
                        email,
                        thread,
                        mode,
                        result,
                    } => {
                        ui.set_draft_preparing(false);
                        let mut state = mailbox.borrow_mut();
                        let still_selected = ui.get_active_tab() == tab
                            && state
                                .gmail_view(tab)
                                .and_then(|view| {
                                    view.snapshot.threads.get(ui.get_selected_id() as usize)
                                })
                                .is_some_and(|selected| selected.id == thread);
                        match result {
                            Ok(draft) if still_selected && !ui.get_composer() => {
                                state.open_gmail_draft(&ui, tab, mode, draft);
                                state.set_gmail_status(
                                    &ui,
                                    &email,
                                    "Ready to compose.".into(),
                                    false,
                                );
                            }
                            Ok(_) => state.set_gmail_status(
                                &ui,
                                &email,
                                "Choose Reply or Forward on the selected message.".into(),
                                false,
                            ),
                            Err(error) => state.set_gmail_status(&ui, &email, error, false),
                        }
                    }
                    gmail::Event::Sent {
                        draft,
                        email,
                        result,
                    } => {
                        let mut state = mailbox.borrow_mut();
                        let loaded = state.draft_loaded(draft);
                        match result {
                            Ok(()) => {
                                if loaded {
                                    ui.set_draft_sending(false);
                                } else {
                                    let tab = state.drafts.iter().find_map(|(key, parked)| {
                                        (parked.generation == draft).then_some(*key)
                                    });
                                    if let Some(tab) = tab {
                                        state.drafts.remove(&tab);
                                        state.close_tab(&ui, tab);
                                    }
                                }
                                state.set_gmail_status(&ui, &email, "Message sent.".into(), false);
                                drop(state);
                                if loaded {
                                    ui.invoke_discard_draft();
                                }
                            }
                            Err(error) if loaded => {
                                ui.set_draft_sending(false);
                                ui.set_draft_send_error(error.into());
                            }
                            Err(error) => {
                                if let Some(parked) = state.parked_draft(draft) {
                                    parked.sending = false;
                                    parked.send_error = error.into();
                                }
                            }
                        }
                    }
                    gmail::Event::Failed(error) => {
                        ui.set_gmail_starting(false);
                        ui.set_gmail_busy(false);
                        ui.set_gmail_status(error.into());
                    }
                }
            }
            {
                let mut pending = pending_mailto.borrow_mut();
                let previous_len = pending.len();
                pending.extend(mailto_links.try_iter());
                if pending.len() != previous_len {
                    mac_menu::show_main_window(&ui);
                    if ui.get_gmail_count() == 0 {
                        ui.set_gmail_status(
                            "Connect a Gmail account to open the email link.".into(),
                        );
                    }
                }
                if !pending.is_empty()
                    && !ui.get_gmail_starting()
                    && !ui.get_draft_preparing()
                    && !ui.get_composer()
                {
                    let mut state = mailbox.borrow_mut();
                    let active = ui.get_active_tab();
                    if let Some(sender) = state.new_draft_sender(active)
                        && let Some(draft) = pending.pop_front()
                    {
                        state.open_new_draft_tab(&ui, sender, draft);
                        refresh_reader();
                    }
                }
                ui.set_draft_mailto_pending(!pending.is_empty());
            }
            if let Some(target) = notification_clicks.try_iter().last() {
                if !ui.window().is_visible() {
                    mac_menu::show_main_window(&ui);
                }
                loading_click.replace(None);
                pending_click.replace(Some((target, true)));
            }
            if !ui.get_composer()
                && let Some((target, try_cache)) = pending_click.take()
            {
                let mut state = mailbox.borrow_mut();
                if state.open_notification(&ui, &target) {
                    refresh_reader();
                } else if try_cache
                    && state
                        .send_gmail_request(gmail::Request::NotificationSnapshot(target.clone()))
                {
                    loading_click.replace(Some(target));
                } else if let Some(key) = state.gmail_key(&target.email) {
                    state.open_tab(&ui, key);
                    state.set_gmail_status(
                        &ui,
                        &target.email,
                        "This message is no longer available.".into(),
                        false,
                    );
                    refresh_reader();
                }
            }
        },
    );

    let weak = ui.as_weak();
    let send = move |request| {
        let _keep_timer_alive = &timer;
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_gmail_busy() {
            let connecting = matches!(request, gmail::Request::Connect);
            match requests.send(request) {
                Ok(()) => {
                    ui.set_gmail_busy(true);
                    if connecting {
                        ui.set_gmail_status("Waiting for Google sign-in…".into());
                    }
                }
                Err(_) => {
                    let message = "Gmail sync could not start. Reopen GrapeMail to retry.";
                    if ui.get_gmail_credential_editor() {
                        ui.set_gmail_credential_error(message.into());
                    } else {
                        ui.set_gmail_status(message.into());
                    }
                }
            }
        }
    };
    let connect = send.clone();
    ui.on_connect_gmail(move || connect(gmail::Request::Connect));
    let weak = ui.as_weak();
    ui.on_save_gmail_credentials(move |client_id, client_secret| {
        if let Some(ui) = weak.upgrade() {
            ui.set_gmail_credential_error("".into());
        }
        send(gmail::Request::SaveCredentials {
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
        });
    });
}

fn bind_gmail_controls(
    ui: &AppWindow,
    state: &Rc<RefCell<Mailbox>>,
    sync: &Rc<impl Fn() + 'static>,
) {
    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_choose_gmail_folder(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        let tab = ui.get_active_tab();
        let mut state = mailbox.borrow_mut();
        state.reader_focus = None;
        let Some(view) = state.gmail_view_mut(tab) else {
            return;
        };
        if view.folder != folder.as_str() {
            view.folder = folder.to_string();
            view.selected = None;
            view.query.clear();
            view.offset = 0.0;
            state.rebuild_gmail(&ui, tab);
            state.update_gmail_sidebar(&ui);
        }
        state.request_gmail_folder(&ui, false);
        update();
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_load_older_gmail(move || {
        if let Some(ui) = weak.upgrade() {
            mailbox.borrow_mut().request_gmail_folder(&ui, true);
        }
    });

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_load_remote_images(move || {
        let Some(ui) = weak.upgrade() else { return };
        mailbox.borrow_mut().request_remote_images(&ui, true);
        update();
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_remove_draft_file(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = mailbox.borrow_mut();
        if !ui.get_draft_sending()
            && !ui.get_draft_capturing()
            && (index as usize) < state.draft_files.len()
        {
            state.draft_files.remove(index as usize);
            ui.set_draft_saved(false);
            ui.set_draft_file_error("".into());
            state.update_draft_files(&ui);
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_submit_gmail_draft(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = mailbox.borrow_mut();
        let generation = state.draft_generation;
        state.submit_draft(&ui, generation);
    });
}

fn bind(ui: &AppWindow, state: &Rc<RefCell<Mailbox>>, sync: &Rc<impl Fn() + 'static>) {
    bind_gmail_controls(ui, state, sync);
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_wake_snooze(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        let tab = ui.get_active_tab();
        let mut state = mailbox.borrow_mut();
        let thread = state
            .gmail_view(tab)
            .and_then(|view| view.snapshot.threads.get(row as usize))
            .map(|thread| thread.id.clone());
        if let Some(thread) = thread {
            state.change_snooze(&ui, tab, &thread, None);
        }
    });
    notifications::bind_sound_preview(ui);
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_delayed_send_tick(move || {
        if let Some(ui) = weak.upgrade() {
            mailbox
                .borrow_mut()
                .dispatch_pending_sends(&ui, Instant::now());
        }
    });
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_undo_send(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_editor_visible() {
            mailbox.borrow_mut().undo_pending_send(&ui);
        }
    });
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_confirm_empty_folder(move |confirmed| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_empty_folder_name("".into());
        let mut state = mailbox.borrow_mut();
        if let Some((tab, email, action)) = state.pending_folder_delete.take()
            && confirmed
            && tab == ui.get_active_tab()
        {
            state.change_gmail_folder(&ui, tab, &email, action);
        }
    });
    let default_mail_ui = ui.as_weak();
    ui.on_make_default_mail_app(move || {
        if let Some(ui) = default_mail_ui.upgrade() {
            mailto::request_default(&ui);
        }
    });
    ui.on_open_gmail_setup_link(|link| {
        let address = match link {
            GmailSetupLink::Project => "https://console.cloud.google.com/projectcreate",
            GmailSetupLink::Library => "https://console.cloud.google.com/apis/library",
            GmailSetupLink::Branding => "https://console.cloud.google.com/auth/branding",
            GmailSetupLink::Audience => "https://console.cloud.google.com/auth/audience",
            GmailSetupLink::Clients => "https://console.cloud.google.com/auth/clients",
            GmailSetupLink::PublishingHelp => "https://support.google.com/cloud/answer/15549945",
        };
        if let Ok(url) = url::Url::parse(address) {
            chrome::open_mail_link(&url);
        }
    });
    let badge_ui = ui.as_weak();
    ui.on_dock_badge_visibility_changed(move || {
        if let Some(ui) = badge_ui.upgrade() {
            notifications::update_dock_badge(&ui);
        }
    });
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_toggle_account_details(move |key| {
        if let Some(ui) = weak.upgrade() {
            if ui.get_account_details_key() == key {
                ui.set_account_details_key(NO_TAB);
                ui.set_account_remove_confirming(false);
                return;
            }
            mailbox.borrow().select_account_details(&ui, key);
            if ui.get_account_details().notification_sound.enabled() {
                notifications::update_permission(&ui, false);
            }
        }
    });
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_refresh_gmail(move || {
        if let Some(ui) = weak.upgrade() {
            mailbox
                .borrow_mut()
                .refresh_account(&ui, ui.get_active_tab());
        }
    });
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_sync_account(move || {
        if let Some(ui) = weak.upgrade() {
            mailbox
                .borrow_mut()
                .refresh_account(&ui, ui.get_account_details_key());
        }
    });
    let change = {
        let (weak, mailbox) = (ui.as_weak(), state.clone());
        move |action| {
            if let Some(ui) = weak.upgrade() {
                mailbox.borrow_mut().change_account(&ui, action);
            }
        }
    };
    let rename = change.clone();
    ui.on_save_account_name(move |name| rename(AccountAction::Rename(name.to_string())));
    let sound = change.clone();
    ui.on_set_account_notification_sound(move |choice| {
        sound(AccountAction::NotificationSound(choice))
    });
    let reconnect = change.clone();
    ui.on_reconnect_account(move || reconnect(AccountAction::Reconnect));
    ui.on_remove_account(move || change(AccountAction::Remove));
    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_unblock_account_sender(move |sender| {
        let Some(ui) = weak.upgrade() else { return };
        let state = mailbox.borrow();
        let Some(view) = state
            .gmail_view(ui.get_account_details_key())
            .filter(|view| !view.removing)
        else {
            return;
        };
        if ui.get_active_tab() == SETTINGS
            && view.snapshot.blocked_senders.contains_key(sender.as_str())
        {
            if !state.send_gmail_request(gmail::Request::SetBlockedSender {
                email: view.snapshot.email.clone(),
                sender: sender.to_string(),
                blocked: false,
                restore: None,
            }) {
                ui.set_blocked_senders_status(
                    "Could not unblock the sender. Reopen GrapeMail to retry.".into(),
                );
            }
        }
    });

    let select_tab = {
        let (ui, state, sync) = (ui.as_weak(), state.clone(), sync.clone());
        move |key| {
            if let Some(ui) = ui.upgrade() {
                state.borrow_mut().open_tab(&ui, key);
                sync();
            }
        }
    };
    ui.on_select_tab(select_tab.clone());

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_close_tab(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = mailbox.borrow_mut();
        if is_draft_tab(key) {
            if !state.tabs.contains(&key) || state.draft_busy(&ui, key) {
                return;
            }
            state.closed_drafts.push(key);
        }
        state.close_tab(&ui, key);
        update();
    });

    let (weak, mailbox, open) = (ui.as_weak(), state.clone(), select_tab.clone());
    ui.on_reopen_draft(move || {
        if weak.upgrade().is_some_and(|ui| !ui.get_composer()) {
            let tab = mailbox.borrow().closed_drafts.last().copied();
            if let Some(tab) = tab {
                open(tab);
            }
        }
    });

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_select_mail(move |id| {
        if let Some(ui) = weak.upgrade() {
            let mut state = mailbox.borrow_mut();
            state.reader_focus = None;
            state.reader_open += 1;
            let tab = ui.get_active_tab();
            if let Some(view) = state.gmail_view_mut(tab) {
                let thread = view.snapshot.threads.get(id as usize);
                view.selected = thread.map(|thread| thread.id.clone());
                let selection = thread.map(|thread| {
                    (
                        thread.id.clone(),
                        thread.click_focus(view.folder == "TRASH"),
                        thread.unread,
                    )
                });
                let email = view.snapshot.email.clone();
                if let Some((thread, focus, unread)) = selection {
                    state.reader_focus = Some(ReaderFocus {
                        tab,
                        thread: thread.clone(),
                        focus,
                    });
                    if unread {
                        state.modify_gmail(
                            &ui,
                            email,
                            thread,
                            gmail::ThreadPatch {
                                remove_label_ids: vec!["UNREAD".into()],
                                ..Default::default()
                            },
                        );
                    }
                }
                state.update_gmail_actions(&ui, ui.get_active_tab(), id);
            } else {
                let index = state.account;
                let Some(account) = state.accounts.get_mut(index) else {
                    return;
                };
                account.selected = id;
                if account
                    .messages
                    .get(id as usize)
                    .is_some_and(|message| message.row.unread)
                {
                    state.act_on_message(&ui, id, MessageAction::Read);
                } else {
                    state.update_reader_actions_for(&ui, id);
                }
            }
            ui.set_selected_id(id);
            swipe::clear(&ui);
            update();
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_move_selection(move |direction| {
        let Some(ui) = weak.upgrade() else { return };
        let rows = mailbox.borrow().rows.clone();
        if rows.row_count() == 0 {
            return;
        }
        let current = rows.iter().position(|row| row.id == ui.get_selected_id());
        let next = current
            .map_or(0, |index| index.saturating_add_signed(direction as isize))
            .min(rows.row_count() - 1);
        if let Some(row) = rows.row_data(next) {
            ui.invoke_select_mail(row.id);
            ui.invoke_reveal_row(next as i32);
        }
    });

    let act = {
        let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
        move |id, action| {
            if let Some(ui) = weak.upgrade() {
                let mut state = mailbox.borrow_mut();
                match ui.get_active_tab() {
                    0 | 1 => state.act_on_message(&ui, id, action),
                    key if key >= FIRST_GMAIL_TAB => state.act_on_gmail(&ui, id, action),
                    _ => return,
                }
                update();
            }
        }
    };
    let activate = act.clone();
    ui.on_toggle_read(move |id| activate(id, MessageAction::Read));
    let activate = act.clone();
    ui.on_toggle_archive(move |id| activate(id, MessageAction::Archive));
    let activate = act.clone();
    ui.on_toggle_star(move |id| activate(id, MessageAction::Star));
    let activate = act.clone();
    ui.on_toggle_spam(move |id| activate(id, MessageAction::Spam));
    let activate = act.clone();
    ui.on_toggle_trash(move |id| activate(id, MessageAction::Trash));
    let swipe_action = act.clone();
    let weak = ui.as_weak();
    ui.on_perform_swipe(move |id, action| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_swipe_id() != id || ui.get_swipe_offset() == 0.0 {
            return;
        }
        let direction = if ui.get_swipe_offset() > 0.0 {
            ui.get_effective_swipe_right()
        } else {
            ui.get_effective_swipe_left()
        };
        if action != direction {
            return;
        }
        let action = match action {
            SwipeAction::ReadStatus => MessageAction::Read,
            SwipeAction::Archive => MessageAction::Archive,
            SwipeAction::Star => MessageAction::Star,
            SwipeAction::Trash => MessageAction::Trash,
            SwipeAction::Disabled => return,
        };
        swipe::clear(&ui);
        swipe_action(id, action);
    });
    ui.on_set_labels(move |id, labels| act(id, MessageAction::Labels(labels)));

    let weak = ui.as_weak();
    ui.on_reveal_swipe(move |direction| {
        if let Some(ui) = weak.upgrade()
            && matches!(ui.get_active_tab(), 0 | 1 | FIRST_GMAIL_TAB..)
            && ui.get_selected_id() >= 0
        {
            swipe::reveal(&ui, ui.get_selected_id(), direction);
        }
    });

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_choose_folder(move |folder| {
        if let Some(ui) = weak.upgrade() {
            let mut state = mailbox.borrow_mut();
            let index = state.account;
            let Some(account) = state.accounts.get_mut(index) else {
                return;
            };
            account.folder = folder;
            account.offset = 0.0;
            state.rebuild_inbox(&ui);
            update();
        }
    });

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_search_changed(move |query| {
        if let Some(ui) = weak.upgrade() {
            let mut state = mailbox.borrow_mut();
            state.reader_focus = None;
            let tab = ui.get_active_tab();
            if let Some(view) = state.gmail_view_mut(tab) {
                view.query = query.to_string();
                view.offset = 0.0;
                state.rebuild_gmail(&ui, tab);
            } else {
                let index = state.account;
                let Some(account) = state.accounts.get_mut(index) else {
                    return;
                };
                account.query = query.to_string();
                account.offset = 0.0;
                state.rebuild_inbox(&ui);
            }
            update();
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_rename(move |key, name| {
        if let Some(ui) = weak.upgrade() {
            let mut state = mailbox.borrow_mut();
            let name = name.as_str();
            let Some(account) = state.accounts.get_mut(key as usize) else {
                return;
            };
            account.name = if name.trim().is_empty() {
                "George"
            } else {
                name.trim()
            }
            .to_owned();
            if key == 0 {
                ui.set_personal_name(name.into());
            } else {
                ui.set_work_name(name.into());
            }
            if state.draft_account == Some(key) {
                ui.set_compose_from(state.accounts[key as usize].name.as_str().into());
            }
            state.update_tabs(&ui);
        }
    });

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_start_compose(move |mode| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_draft_preparing() {
            return;
        }
        let mut state = mailbox.borrow_mut();
        let key = ui.get_active_tab();
        if ui.get_composer() {
            return;
        }
        if mode == ComposeMode::Fresh
            && let Some(sender) = state.new_draft_sender(key)
        {
            if ui.get_compose_in_dialog() {
                state.open_gmail_draft(&ui, sender, mode, gmail::Outgoing::default());
            } else {
                state.open_new_draft_tab(&ui, sender, gmail::Outgoing::default());
            }
            update();
            return;
        }
        if state.gmail_view(key).is_some() {
            state.request_gmail_draft(&ui, key, None, mode);
            return;
        }
        if !(0..2).contains(&key) || state.accounts.get(key as usize).is_none() {
            return;
        }
        if !state.has_draft(&ui) {
            state.new_draft_slot(&ui, key);
            ui.set_draft_gmail(false);
            let account = &state.accounts[state.account];
            ui.set_compose_from(account.name.as_str().into());
            ui.set_draft_title(compose_title(mode).into());
            if let Some(message) = account.messages.get(ui.get_selected_id() as usize) {
                match mode {
                    ComposeMode::Reply | ComposeMode::ReplyAll => {
                        ui.set_draft_to(message.recipients(mode == ComposeMode::ReplyAll).into());
                        let subject = message.row.subject.as_str();
                        ui.set_draft_subject(
                            if subject.to_ascii_lowercase().starts_with("re:") {
                                subject.to_owned()
                            } else {
                                format!("Re: {subject}")
                            }
                            .into(),
                        );
                    }
                    ComposeMode::Forward => {
                        let subject = message.row.subject.as_str();
                        ui.set_draft_subject(
                            if subject.to_ascii_lowercase().starts_with("fwd:") {
                                subject.to_owned()
                            } else {
                                format!("Fwd: {subject}")
                            }
                            .into(),
                        );
                        ui.set_draft_body(message.forward_body().into());
                    }
                    ComposeMode::Fresh => {}
                }
            }
        }
        ui.set_picker(false);
        ui.set_composer(true);
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_choose_draft_sender(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_draft_sender_selectable() || ui.get_draft_sending() || ui.get_draft_capturing() {
            return;
        }
        let mut state = mailbox.borrow_mut();
        if !matches!(state.draft_context, gmail::MailContext::New) {
            return;
        }
        let Some((&key, view)) = state.gmail.iter().nth(index as usize) else {
            return;
        };
        if view.removing {
            return;
        }
        ui.set_compose_from(view.snapshot.email.as_str().into());
        state.draft_account = Some(key);
        state.update_draft_sender_index(&ui);
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_save_composer_draft(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = mailbox.borrow_mut();
        let generation = state.draft_generation;
        if state.recovery_ids.contains_key(&generation) {
            let Some(email) = state
                .draft_account
                .and_then(|key| state.gmail_view(key))
                .map(|view| view.snapshot.email.clone())
            else {
                return;
            };
            let draft = draft_recovery::Draft {
                email,
                title: ui.get_draft_title().to_string(),
                show_bcc: ui.get_draft_show_bcc(),
                outgoing: state.save_outgoing(&ui),
            };
            if let Err(error) = state.save_recovery(generation, &draft) {
                eprintln!("Could not save GrapeMail’s recovered draft: {error}");
                ui.set_draft_send_error("Could not save the local draft. Try Save again.".into());
                return;
            }
        }
        ui.set_draft_saved(true);
        ui.set_draft_send_error("".into());
    });

    let (weak, mailbox, update) = (ui.as_weak(), state.clone(), sync.clone());
    ui.on_discard_draft(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_draft_sending() || ui.get_draft_capturing() {
            return;
        }
        let mut state = mailbox.borrow_mut();
        let generation = state.draft_generation;
        if let Err(error) = state.remove_recovery(generation)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("Could not discard GrapeMail’s draft recovery copy: {error}");
            ui.set_draft_send_error("Could not remove the local draft. Try Discard again.".into());
            return;
        }
        state.recovery_ids.remove(&generation);
        let tab = state.draft_tab.take();
        state.draft_account = None;
        state.reset_composer(&ui);
        state.draft_context = gmail::MailContext::New;
        ui.set_draft_gmail(false);
        ui.set_draft_threaded(false);
        ui.set_draft_attachments(0);
        ui.set_draft_send_error("".into());
        ui.set_draft_to("".into());
        ui.set_draft_cc("".into());
        ui.set_draft_subject("".into());
        ui.set_draft_body("".into());
        ui.set_draft_saved(false);
        ui.set_can_resume_draft(false);
        ui.set_composer(false);
        if let Some(tab) = tab {
            state.closed_drafts.retain(|closed| *closed != tab);
            state.close_tab(&ui, tab);
        }
        let active = ui.get_active_tab();
        if is_draft_tab(active) && state.draft_tab != Some(active) {
            state.restore_draft(&ui, active);
        }
        update();
    });

    let (weak, mailbox, open) = (ui.as_weak(), state.clone(), select_tab);
    ui.on_tab_compose(move || {
        let Some(ui) = weak.upgrade() else { return };
        let tab = mailbox.borrow().draft_tab;
        if let Some(tab) = tab {
            ui.set_can_resume_draft(true);
            open(tab);
        }
    });

    let (weak, mailbox) = (ui.as_weak(), state.clone());
    ui.on_simulate_mail(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_delivery_pending() {
            return;
        }
        ui.set_delivery_pending(true);
        let (weak, mailbox) = (weak.clone(), mailbox.clone());
        Timer::single_shot(Duration::from_secs(3), move || {
            if let Some(ui) = weak.upgrade() {
                mailbox.borrow_mut().simulated_delivery(&ui);
                ui.set_delivery_pending(false);
            }
        });
    });
}

fn compose_title(mode: ComposeMode) -> &'static str {
    match mode {
        ComposeMode::Fresh => "New message",
        ComposeMode::Reply => "Reply",
        ComposeMode::ReplyAll => "Reply all",
        ComposeMode::Forward => "Forward",
    }
}

fn schedule_smoke_test(
    ui: &AppWindow,
    state: &Rc<RefCell<Mailbox>>,
    reader: &Rc<RefCell<Reader>>,
    loaded: &Rc<Cell<Option<ReaderSelection>>>,
    mailto_links: Receiver<gmail::Outgoing>,
) {
    let (ui, state, reader, loaded) = (ui.as_weak(), state.clone(), reader.clone(), loaded.clone());
    Timer::single_shot(Duration::from_millis(400), move || {
        let ui = ui.unwrap();
        chrome::verify_traffic_lights(&ui);
        mac_menu::verify(&ui);
        assert_eq!(state.borrow().rows.row_count(), THREADS_PER_ACCOUNT);
        assert!(reader.borrow().visible());
        assert_eq!(
            loaded.get(),
            Some((
                0,
                0,
                reader::Appearance::from_ui(&ui),
                ThreadMode::Last,
                0,
                false,
                false
            ))
        );
        ui.invoke_select_tab(1);
        ui.invoke_select_mail(2);
        ui.set_bottom(true);
        let width = ui.get_reader_width();
        assert!(width > 700.0, "bottom reader width: {width}");
        Timer::single_shot(Duration::from_millis(400), move || {
            assert_eq!(
                loaded.get(),
                Some((
                    1,
                    2,
                    reader::Appearance::from_ui(&ui),
                    ThreadMode::Last,
                    0,
                    false,
                    false
                ))
            );
            assert!(reader.borrow().visible());
            swipe::Swipe::check_elastic_edges(&ui);
            swipe::Swipe::check_first_row(&ui, 1.0);
            let id = ui.get_swipe_id();
            let unread = ui.get_inbox_count();
            ui.invoke_toggle_read(id);
            assert_eq!(ui.get_inbox_count(), unread - 1);
            swipe::Swipe::check_first_row(&ui, -1.0);
            ui.invoke_toggle_archive(id);
            assert_eq!(state.borrow().rows.row_count(), THREADS_PER_ACCOUNT - 1);
            ui.invoke_choose_folder(6);
            assert_eq!(state.borrow().rows.row_data(0).unwrap().id, id);
            ui.invoke_toggle_archive(id);
            ui.invoke_choose_folder(0);
            assert_eq!(state.borrow().rows.row_count(), THREADS_PER_ACCOUNT);
            ui.invoke_select_mail(0);
            ui.invoke_start_compose(ComposeMode::ReplyAll);
            assert!(ui.get_draft_to().contains("anika@example.test"));
            assert!(ui.get_draft_to().contains("luca@example.test"));
            ui.invoke_discard_draft();
            ui.invoke_start_compose(ComposeMode::Forward);
            assert_eq!(ui.get_compose_heading(), "Forward (George (Work))");
            assert!(ui.get_draft_to().is_empty());
            assert!(ui.get_draft_subject().starts_with("Fwd:"));
            assert!(ui.get_draft_body().contains("Forwarded message"));
            ui.invoke_discard_draft();
            ui.invoke_toggle_star(0);
            assert!(!ui.get_reader_actions().starred);
            ui.invoke_set_labels(0, 3);
            assert_eq!(ui.get_reader_actions().labels, 3);
            let mailbox = state.borrow();
            let message = &mailbox.accounts[1].messages[0];
            assert!(message.in_folder(4) && message.in_folder(5));
            for (mode, expected) in [
                (ThreadMode::Last, 1),
                (ThreadMode::All, 3),
                (ThreadMode::Collapsed, 0),
            ] {
                let html = sample::html(message, false, mode);
                assert_eq!(html.matches("<details open>").count(), expected);
                assert_eq!(html.matches("<details").count(), 3);
            }
            drop(mailbox);
            ui.set_thread_mode(ThreadMode::All);
            ui.invoke_toggle_spam(0);
            ui.invoke_choose_folder(7);
            assert_eq!(state.borrow().rows.row_data(0).unwrap().id, 0);
            ui.invoke_toggle_trash(0);
            ui.invoke_choose_folder(8);
            assert_eq!(state.borrow().rows.row_data(0).unwrap().id, 0);
            ui.invoke_toggle_trash(0);
            ui.invoke_choose_folder(7);
            ui.invoke_toggle_spam(0);
            ui.invoke_choose_folder(0);
            assert_eq!(state.borrow().rows.row_count(), THREADS_PER_ACCOUNT);
            ui.invoke_start_compose(ComposeMode::Fresh);
            assert!(ui.get_composer());
            ui.set_draft_body("Sample draft moved into a tab".into());
            {
                let mut state = state.borrow_mut();
                state.draft_files.push(attachments::FileAttachment {
                    name: "Sample attachment.txt".into(),
                    mime: "text/plain".into(),
                    bytes: std::sync::Arc::from(&b"Attachment contents"[..]),
                });
                state.update_draft_files(&ui);
            }
            ui.invoke_tab_compose();
            ui.invoke_close_tab(DRAFT);
            ui.invoke_select_tab(DRAFT);
            let width = ui.window().size().width as f32 / ui.window().scale_factor();
            assert!((ui.get_editor_width() + 2.0 * ui.get_editor_x() - width).abs() < 1.0);
            assert_eq!(
                ui.get_draft_body().as_str(),
                "Sample draft moved into a tab"
            );
            assert_eq!(
                ui.get_draft_files().row_data(0).unwrap().name,
                "Sample attachment.txt"
            );
            ui.invoke_remove_draft_file(0);
            assert_eq!(ui.get_draft_files().row_count(), 0);
            ui.invoke_discard_draft();
            ui.invoke_select_tab(SETTINGS);
            state.borrow_mut().simulated_delivery(&ui);
            ui.invoke_select_tab(1);
            assert_eq!(state.borrow().rows.row_count(), THREADS_PER_ACCOUNT + 1);
            smoke_test_gmail(ui, state, reader, loaded, mailto_links);
        });
    });
}

fn smoke_test_gmail(
    ui: AppWindow,
    state: Rc<RefCell<Mailbox>>,
    reader: Rc<RefCell<Reader>>,
    loaded: Rc<Cell<Option<ReaderSelection>>>,
    mailto_links: Receiver<gmail::Outgoing>,
) {
    let fixture = email_preview::WebBody::new(
        r#"<style>.fixture{color:rgb(171,18,52);height:420px}</style>
        <div class="fixture">Styled email <a href="https://example.test/mail-link">Fixture link</a></div>
        <img alt="Inline fixture" src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNYLWQCAAJdAPKFMXapAAAAAElFTkSuQmCC">
        <img alt="Remote fixture" src="https://example.test/fixture.png">"#,
        HashMap::new(),
    );
    let text_html = email_preview::WebBody::new(
        r#"<div dir="ltr">Text sent as HTML.<br><br>Thanks!</div>
        <div class="gmail_quote">
            <div dir="ltr" class="gmail_attr">On Monday, Example Sender wrote:</div>
            <blockquote class="gmail_quote" style="margin:0 0 0 0.8ex;border-left:1px solid #ccc;padding-left:1ex">
                <div dir="ltr">Original plain-text reply</div>
            </blockquote>
        </div>"#,
        HashMap::new(),
    );
    let thread = |id: &str, subject: &str, unread| {
        serde_json::from_value(serde_json::json!({
            "id": id, "subject": subject, "sender": "Test Sender", "preview": "Fixture",
            "unread": unread, "latest_ms": 1, "reader_version": 6,
            "messages": [
                {"id": "plain-fixture", "sender": "Plain Sender <plain@example.test>", "date": "Mon, 7 Dec 2026 01:57:36 +0700", "preview": "Plain text fixture", "body": "<pre>Plain text fixture</pre>", "attachments": [{"id": "1", "name": "fixture.pdf", "mime": "application/pdf", "size": 12000}]},
                {"id": "styled-fixture", "sender": "Test Sender", "date": "Mon, 7 Dec 2026", "preview": "Fixture", "body": "", "web_body": &fixture},
                {"sender": "HTML Sender", "date": "Mon, 7 Dec 2026", "preview": "Text sent as HTML", "body": "", "web_body": &text_html}
            ]
        })).unwrap()
    };
    let snapshot = |email: &str, threads| gmail::Snapshot {
        email: email.into(),
        name: "Gmail Fixture".into(),
        threads,
        labels: Vec::new(),
        snoozes: HashMap::new(),
        blocked_senders: HashMap::new(),
        details: Default::default(),
    };
    let alice = "alice@example.test";
    let bob = "bob@example.test";
    let (tab_a, tab_b) = {
        let mut state = state.borrow_mut();
        let cached_photo = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNYLWQCAAJdAPKFMXapAAAAAElFTkSuQmCC";
        state.add_cached_gmail(
            &ui,
            snapshot(
                alice,
                vec![thread("a", "Apple", true), thread("b", "Berry", false)],
            ),
            Some(cached_photo),
        );
        let a = state.gmail_key(alice).unwrap();
        let saved_tab = ui.get_tabs().iter().find(|tab| tab.key == a).unwrap();
        assert_eq!(saved_tab.photo.size().width, 1);
        let b = state.install_gmail(&ui, snapshot(bob, vec![thread("a", "Banana", true)]));
        (a, b)
    };
    assert_ne!(tab_a, tab_b);
    ui.invoke_select_tab(tab_a);
    ui.invoke_select_mail(1);
    assert_eq!(ui.get_inbox_count(), 1);
    assert_eq!(state.borrow().rows.row_count(), 2);
    assert_eq!(state.borrow().rows.row_data(1).unwrap().time, "07 Dec");
    state.borrow_mut().install_gmail(
        &ui,
        snapshot(
            alice,
            vec![thread("b", "Berry", true), thread("a", "Apple", false)],
        ),
    );
    assert_eq!(ui.get_selected_id(), 0);
    ui.invoke_search_changed("apple".into());
    assert_eq!(state.borrow().rows.row_count(), 1);

    ui.invoke_select_tab(tab_b);
    assert_eq!(ui.get_search(), "");
    assert_eq!(
        state.borrow().gmail_view(tab_b).unwrap().snapshot.email,
        bob
    );
    assert_eq!(state.borrow().rows.row_data(0).unwrap().subject, "Banana");
    assert_eq!(
        state.borrow_mut().install_gmail(
            &ui,
            snapshot(
                "Alice@example.test",
                vec![thread("b", "Berry", true), thread("a", "Apple", false),]
            )
        ),
        tab_a
    );
    assert_eq!(state.borrow().rows.row_data(0).unwrap().subject, "Banana");
    Timer::single_shot(Duration::from_millis(400), move || {
        assert!(reader.borrow().visible());
        assert_eq!(
            loaded.get(),
            Some((
                tab_b,
                0,
                reader::Appearance::from_ui(&ui),
                ThreadMode::All,
                1,
                true,
                false
            ))
        );
        assert!(!ui.get_gmail_remote_failed());
        reader
            .borrow_mut()
            .show_labels(
                &ui,
                1,
                ui.get_reader_x() + 220.0,
                ui.get_reader_y() - 20.0,
                &[
                    reader::LabelOption {
                        id: "selected".into(),
                        name: "Selected label".into(),
                        checked: true,
                    },
                    reader::LabelOption {
                        id: "other".into(),
                        name: "<Other label>".into(),
                        checked: false,
                    },
                ],
            )
            .unwrap();
        let (report, preview) = std::sync::mpsc::channel();
        reader
            .borrow()
            .verify_preview_fixture(move |result| {
                let _ = report.send(result);
            })
            .unwrap();
        Timer::single_shot(Duration::from_millis(300), move || {
            let (label_report, label_preview) = std::sync::mpsc::channel();
            reader
                .borrow()
                .verify_label_fixture(move |result| {
                    let _ = label_report.send(result);
                })
                .unwrap();
            ui.invoke_select_tab(tab_a);
            assert_eq!(ui.get_search(), "apple");
            assert_eq!(ui.get_selected_id(), 1);
            assert_eq!(
                state.borrow().gmail_view(tab_a).unwrap().snapshot.email,
                "Alice@example.test"
            );
            state
                .borrow_mut()
                .set_gmail_status(&ui, bob, "Test offline".into(), false);
            assert_eq!(ui.get_gmail_sync_status(), "Cached inbox available.");
            Timer::single_shot(Duration::from_millis(400), move || {
                assert_eq!(
                    loaded.get(),
                    Some((
                        tab_a,
                        1,
                        reader::Appearance::from_ui(&ui),
                        ThreadMode::All,
                        2,
                        true,
                        false
                    ))
                );
                assert_eq!(
                    preview.try_recv().as_deref(),
                    Ok("true"),
                    "WKWebView fixture failed its render or layout check"
                );
                assert!(
                    reader.borrow().fixture_link_opened(),
                    "WKWebView did not route the email link through the native handler"
                );
                assert_eq!(
                    label_preview.try_recv().as_deref(),
                    Ok("true"),
                    "floating label fixture failed"
                );
                swipe::Swipe::check_folder_edges(&ui);
                smoke_gmail_command_routing(&ui, &state, tab_a, tab_b);
                ui.invoke_close_tab(tab_b);
                ui.invoke_select_tab(tab_b);
                assert_eq!(ui.get_gmail_sync_status(), "Test offline");
                ui.invoke_select_tab(1);
                assert_eq!(state.borrow().rows.row_count(), THREADS_PER_ACCOUNT + 1);
                smoke_account_settings(&ui, &state, tab_a, tab_b);
                println!(
                    "OK: sample mailbox actions and independent Gmail account tabs, search, selection, reader and sync status. WKWebView renders sender CSS and inline images, fits the message body, and routes remote-image requests according to the selected folder. Collapsed headers and timestamps, message body padding, Gmail quoted replies, compact preview typography, and whole-thread mark-as-read verified."
                );
                assert_eq!(css_color(ui.get_theme_accent()), "#19191c");
                let default_wash = ui.get_theme_wash();
                ui.set_accent_index(3);
                ui.set_thread_mode(ThreadMode::Collapsed);
                assert!(state.borrow_mut().open_notification(
                    &ui,
                    &notifications::Target {
                        email: bob.into(),
                        thread: "a".into(),
                        message: "styled-fixture".into(),
                    }
                ));
                assert_eq!(ui.get_active_tab(), tab_b);
                Timer::single_shot(Duration::from_millis(400), move || {
                    assert_eq!(
                        css_color(ui.get_theme_accent()),
                        "#22643a",
                        "accent updates live"
                    );
                    assert_ne!(ui.get_theme_wash(), default_wash);
                    let (report, result) = mpsc::channel();
                    reader
                        .borrow()
                        .verify_notification_fixture(move |value| {
                            let _ = report.send(value);
                        })
                        .unwrap();
                    Timer::single_shot(Duration::from_millis(300), move || {
                        assert_eq!(
                            result.try_recv().as_deref(),
                            Ok("true"),
                            "notification must scroll to and expand the exact message"
                        );
                        println!(
                            "OK: notification navigation opens the matching Gmail tab and scrolls to the expanded message."
                        );
                        ui.invoke_open_snooze(0, ui.get_reader_x() + 20.0, ui.get_reader_y() - 8.0);
                        Timer::single_shot(Duration::from_millis(300), move || {
                            let (report, result) = mpsc::channel();
                            reader
                                .borrow()
                                .verify_snooze_fixture(move |value| {
                                    let _ = report.send(value);
                                })
                                .unwrap();
                            Timer::single_shot(Duration::from_millis(200), move || {
                                assert_eq!(
                                    result.try_recv().as_deref(),
                                    Ok("true"),
                                    "Snooze popup controls"
                                );
                                assert!(ui.get_reader_visible());
                                let (report, bounds) = mpsc::channel();
                                reader
                                    .borrow()
                                    .verify_snooze_bounds(move |result| {
                                        let _ = report.send(result);
                                    })
                                    .unwrap();
                                Timer::single_shot(Duration::from_millis(200), move || {
                                    assert_eq!(
                                        bounds.try_recv().as_deref(),
                                        Ok("true"),
                                        "Expanded Snooze menu was clipped"
                                    );
                                    reader.borrow_mut().close_menu();
                                    println!(
                                        "OK: Snooze presets and custom fields stay visible together above the reader."
                                    );
                                    smoke_mailto_event(ui, mailto_links);
                                });
                            });
                        });
                    });
                });
            });
        });
    });
}

fn smoke_mailto_event(ui: AppWindow, mailto_links: Receiver<gmail::Outgoing>) {
    let bundle = objc2_foundation::NSBundle::mainBundle();
    if bundle.bundleIdentifier().is_none() {
        smoke_window_lifecycle(ui);
        return;
    }
    let app = bundle.bundleURL().path().expect("app bundle path");
    assert!(
        std::process::Command::new("/usr/bin/open")
            .args([
                "-a",
                &app.to_string(),
                "mailto:fixture+test@example.test?subject=Smoke%20test"
            ])
            .status()
            .expect("dispatch a mailto URL to the test app")
            .success()
    );
    Timer::single_shot(Duration::from_millis(800), move || {
        let draft = mailto_links
            .try_recv()
            .expect("receive the macOS Get URL event");
        assert_eq!(draft.to, "fixture+test@example.test");
        assert_eq!(draft.subject, "Smoke test");
        println!("OK: macOS delivered a mailto URL with its recipient and subject.");
        smoke_window_lifecycle(ui);
    });
}

fn smoke_window_lifecycle(ui: AppWindow) {
    let tab = ui.get_active_tab();
    chrome::request_close_for_smoke_test(&ui);
    Timer::single_shot(Duration::from_millis(250), move || {
        assert!(!ui.window().is_visible(), "close must hide the main window");
        assert_eq!(
            ui.get_active_tab(),
            tab,
            "closing must retain the account tab"
        );
        let bundle = objc2_foundation::NSBundle::mainBundle();
        if bundle.bundleIdentifier().is_some_and(|id| !id.is_empty()) {
            // Opening the running app by its bundle path sends the same reopen
            // event as a click on its Dock icon.
            let path = bundle.bundleURL().path().expect("app bundle path");
            assert!(
                std::process::Command::new("/usr/bin/open")
                    .arg(path.to_string())
                    .status()
                    .expect("send a macOS reopen event")
                    .success()
            );
        } else {
            mac_menu::show_main_window(&ui);
        }
        Timer::single_shot(Duration::from_millis(800), move || {
            assert!(ui.window().is_visible(), "reopen must show the main window");
            assert_eq!(
                ui.get_active_tab(),
                tab,
                "reopen must retain the account tab"
            );
            println!(
                "OK: the native close request hides the window, the event loop stays active, and reopening restores the same account tab."
            );
            smoke_composer_sender_picker(ui);
        });
    });
}

fn smoke_composer_sender_picker(ui: AppWindow) {
    ui.set_active_tab(DRAFT);
    ui.set_draft_gmail(true);
    ui.set_draft_title("New message".into());
    ui.set_draft_sender_choices(slint::ModelRc::new(VecModel::from(vec![
        "alice@example.test".into(),
        "bob@example.test".into(),
        "casey@example.test".into(),
    ])));
    Timer::single_shot(Duration::from_millis(250), move || {
        assert!(ui.get_editor_visible() && ui.get_draft_sender_selectable());
        let editor = (ui.get_editor_y(), ui.get_editor_height());
        ui.invoke_open_sender_picker();
        Timer::single_shot(Duration::from_millis(300), move || {
            assert!(ui.get_sender_menu_visible(), "Composer sender menu opened");
            assert_eq!((ui.get_editor_y(), ui.get_editor_height()), editor);
            ui.invoke_close_sender_menu();
            println!("OK: opening the sender picker leaves the Composer editor at the same size.");
            let main = objc2::MainThreadMarker::new().unwrap();
            let app = objc2_app_kit::NSApplication::sharedApplication(main);
            chrome::set_unread_badge(3);
            assert_eq!(app.dockTile().badgeLabel().unwrap().to_string(), "3");
            // Let Winit finish this timer callback before AppKit begins terminating.
            unsafe {
                let _: () = objc2::msg_send![
                    &*app,
                    performSelector: objc2::sel!(terminate:),
                    withObject: None::<&objc2::runtime::AnyObject>,
                    afterDelay: 0.0_f64
                ];
            }
        });
    });
}

fn smoke_account_settings(ui: &AppWindow, state: &Rc<RefCell<Mailbox>>, alice: i32, bob: i32) {
    let (sender, requests) = std::sync::mpsc::channel();
    state.borrow_mut().gmail_requests = Some(sender);
    ui.invoke_select_tab(SETTINGS);
    assert_eq!(ui.get_account_details_key(), NO_TAB);
    assert_eq!(ui.get_settings_accounts().row_count(), 2);
    ui.invoke_toggle_account_details(alice);
    assert_eq!(ui.get_account_details_key(), alice);
    ui.invoke_toggle_account_details(bob);
    assert_eq!(ui.get_account_details_key(), bob);
    assert_eq!(ui.get_account_details().email.as_str(), "bob@example.test");
    ui.invoke_toggle_account_details(bob);
    assert_eq!(ui.get_account_details_key(), NO_TAB);
    ui.invoke_toggle_account_details(alice);
    let email = ui.get_account_details().email.to_string();
    assert!(email.eq_ignore_ascii_case("alice@example.test"));
    assert_eq!(
        ui.get_account_details().notification_sound,
        NotificationSound::NoNotification
    );
    ui.invoke_set_account_notification_sound(NotificationSound::Pop);
    assert!(matches!(
        requests.try_recv(),
        Ok(gmail::Request::SetNotificationSound { email: target, sound: NotificationSound::Pop }) if target == email
    ));
    ui.invoke_toggle_account_details(bob);
    state
        .borrow_mut()
        .finish_notification_sound(ui, &email, Ok(NotificationSound::Pop));
    assert_eq!(
        ui.get_account_details().notification_sound,
        NotificationSound::NoNotification
    );
    ui.invoke_toggle_account_details(alice);
    assert_eq!(
        ui.get_account_details().notification_sound,
        NotificationSound::Pop
    );
    ui.invoke_set_account_notification_sound(NotificationSound::NoSound);
    assert!(matches!(
        requests.try_recv(),
        Ok(gmail::Request::SetNotificationSound { email: target, sound: NotificationSound::NoSound }) if target == email
    ));
    state
        .borrow_mut()
        .finish_notification_sound(ui, &email, Ok(NotificationSound::NoSound));
    assert_eq!(
        ui.get_account_details().notification_sound,
        NotificationSound::NoSound
    );
    ui.invoke_save_account_name("George (Work)".into());
    match requests.try_recv() {
        Ok(gmail::Request::Rename {
            email: target,
            nickname,
        }) => {
            assert_eq!(target, email);
            assert_eq!(nickname, "George (Work)");
        }
        _ => panic!("expected to rename the selected account"),
    }
    state.borrow_mut().account_change_finished(ui, &email, None);
    ui.invoke_remove_account();
    assert!(
        requests.try_recv().is_err(),
        "removal requires confirmation"
    );
    ui.set_account_remove_confirming(true);
    ui.invoke_remove_account();
    assert!(matches!(requests.try_recv(), Ok(gmail::Request::Remove(target)) if target == email));
    state.borrow_mut().remove_gmail(ui, &email);
    let state = state.borrow();
    assert!(state.gmail_view(alice).is_none() && !state.tabs.contains(&alice));
    assert_eq!(state.gmail_key("bob@example.test"), Some(bob));
    assert_eq!(ui.get_account_details_key(), NO_TAB);
}

fn smoke_gmail_command_routing(
    ui: &AppWindow,
    state: &Rc<RefCell<Mailbox>>,
    tab_a: i32,
    tab_b: i32,
) {
    let (sender, requests) = std::sync::mpsc::channel();
    let recovery_dir = tempfile::tempdir().unwrap();
    {
        let mut state = state.borrow_mut();
        state.recovery = Some(draft_recovery::Store::new(recovery_dir.path().into()));
        state.gmail_requests = Some(sender);
        let view = state.gmail_view_mut(tab_a).unwrap();
        view.snapshot.labels = serde_json::from_value(serde_json::json!([
            {"id": "Label_1", "name": "Projects", "type": "user"},
            {"id": "CATEGORY_SOCIAL", "name": "CATEGORY_SOCIAL", "type": "system"},
            {"id": "IMPORTANT", "name": "IMPORTANT", "type": "system"},
            {"id": "SPAM", "name": "SPAM", "type": "system", "threadsUnread": 7},
            {"id": "TRASH", "name": "TRASH", "type": "system", "threadsUnread": 2},
            {"id": "INBOX", "name": "INBOX", "type": "system", "threadsUnread": 37},
            {"id": "UNREAD", "name": "UNREAD", "type": "system", "threadsUnread": 38}
        ]))
        .unwrap();
    }
    ui.invoke_select_tab(tab_a);
    let dock =
        objc2_app_kit::NSApplication::sharedApplication(objc2::MainThreadMarker::new().unwrap())
            .dockTile();
    assert_eq!(dock.badgeLabel().unwrap().to_string(), "38");
    ui.set_show_dock_badge(false);
    notifications::update_dock_badge(ui);
    assert!(dock.badgeLabel().is_none());
    {
        let mut state = state.borrow_mut();
        let unread = state
            .gmail_view_mut(tab_a)
            .unwrap()
            .snapshot
            .labels
            .iter_mut()
            .find(|label| label.id == "INBOX")
            .unwrap();
        unread.threads_unread = Some(38);
        state.update_tabs(ui);
        assert_eq!(ui.get_dock_unread_count(), 39);
        assert!(
            dock.badgeLabel().is_none(),
            "new mail revealed the disabled Dock badge"
        );
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("preferences.json");
    let saved = AppWindow::new().unwrap();
    preferences::bind_file(&saved, path.clone());
    saved.set_show_dock_badge(false);
    let reopened = AppWindow::new().unwrap();
    reopened.set_sample_mode(true);
    preferences::bind_file(&reopened, path);
    assert!(!reopened.get_show_dock_badge());
    reopened.set_dock_unread_count(39);
    notifications::update_dock_badge(&reopened);
    assert!(
        dock.badgeLabel().is_none(),
        "restoring unread mail revealed the disabled Dock badge"
    );
    ui.set_show_dock_badge(true);
    notifications::update_dock_badge(ui);
    assert_eq!(dock.badgeLabel().unwrap().to_string(), "39");
    {
        let mut state = state.borrow_mut();
        let mut original_labels = Vec::new();
        for tab in [tab_a, tab_b] {
            let labels = &mut state.gmail_view_mut(tab).unwrap().snapshot.labels;
            original_labels.push(std::mem::replace(
                labels,
                serde_json::from_value(serde_json::json!([
                    {"id": "INBOX", "name": "INBOX", "type": "system", "threadsUnread": 0},
                    {"id": "UNREAD", "name": "UNREAD", "type": "system", "threadsUnread": 1}
                ]))
                .unwrap(),
            ));
        }
        state.update_tabs(ui);
        assert_eq!(ui.get_dock_unread_count(), 0);
        assert_eq!(ui.get_inbox_count(), 0);
        assert!(
            dock.badgeLabel().is_none(),
            "zero unread must remove the Dock badge"
        );
        for (tab, labels) in [tab_a, tab_b].into_iter().zip(original_labels) {
            state.gmail_view_mut(tab).unwrap().snapshot.labels = labels;
        }
        state.update_tabs(ui);
        assert_eq!(dock.badgeLabel().unwrap().to_string(), "39");
    }
    let Ok(gmail::Request::Folder {
        email,
        folder,
        page,
    }) = requests.try_recv()
    else {
        panic!("expected initial Gmail folder request");
    };
    assert!(email.eq_ignore_ascii_case("alice@example.test"));
    assert_eq!(folder, "INBOX");
    assert_eq!(page, None);
    for (folder, action) in [
        ("INBOX", gmail::FolderAction::MarkInboxRead),
        ("SPAM", gmail::FolderAction::EmptySpam),
        ("TRASH", gmail::FolderAction::EmptyTrash),
    ] {
        assert_eq!(gmail::FolderAction::for_folder(folder), Some(action));
        assert_eq!(action.folder(), folder);
    }
    assert_eq!(gmail::FolderAction::for_folder("SENT"), None);
    state
        .borrow_mut()
        .change_gmail_folder(ui, tab_a, &email, gmail::FolderAction::MarkInboxRead);
    assert!(matches!(
        requests.try_recv(),
        Ok(gmail::Request::ChangeFolder { email: account, action: gmail::FolderAction::MarkInboxRead })
            if account == email
    ));
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, None, "Inbox marked read.".into());
    for (action, title, confirmed) in [
        (gmail::FolderAction::EmptySpam, "Spam", false),
        (gmail::FolderAction::EmptyTrash, "Trash", true),
    ] {
        state.borrow_mut().request_folder_action(ui, tab_a, action);
        assert_eq!(ui.get_empty_folder_name(), title);
        assert_eq!(ui.get_empty_folder_account(), email.as_str());
        assert!(requests.try_recv().is_err(), "wait for confirmation");
        ui.invoke_confirm_empty_folder(confirmed);
        assert!(ui.get_empty_folder_name().is_empty());
        if confirmed {
            assert!(matches!(
                requests.try_recv(),
                Ok(gmail::Request::ChangeFolder { email: account, action: requested })
                    if account == email && requested == action
            ));
            state
                .borrow_mut()
                .finish_gmail_write(ui, &email, None, "Fixture deleted.".into());
        } else {
            assert!(
                requests.try_recv().is_err(),
                "Cancel never deletes messages"
            );
        }
    }
    assert_eq!(ui.get_gmail_custom_folders().row_count(), 1);
    assert_eq!(
        ui.get_gmail_custom_folders().row_data(0).unwrap().name,
        "Projects"
    );
    assert_eq!(ui.get_gmail_categories().row_count(), 1);
    assert_eq!(
        ui.get_gmail_categories().row_data(0).unwrap().name,
        "Social"
    );
    state
        .borrow()
        .change_sender_block(ui.get_active_tab(), "a", "plain-fixture", true);
    assert!(
        matches!(requests.try_recv(), Ok(gmail::Request::SetBlockedSender {
        sender, blocked: true, restore: None, ..
    }) if sender == "plain@example.test")
    );
    let folders = ui.get_gmail_folders();
    for (id, expected) in [("SPAM", 7), ("TRASH", 2)] {
        assert_eq!(
            folders
                .iter()
                .find(|folder| folder.id == id)
                .unwrap()
                .unread,
            expected
        );
    }
    assert!(requests.try_recv().is_err());

    let (thread, menu) = state.borrow().snooze_menu(tab_a, 1).unwrap();
    assert_eq!(thread, "a");
    assert!(menu.current.is_none());
    let now = chrono::Local::now();
    let prefilled = snooze::deadline(
        SnoozeTime::Custom,
        &format!("{} {}", menu.date, menu.time),
        now,
    )
    .unwrap();
    let remaining = prefilled - now.timestamp_millis();
    assert!((3_530_000..=3_600_000).contains(&remaining));
    assert!(
        state
            .borrow_mut()
            .submit_snooze_menu(ui, tab_a, &thread, menu.custom_index, Some("invalid date"),)
            .is_err()
    );
    assert!(requests.try_recv().is_err());
    state
        .borrow_mut()
        .submit_snooze_menu(ui, tab_a, &thread, 1, None)
        .unwrap();
    let Ok(gmail::Request::SetSnooze {
        thread,
        until: Some(until),
        ..
    }) = requests.try_recv()
    else {
        panic!("expected a local snooze request");
    };
    assert_eq!(thread, "a");
    {
        let mut mailbox = state.borrow_mut();
        let view = mailbox.gmail_view_mut(tab_a).unwrap();
        view.query.clear();
        view.snapshot.snoozes.insert(
            thread.clone(),
            gmail::Snooze {
                until,
                resumed_at: None,
            },
        );
        mailbox.rebuild_gmail(ui, tab_a);
        assert_eq!(mailbox.rows.row_count(), 1);
    }
    ui.invoke_choose_gmail_folder(snooze::FOLDER.into());
    assert!(requests.try_recv().is_err(), "the Snoozed folder is local");
    assert_eq!(state.borrow().rows.row_data(0).unwrap().subject, "Apple");
    let (_, reschedule) = state.borrow().snooze_menu(tab_a, 1).unwrap();
    assert!(reschedule.current.is_some());
    assert_eq!(reschedule.date, snooze::local_time(until, "%Y-%m-%d"));
    assert_eq!(reschedule.time, snooze::local_time(until, "%H:%M"));
    ui.invoke_wake_snooze(1);
    assert!(
        matches!(requests.try_recv(), Ok(gmail::Request::SetSnooze { thread, until: None, .. }) if thread == "a")
    );
    state
        .borrow_mut()
        .gmail_view_mut(tab_a)
        .unwrap()
        .snapshot
        .snoozes
        .get_mut(&thread)
        .unwrap()
        .resumed_at = Some(chrono::Utc::now().timestamp_millis());
    ui.invoke_choose_gmail_folder("INBOX".into());
    assert_eq!(state.borrow().rows.row_data(0).unwrap().subject, "Apple");
    assert!(requests.try_recv().is_err());

    ui.invoke_select_mail(0);
    assert_eq!(ui.get_selected_id(), 0);
    assert!(ui.get_gmail_thread_writing());
    let Ok(gmail::Request::Modify {
        thread,
        change: gmail::ThreadChange::Labels(patch),
        ..
    }) = requests.try_recv()
    else {
        panic!("expected opening an unread thread to mark the whole thread read");
    };
    assert_eq!(thread, "b");
    assert_eq!(patch.remove_label_ids, ["UNREAD"]);
    assert!(patch.add_label_ids.is_empty());
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("b"), "Updated in Gmail.".into());
    ui.invoke_select_mail(1);
    assert!(requests.try_recv().is_err());

    ui.invoke_toggle_read(ui.get_selected_id());
    let Ok(gmail::Request::Modify {
        email,
        thread,
        change: gmail::ThreadChange::Labels(patch),
    }) = requests.try_recv()
    else {
        panic!("expected mark-unread request");
    };
    assert!(email.eq_ignore_ascii_case("alice@example.test"));
    assert_eq!(thread, "a");
    assert_eq!(patch.add_label_ids, ["UNREAD"]);
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());

    ui.invoke_toggle_archive(ui.get_selected_id());
    let Ok(gmail::Request::Modify {
        thread,
        change: gmail::ThreadChange::Labels(patch),
        ..
    }) = requests.try_recv()
    else {
        panic!("expected Gmail archive request");
    };
    assert_eq!(thread, "a");
    assert_eq!(patch.remove_label_ids, ["INBOX"]);
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());

    let download = reader::DownloadAttachment {
        tab: tab_a,
        thread: "a".into(),
        message: "plain-fixture".into(),
        attachment: Some("1".into()),
        all: false,
    };
    assert!(state.borrow().download_attachment(ui, &download).is_some());
    for folder in ["SPAM", "TRASH"] {
        state.borrow_mut().gmail_view_mut(tab_a).unwrap().folder = folder.into();
        assert!(state.borrow().download_attachment(ui, &download).is_none());
    }
    state.borrow_mut().gmail_view_mut(tab_a).unwrap().folder = "INBOX".into();

    ui.invoke_toggle_trash(0);
    assert!(
        !ui.get_gmail_thread_writing(),
        "a write for b leaves the selected thread a available"
    );
    assert!(matches!(
        requests.try_recv(),
        Ok(gmail::Request::Modify {
            thread,
            change: gmail::ThreadChange::Trash { message: None, restore: false },
            ..
        }) if thread == "b"
    ));
    ui.invoke_toggle_trash(ui.get_selected_id());
    assert!(matches!(
        requests.try_recv(),
        Ok(gmail::Request::Modify {
            thread,
            change: gmail::ThreadChange::Trash { message: None, restore: false },
            ..
        }) if thread == "a"
    ));
    assert!(ui.get_gmail_thread_writing());
    ui.invoke_toggle_trash(ui.get_selected_id());
    assert!(
        requests.try_recv().is_err(),
        "duplicate write for the pending thread"
    );
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("b"), "Updated in Gmail.".into());
    assert!(
        ui.get_gmail_thread_writing(),
        "thread a still has a pending write"
    );
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());
    assert!(!ui.get_gmail_thread_writing());
    state.borrow_mut().act_on_reader_message(
        ui,
        reader::MessageAction {
            tab: tab_a,
            thread: "a".into(),
            message: "plain-fixture".into(),
            trash_folder: false,
            action: reader::MessageActionKind::Delete,
        },
    );
    let Ok(gmail::Request::Modify {
        thread,
        change:
            gmail::ThreadChange::Trash {
                message: Some(message),
                restore: false,
            },
        ..
    }) = requests.try_recv()
    else {
        panic!("expected individual-message Trash request");
    };
    assert_eq!(thread, "a");
    assert_eq!(message, "plain-fixture");
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());

    state.borrow_mut().act_on_reader_message(
        ui,
        reader::MessageAction {
            tab: tab_a,
            thread: "a".into(),
            message: "plain-fixture".into(),
            trash_folder: false,
            action: reader::MessageActionKind::Unread,
        },
    );
    let Ok(gmail::Request::Modify {
        change:
            gmail::ThreadChange::ReadFrom {
                messages,
                unread: true,
            },
        ..
    }) = requests.try_recv()
    else {
        panic!("expected to mark messages unread from the selected message");
    };
    assert_eq!(messages, ["plain-fixture", "styled-fixture"]);
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());

    for (action, expected) in [
        (reader::MessageActionKind::Reply, ComposeMode::Reply),
        (reader::MessageActionKind::Forward, ComposeMode::Forward),
    ] {
        state.borrow_mut().act_on_reader_message(
            ui,
            reader::MessageAction {
                tab: tab_a,
                thread: "a".into(),
                message: "plain-fixture".into(),
                trash_folder: false,
                action,
            },
        );
        let Ok(gmail::Request::PrepareDraft { message, mode, .. }) = requests.try_recv() else {
            panic!("expected composer source message");
        };
        assert_eq!(message.as_deref(), Some("plain-fixture"));
        assert_eq!(mode, expected);
        ui.set_draft_preparing(false);
    }

    let (target, labels) = state.borrow().label_choices(ui).unwrap();
    assert_eq!(labels.len(), 1);
    assert!(ui.get_reader_visible());
    state
        .borrow_mut()
        .toggle_message_label(ui, target.clone(), "Label_1", true);
    let Ok(gmail::Request::Modify {
        thread,
        change: gmail::ThreadChange::Labels(patch),
        ..
    }) = requests.try_recv()
    else {
        panic!("expected Gmail label request");
    };
    assert_eq!(thread, "a");
    assert_eq!(patch.add_label_ids, ["Label_1"]);
    assert!(
        state
            .borrow_mut()
            .toggle_message_label(ui, target, "Label_1", false)
    );
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());
    assert!(
        ui.get_gmail_thread_writing(),
        "the second label change is still pending"
    );
    let Ok(gmail::Request::Modify {
        thread,
        change: gmail::ThreadChange::Labels(patch),
        ..
    }) = requests.try_recv()
    else {
        panic!("expected queued Gmail label request");
    };
    assert_eq!(thread, "a");
    assert_eq!(patch.remove_label_ids, ["Label_1"]);
    state
        .borrow_mut()
        .finish_gmail_write(ui, &email, Some("a"), "Updated in Gmail.".into());

    ui.invoke_discard_draft();
    ui.invoke_start_compose(ComposeMode::ReplyAll);
    assert!(ui.get_draft_preparing());
    let Ok(gmail::Request::PrepareDraft {
        tab,
        email,
        thread,
        message: None,
        mode,
    }) = requests.try_recv()
    else {
        panic!("expected Gmail reply-all request");
    };
    assert_eq!(tab, tab_a);
    assert!(email.eq_ignore_ascii_case("alice@example.test"));
    assert_eq!(thread, "a");
    assert_eq!(mode, ComposeMode::ReplyAll);
    ui.set_draft_preparing(false);
    state.borrow_mut().open_gmail_draft(
        ui,
        tab,
        mode,
        gmail::Outgoing {
            to: "reply@example.test".into(),
            cc: "copied@example.test".into(),
            subject: "Re: Test".into(),
            context: gmail::MailContext::Reply {
                thread_id: "a".into(),
                parent: "<a@example.test>".into(),
                references: "<a@example.test>".into(),
            },
            ..gmail::Outgoing::default()
        },
    );
    assert!(ui.get_composer() && ui.get_draft_threaded());
    assert_eq!(ui.get_draft_cc(), "copied@example.test");
    ui.invoke_discard_draft();

    {
        let mut mailbox = state.borrow_mut();
        mailbox.request_remote_images(ui, false);
        let Ok(gmail::Request::LoadRemoteImages { thread, urls, .. }) = requests.try_recv() else {
            panic!("expected automatic image request in Inbox");
        };
        assert_eq!(thread, "a");
        assert_eq!(urls, ["https://example.test/fixture.png"]);
        mailbox.request_remote_images(ui, false);
        assert!(requests.try_recv().is_err());
        for folder in ["SPAM", "TRASH"] {
            let view = mailbox.gmail_view_mut(tab_a).unwrap();
            if let Some(request) = view.remote_pending.take() {
                let images =
                    HashMap::from([(urls[0].clone(), "data:image/png;base64,fixture".into())]);
                view.remote_completed = Some((request, images));
            }
            view.folder = folder.into();
            assert!(view.remote_result(&thread).is_none());
            mailbox.request_remote_images(ui, false);
            mailbox.request_remote_images(ui, true);
            assert!(requests.try_recv().is_err());
        }
        let view = mailbox.gmail_view_mut(tab_a).unwrap();
        view.folder = "INBOX".into();
        assert!(view.remote_result(&thread).is_some());
        mailbox.request_remote_images(ui, false);
        assert!(requests.try_recv().is_err());
    }

    ui.invoke_choose_gmail_folder("SENT".into());
    let Ok(gmail::Request::Folder { folder, .. }) = requests.try_recv() else {
        panic!("expected Sent folder request");
    };
    assert_eq!(folder, "SENT");
    assert_eq!(ui.get_messages().row_count(), 0);

    ui.invoke_discard_draft();
    ui.invoke_start_compose(ComposeMode::Fresh);
    let first_draft = ui.get_active_tab();
    assert!(is_draft_tab(first_draft));
    assert!(!ui.get_composer() && ui.get_draft_gmail() && ui.get_draft_sender_selectable());
    assert_eq!(ui.get_compose_heading(), "New message (Alice@example.test)");
    ui.set_draft_show_bcc(true);
    ui.set_draft_bcc("fixture@example.test".into());
    ui.set_draft_subject("Alice’s draft".into());
    ui.set_draft_body("Formatted".into());
    {
        let mut state = state.borrow_mut();
        state.draft_html = Some("<b>Formatted</b>".into());
        state.draft_files.push(attachments::FileAttachment {
            name: "first.txt".into(),
            mime: "text/plain".into(),
            bytes: std::sync::Arc::from(&b"first"[..]),
        });
        state.update_draft_files(ui);
    }

    ui.set_compose_in_dialog(true);
    mac_menu::verify_new_mail(ui);
    assert!(ui.get_composer());
    assert_eq!(ui.get_active_tab(), first_draft);
    assert!(ui.get_draft_subject().is_empty());
    ui.invoke_discard_draft();
    assert!(!ui.get_composer());
    assert_eq!(ui.get_draft_subject(), "Alice’s draft");
    ui.set_compose_in_dialog(false);

    mac_menu::verify_new_mail(ui);
    let second_draft = ui.get_active_tab();
    assert!(is_draft_tab(second_draft) && second_draft != first_draft);
    assert!(ui.get_draft_sender_selectable());
    assert!(ui.get_draft_bcc().is_empty() && ui.get_draft_body().is_empty());
    assert_eq!(ui.get_draft_files().row_count(), 0);
    ui.invoke_choose_draft_sender(1);
    ui.set_draft_subject("Bob’s draft".into());
    ui.invoke_select_tab(first_draft);
    assert!(ui.get_draft_show_bcc());
    assert_eq!(ui.get_draft_bcc(), "fixture@example.test");
    assert_eq!(ui.get_draft_files().row_count(), 1);
    assert_eq!(ui.get_compose_from(), "Alice@example.test");
    assert_eq!(ui.get_draft_subject(), "Alice’s draft");
    ui.invoke_close_tab(second_draft);
    ui.invoke_reopen_draft();
    assert_eq!(ui.get_active_tab(), second_draft);
    assert_eq!(ui.get_draft_subject(), "Bob’s draft");
    assert_eq!(ui.get_compose_from(), "bob@example.test");
    ui.invoke_select_tab(first_draft);
    assert_eq!(ui.get_undo_send_delay(), UndoSendDelay::TenSeconds);
    ui.invoke_submit_gmail_draft();
    assert_eq!(ui.get_draft_undo_seconds(), 10);
    assert!(requests.try_recv().is_err());
    {
        let reopened = AppWindow::new().unwrap();
        reopened.set_active_tab(NO_TAB);
        let mut restarted = Mailbox::new(false);
        restarted.recovery = Some(draft_recovery::Store::new(recovery_dir.path().into()));
        let email = state
            .borrow()
            .gmail_view(tab_a)
            .unwrap()
            .snapshot
            .email
            .clone();
        restarted.add_cached_gmail(
            &reopened,
            gmail::Snapshot {
                email,
                name: "Fixture".into(),
                threads: Vec::new(),
                labels: Vec::new(),
                snoozes: HashMap::new(),
                blocked_senders: HashMap::new(),
                details: Default::default(),
            },
            None,
        );
        restarted.restore_recovery(&reopened);
        let restored_tab = restarted
            .tabs
            .iter()
            .copied()
            .find(|tab| is_draft_tab(*tab))
            .unwrap();
        restarted.open_tab(&reopened, restored_tab);
        assert!(reopened.get_draft_on_disk());
        assert!(!reopened.get_draft_sending());
        assert_eq!(reopened.get_draft_undo_seconds(), 0);
        assert_eq!(reopened.get_draft_subject(), "Alice’s draft");
        assert_eq!(reopened.get_draft_files().row_count(), 1);
        assert_eq!(restarted.draft_html.as_deref(), Some("<b>Formatted</b>"));
        assert!(restarted.pending_sends.is_empty());
    }
    ui.invoke_undo_send();
    assert_eq!(ui.get_draft_undo_seconds(), 0);
    assert!(!ui.get_draft_sending());
    assert_eq!(ui.get_draft_subject(), "Alice’s draft");
    assert_eq!(ui.get_draft_files().row_count(), 1);
    ui.set_undo_send_delay(UndoSendDelay::FifteenSeconds);
    ui.invoke_submit_gmail_draft();
    assert_eq!(ui.get_draft_undo_seconds(), 15);
    let deadline = state.borrow().pending_sends[&state.borrow().draft_generation].deadline;
    state
        .borrow_mut()
        .dispatch_pending_sends(ui, deadline - Duration::from_millis(1));
    assert!(requests.try_recv().is_err());
    assert_eq!(ui.get_draft_undo_seconds(), 1);
    ui.invoke_select_tab(second_draft);
    assert_eq!(ui.get_draft_undo_seconds(), 0);
    state.borrow_mut().dispatch_pending_sends(ui, deadline);
    assert!(
        draft_recovery::Store::new(recovery_dir.path().into())
            .load()
            .unwrap()
            .is_empty()
    );
    ui.invoke_select_tab(first_draft);
    ui.invoke_undo_send();
    assert!(ui.get_draft_sending());
    ui.set_undo_send_delay(UndoSendDelay::TenSeconds);
    let Ok(gmail::Request::Send {
        draft,
        email,
        outgoing,
    }) = requests.try_recv()
    else {
        panic!("expected Gmail send request");
    };
    assert_eq!(draft, state.borrow().draft_generation);
    assert!(email.eq_ignore_ascii_case("alice@example.test"));
    assert!(outgoing.to.is_empty());
    assert_eq!(outgoing.bcc, "fixture@example.test");
    assert_eq!(outgoing.html.as_deref(), Some("<b>Formatted</b>"));
    assert_eq!(outgoing.files.len(), 1);
    ui.set_draft_sending(false);
    ui.invoke_discard_draft();
    assert_eq!(ui.get_active_tab(), second_draft);
    assert_eq!(ui.get_draft_subject(), "Bob’s draft");
    ui.invoke_discard_draft();
    ui.invoke_select_tab(tab_b);
    let Ok(gmail::Request::Folder { email, .. }) = requests.try_recv() else {
        panic!("expected other account's Inbox request");
    };
    assert_eq!(email, "bob@example.test");
    ui.set_swipe_left(SwipeAction::Disabled);
    ui.invoke_reveal_swipe(-1);
    assert_eq!(ui.get_swipe_id(), -1);
    ui.set_swipe_right(SwipeAction::Star);
    ui.invoke_reveal_swipe(1);
    let swiped = ui.get_swipe_id();
    assert!(swiped >= 0);
    ui.invoke_perform_swipe(swiped, SwipeAction::Star);
    let Ok(gmail::Request::Modify {
        thread,
        change: gmail::ThreadChange::Labels(patch),
        ..
    }) = requests.try_recv()
    else {
        panic!("expected a Gmail star request");
    };
    assert_eq!(patch.add_label_ids, ["STARRED"]);
    assert_eq!(ui.get_swipe_id(), -1);
    ui.set_swipe_left(SwipeAction::Archive);
    ui.set_swipe_right(SwipeAction::ReadStatus);
    state.borrow_mut().finish_gmail_write(
        ui,
        "bob@example.test",
        Some(&thread),
        "Test offline".into(),
    );
    let draft =
        mailto::parse("mailto:fixture@example.test?subject=Sender%20test&body=Keep%20me").unwrap();
    state.borrow_mut().open_new_draft_tab(ui, tab_a, draft);
    assert_eq!(ui.get_active_tab(), DRAFT);
    assert!(!ui.get_composer());
    assert!(ui.get_draft_sender_selectable());
    ui.invoke_choose_draft_sender(1);
    assert_eq!(ui.get_compose_from(), "bob@example.test");
    assert_eq!(ui.get_draft_subject(), "Sender test");
    assert_eq!(ui.get_draft_body(), "Keep me");
    ui.invoke_submit_gmail_draft();
    let deadline = state.borrow().pending_sends[&state.borrow().draft_generation].deadline;
    state.borrow_mut().dispatch_pending_sends(ui, deadline);
    let Ok(gmail::Request::Send {
        email, outgoing, ..
    }) = requests.try_recv()
    else {
        panic!("expected the selected sender to handle the mailto draft");
    };
    assert_eq!(email, "bob@example.test");
    assert_eq!(outgoing.to, "fixture@example.test");
    ui.set_draft_sending(false);
    ui.invoke_discard_draft();
    state.borrow_mut().gmail_requests = None;
}
