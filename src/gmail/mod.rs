mod api;
mod avatars;
mod oauth;
mod store;

use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use api::{Error, Gmail};
use reqwest::blocking::Client;
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};

use crate::{
    ComposeMode, NotificationSound, SyncInterval,
    email_preview::{self, ImageData},
};
pub use api::{CATEGORIES, CachedThread, MailContext, Outgoing, SenderAvatars, ThreadPatch};
use store::{Identity, Store};
pub use store::{Snapshot, Snooze};

const KEYCHAIN: &str = "dev.grapemail.gmail.refresh";
const CACHE_ERROR: &str = "Could not access the local Gmail cache.";

impl SyncInterval {
    fn delay(self) -> Duration {
        Duration::from_secs(match self {
            Self::ThirtySeconds => 30,
            Self::OneMinute => 60,
            Self::TwoMinutes => 120,
            Self::FiveMinutes => 300,
            Self::TenMinutes => 600,
            Self::FifteenMinutes => 900,
        })
    }
}

struct PollSchedule {
    interval: SyncInterval,
    previous: Option<Instant>,
    next: Instant,
}

impl PollSchedule {
    fn new(interval: SyncInterval, now: Instant) -> Self {
        Self {
            interval,
            previous: None,
            next: now + Duration::from_secs(1),
        }
    }

    fn set_interval(&mut self, interval: SyncInterval) {
        if interval != self.interval {
            self.interval = interval;
            if let Some(previous) = self.previous {
                self.next = previous + interval.delay();
            }
        }
    }

    fn restart(&mut self, now: Instant) {
        self.previous = Some(now);
        self.next = now + self.interval.delay();
    }

    fn mac_woke(&mut self, now: Instant) {
        if self.interval.delay() >= SyncInterval::FiveMinutes.delay() {
            self.next = self.next.min(now);
        }
    }
}

pub enum ThreadChange {
    Labels(ThreadPatch),
    ReadFrom {
        messages: Vec<String>,
        unread: bool,
    },
    Trash {
        message: Option<String>,
        restore: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FolderAction {
    MarkInboxRead,
    EmptySpam,
    EmptyTrash,
}

impl FolderAction {
    pub fn for_folder(folder: &str) -> Option<Self> {
        match folder {
            "INBOX" => Some(Self::MarkInboxRead),
            "SPAM" => Some(Self::EmptySpam),
            "TRASH" => Some(Self::EmptyTrash),
            _ => None,
        }
    }
    pub fn folder(self) -> &'static str {
        match self {
            Self::MarkInboxRead => "INBOX",
            Self::EmptySpam => "SPAM",
            Self::EmptyTrash => "TRASH",
        }
    }
}

pub enum Request {
    SetSyncInterval(SyncInterval),
    MacWoke,
    SaveCredentials {
        client_id: String,
        client_secret: String,
    },
    Connect,
    Reconnect(String),
    Rename {
        email: String,
        nickname: String,
    },
    SetNotificationSound {
        email: String,
        sound: NotificationSound,
    },
    Remove(String),
    Refresh(String),
    ChangeFolder {
        email: String,
        action: FolderAction,
    },
    Folder {
        email: String,
        folder: String,
        page: Option<String>,
    },
    Modify {
        email: String,
        thread: String,
        change: ThreadChange,
    },
    SetBlockedSender {
        email: String,
        sender: String,
        blocked: bool,
        restore: Option<(String, String)>,
    },
    SetSnooze {
        email: String,
        thread: String,
        until: Option<i64>,
    },
    ReadPreview {
        email: String,
        thread: String,
    },
    NotificationSnapshot(crate::notifications::Target),
    LoadRemoteImages {
        email: String,
        thread: String,
        urls: Vec<String>,
    },
    DownloadAttachment {
        email: String,
        message: String,
        part: Option<String>,
        destination: PathBuf,
    },
    SenderPhotos {
        email: String,
        senders: Vec<String>,
    },
    PrepareDraft {
        tab: i32,
        email: String,
        thread: String,
        message: Option<String>,
        mode: ComposeMode,
    },
    Send {
        draft: u64,
        email: String,
        outgoing: Outgoing,
    },
}

pub enum Event {
    StartupReady,
    Cached {
        snapshot: Snapshot,
        profile_photo: Option<String>,
    },
    ProfilePhoto {
        email: String,
        data: String,
    },
    CredentialsAvailable,
    CredentialsSaved,
    CredentialsFailed(String),
    Connected(Result<Snapshot, String>),
    Reconnected {
        email: String,
        result: Result<Snapshot, String>,
    },
    Renamed {
        email: String,
        result: Result<Option<String>, String>,
    },
    NotificationSoundChanged {
        email: String,
        result: Result<NotificationSound, String>,
    },
    NewMail(Vec<crate::notifications::MailBanner>),
    NotificationSnapshot {
        target: crate::notifications::Target,
        result: Result<Snapshot, String>,
    },
    Removed {
        email: String,
        result: Result<(), String>,
    },
    Refreshing(String),
    Refreshed {
        email: String,
        result: Result<Snapshot, String>,
    },
    FolderLoaded {
        email: String,
        folder: String,
        result: Result<(Snapshot, Option<String>), String>,
    },
    Modified {
        email: String,
        thread: String,
        result: Result<Snapshot, String>,
    },
    FolderChanged {
        email: String,
        action: FolderAction,
        status: String,
        snapshot: Option<Snapshot>,
    },
    BlockedSenderChanged {
        email: String,
        status: String,
        snapshot: Option<Snapshot>,
    },
    SnoozeChanged {
        email: String,
        result: Result<Snapshot, String>,
    },
    SnoozesWoke(Snapshot),
    ReaderReady {
        email: String,
        result: Result<Snapshot, String>,
    },
    RemoteImagesReady {
        email: String,
        thread: String,
        images: ImageData,
    },
    AttachmentSaved {
        email: String,
        result: Result<String, String>,
    },
    SenderPhotos {
        email: String,
        images: ImageData,
    },
    DraftPrepared {
        tab: i32,
        email: String,
        thread: String,
        mode: ComposeMode,
        result: Result<Outgoing, String>,
    },
    Sent {
        draft: u64,
        email: String,
        result: Result<(), String>,
    },
    Failed(String),
}

pub fn start(interval: SyncInterval) -> (Sender<Request>, Receiver<Event>) {
    let (requests, receive) = mpsc::channel();
    let (send, events) = mpsc::channel();
    thread::spawn(move || {
        if let Err(error) = run(&receive, &send, interval) {
            let _ = send.send(Event::Failed(error));
        }
    });
    (requests, events)
}

fn run(
    requests: &Receiver<Request>,
    events: &Sender<Event>,
    interval: SyncInterval,
) -> Result<(), String> {
    let path = app_data()?;
    let config = path.join("google-oauth.json");
    let database = path.join("gmail.sqlite3");
    let mut store = Store::open(&database).map_err(|_| CACHE_ERROR)?;
    let legacy_sound =
        crate::preferences::legacy_notification_sound(&path.join("preferences.json"));
    store
        .migrate_inherited_notification_sounds(legacy_sound)
        .map_err(|_| CACHE_ERROR)?;
    store
        .wake_due_snoozes(chrono::Utc::now().timestamp_millis())
        .map_err(|_| CACHE_ERROR)?;
    for account in store.identities().map_err(|_| CACHE_ERROR)? {
        if let Some(snapshot) = store.snapshot(&account.email).map_err(|_| CACHE_ERROR)? {
            let profile_photo = store.profile_photo(&account.email).ok().flatten();
            let _ = events.send(Event::Cached {
                snapshot,
                profile_photo,
            });
        }
    }
    let http = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(35))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Could not initialize the Gmail network client.")?;
    let (photo_requests, photo_jobs) = mpsc::channel();
    let (photo_http, photo_events) = (http.clone(), events.clone());
    thread::spawn(move || avatars::run(photo_http, database, photo_jobs, photo_events));
    let active_downloads = Arc::new(Mutex::new(HashSet::new()));
    let mut tokens = HashMap::new();
    let mut profile_checks = HashMap::new();
    let mut configured = oauth::Config::load(&config).is_ok();
    if configured {
        let _ = events.send(Event::CredentialsAvailable);
    }
    let _ = events.send(Event::StartupReady);
    let mut poll = PollSchedule::new(interval, Instant::now());
    loop {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut next_snooze = store.next_snooze().map_err(|_| CACHE_ERROR)?;
        if next_snooze.is_some_and(|deadline| deadline <= now_ms) {
            for email in store.wake_due_snoozes(now_ms).map_err(|_| CACHE_ERROR)? {
                if let Some(snapshot) = store.snapshot(&email).map_err(|_| CACHE_ERROR)? {
                    let _ = events.send(Event::SnoozesWoke(snapshot));
                }
            }
            next_snooze = store.next_snooze().map_err(|_| CACHE_ERROR)?;
        }
        let sync_wait = configured.then(|| poll.next.saturating_duration_since(Instant::now()));
        let snooze_wait = next_snooze.map(|deadline| {
            // Recheck the wall clock if it changes, even when Gmail is disconnected.
            Duration::from_millis(deadline.saturating_sub(now_ms).clamp(0, 60_000) as u64)
        });
        let wait = sync_wait.into_iter().chain(snooze_wait).min();
        let received = match wait {
            Some(wait) if wait.is_zero() => Err(mpsc::RecvTimeoutError::Timeout),
            Some(wait) => requests.recv_timeout(wait),
            None => requests
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(Request::SetSyncInterval(interval)) => poll.set_interval(interval),
            Ok(Request::MacWoke) => {
                if configured {
                    // A token can expire while macOS pauses the monotonic clock during sleep.
                    tokens.clear();
                    poll.mac_woke(Instant::now());
                }
            }
            Ok(Request::SaveCredentials {
                client_id,
                client_secret,
            }) => {
                match oauth::Config::new(client_id, client_secret).and_then(|client| client.save())
                {
                    Ok(()) => {
                        configured = true;
                        tokens.clear();
                        poll.restart(Instant::now());
                        let _ = events.send(Event::CredentialsSaved);
                    }
                    Err(error) => {
                        let _ = events.send(Event::CredentialsFailed(error));
                    }
                }
            }
            Ok(Request::Connect) => {
                let result = oauth::Config::load(&config).and_then(|config| {
                    sync(&config, &http, &mut store, SignIn::Add, &mut tokens, events)
                });
                let connected_email = result.as_ref().ok().map(|snapshot| snapshot.email.clone());
                let _ = events.send(Event::Connected(result));
                if let Some(email) = connected_email {
                    configured = true;
                    poll.restart(Instant::now());
                    profile_checks.remove(&email.to_ascii_lowercase());
                    request_profile_photo(&email, &tokens, &mut profile_checks, &photo_requests);
                }
            }
            Ok(Request::Reconnect(email)) => {
                let result = oauth::Config::load(&config).and_then(|config| {
                    sync(
                        &config,
                        &http,
                        &mut store,
                        SignIn::Reconnect(&email),
                        &mut tokens,
                        events,
                    )
                });
                if result.is_ok() {
                    profile_checks.remove(&email.to_ascii_lowercase());
                    request_profile_photo(&email, &tokens, &mut profile_checks, &photo_requests);
                }
                let _ = events.send(Event::Reconnected { email, result });
            }
            Ok(Request::Rename { email, nickname }) => {
                let nickname = nickname.trim();
                let result = if nickname.chars().count() > 80 {
                    Err("Use 80 characters or fewer for the display name.".into())
                } else {
                    let nickname = (!nickname.is_empty()).then_some(nickname);
                    store
                        .set_nickname(&email, nickname)
                        .map(|()| nickname.map(str::to_owned))
                        .map_err(|_| "Could not save the display name.".into())
                };
                let _ = events.send(Event::Renamed { email, result });
            }
            Ok(Request::SetNotificationSound { email, sound }) => {
                let result = store
                    .set_notification_sound(&email, sound)
                    .map(|()| sound)
                    .map_err(|_| "Could not save the notification sound.".into());
                let _ = events.send(Event::NotificationSoundChanged { email, result });
            }
            Ok(Request::Remove(email)) => {
                let result = remove_account(&store, &email);
                if result.is_ok() {
                    let key = email.to_ascii_lowercase();
                    tokens.remove(&key);
                    profile_checks.remove(&key);
                }
                let _ = events.send(Event::Removed { email, result });
            }
            Ok(Request::Refresh(email)) => {
                let result = oauth::Config::load(&config).and_then(|config| {
                    sync(
                        &config,
                        &http,
                        &mut store,
                        SignIn::Refresh(&email),
                        &mut tokens,
                        events,
                    )
                });
                request_profile_photo(&email, &tokens, &mut profile_checks, &photo_requests);
                let _ = events.send(Event::Refreshed { email, result });
            }
            Ok(Request::ChangeFolder { email, action }) => {
                let (status, updated) = match oauth::Config::load(&config) {
                    Ok(config) => {
                        let result =
                            change_folder(&config, &http, &store, &email, action, &mut tokens);
                        let updated = sync(
                            &config,
                            &http,
                            &mut store,
                            SignIn::Refresh(&email),
                            &mut tokens,
                            events,
                        );
                        let status = match (result, &updated) {
                            (Ok(count), Ok(_)) => {
                                if action == FolderAction::MarkInboxRead {
                                    format!("Marked {count} Inbox messages as read.")
                                } else {
                                    format!("Permanently deleted {count} messages.")
                                }
                            }
                            (Ok(_), Err(error)) => format!(
                                "Gmail completed the action. Could not refresh the cache. {error}"
                            ),
                            (Err(error), _) => error,
                        };
                        let snapshot = updated
                            .ok()
                            .or_else(|| store.snapshot(&email).ok().flatten());
                        (status, snapshot)
                    }
                    Err(error) => (error, None),
                };
                let _ = events.send(Event::FolderChanged {
                    email,
                    action,
                    status,
                    snapshot: updated,
                });
            }
            Ok(Request::Folder {
                email,
                folder,
                page,
            }) => {
                let result = (|| {
                    let config = oauth::Config::load(&config)?;
                    let (value, _, prior) =
                        authenticate(&config, &http, &store, SignIn::Refresh(&email), &mut tokens)?;
                    let account = prior.ok_or(CACHE_ERROR)?;
                    let gmail = Gmail {
                        http: &http,
                        access: &value,
                    };
                    let (threads, next) = gmail
                        .folder_page(&folder, page.as_deref())
                        .map_err(String::from)?;
                    let changes: Vec<_> = threads
                        .into_iter()
                        .map(|thread| (thread.id.clone(), Some(thread)))
                        .collect();
                    store
                        .apply(&account, &account.cursor, &changes)
                        .map_err(|_| CACHE_ERROR)?;
                    if page.is_none() && matches!(folder.as_str(), "SPAM" | "TRASH") {
                        refresh_unread_counts(&gmail, &store, &email, &["SPAM", "TRASH"]);
                    }
                    Ok((snapshot(&store, &email)?, next))
                })();
                let _ = events.send(Event::FolderLoaded {
                    email,
                    folder,
                    result,
                });
            }
            Ok(Request::Modify {
                email,
                thread,
                change,
            }) => {
                let result = (|| {
                    let config = oauth::Config::load(&config)?;
                    let (value, _, prior) =
                        authenticate(&config, &http, &store, SignIn::Refresh(&email), &mut tokens)?;
                    let account = prior.ok_or(CACHE_ERROR)?;
                    let gmail = Gmail {
                        http: &http,
                        access: &value,
                    };
                    let previous = store.thread(&email, &thread).ok().flatten();
                    let was_protected = previous
                        .as_ref()
                        .is_some_and(|old| old.in_folder("SPAM") || old.in_folder("TRASH"));
                    match change {
                        ThreadChange::Labels(patch) => gmail.modify(&thread, &patch)?,
                        ThreadChange::ReadFrom { messages, unread } => {
                            gmail.mark_messages(&messages, unread)?
                        }
                        ThreadChange::Trash { message, restore } => {
                            gmail.trash(&thread, message.as_deref(), restore)?
                        }
                    }
                    let updated = gmail.thread(&thread).map_err(
                        |_| "Gmail accepted the change. Use Sync now to refresh the inbox.",
                    )?;
                    let is_protected = updated
                        .as_ref()
                        .is_some_and(|new| new.in_folder("SPAM") || new.in_folder("TRASH"));
                    let mut counts = Vec::new();
                    if was_protected || is_protected {
                        counts.extend(["SPAM", "TRASH"]);
                    }
                    if previous.as_ref().map(api::CachedThread::unread_in_inbox)
                        != updated.as_ref().map(api::CachedThread::unread_in_inbox)
                    {
                        counts.push("INBOX");
                    }
                    store
                        .apply(&account, &account.cursor, &[(thread.clone(), updated)])
                        .map_err(
                            |_| "Gmail accepted the change. Use Sync now to refresh the inbox.",
                        )?;
                    if !counts.is_empty() {
                        refresh_unread_counts(&gmail, &store, &email, &counts);
                    }
                    snapshot(&store, &email)
                })();
                let _ = events.send(Event::Modified {
                    email,
                    thread,
                    result,
                });
            }
            Ok(Request::SetBlockedSender {
                email,
                sender,
                blocked,
                restore,
            }) => {
                let result = (|| -> Result<&str, String> {
                    if sender.eq_ignore_ascii_case(&email) {
                        return Err("You can’t block your own address.".into());
                    }
                    if let Some((thread, message)) = restore {
                        if blocked
                            || !store
                                .blocked_senders(&email)
                                .map_err(|_| CACHE_ERROR)?
                                .contains_key(&sender)
                            || store
                                .thread(&email, &thread)
                                .map_err(|_| CACHE_ERROR)?
                                .and_then(|cached| cached.sender_for_message(&message))
                                != Some((sender.clone(), true))
                        {
                            return Err("That message is no longer eligible to restore.".into());
                        }
                        let config = oauth::Config::load(&config)?;
                        let (value, _, identity) = authenticate(
                            &config,
                            &http,
                            &store,
                            SignIn::Refresh(&email),
                            &mut tokens,
                        )?;
                        let gmail = Gmail {
                            http: &http,
                            access: &value,
                        };
                        gmail.modify_messages(&[message], &["INBOX"], &["SPAM"])?;
                        store
                            .set_sender_blocked(&email, &sender, false)
                            .map_err(|_| CACHE_ERROR)?;
                        let identity = identity.ok_or(CACHE_ERROR)?;
                        let updated = gmail.thread(&thread).map_err(|_| "Sender unblocked and message restored. Sync to update the local preview.")?;
                        store
                            .apply(&identity, &identity.cursor, &[(thread, updated)])
                            .map_err(|_| CACHE_ERROR)?;
                        refresh_unread_counts(&gmail, &store, &email, &["INBOX", "SPAM"]);
                        return Ok("Sender unblocked and message moved to Inbox.");
                    }
                    store
                        .set_sender_blocked(&email, &sender, blocked)
                        .map_err(|_| CACHE_ERROR)?;
                    Ok(if blocked {
                        "Sender blocked."
                    } else {
                        "Sender unblocked."
                    })
                })();
                let snapshot = store.snapshot(&email).ok().flatten();
                let status = result.map(str::to_owned).unwrap_or_else(|error| error);
                let _ = events.send(Event::BlockedSenderChanged {
                    email,
                    status,
                    snapshot,
                });
            }
            Ok(Request::SetSnooze {
                email,
                thread,
                until,
            }) => {
                let result = store
                    .set_snooze(
                        &email,
                        &thread,
                        until,
                        chrono::Utc::now().timestamp_millis(),
                    )
                    .map_err(|error| error.to_string())
                    .and_then(|()| snapshot(&store, &email));
                let _ = events.send(Event::SnoozeChanged { email, result });
            }
            Ok(Request::ReadPreview { email, thread }) => {
                let result = (|| {
                    let mut cached = store
                        .thread(&email, &thread)
                        .map_err(|_| CACHE_ERROR)?
                        .ok_or("This message is no longer available.")?;
                    if cached.needs_reader_data() {
                        let config = oauth::Config::load(&config)?;
                        let (value, _, prior) = authenticate(
                            &config,
                            &http,
                            &store,
                            SignIn::Refresh(&email),
                            &mut tokens,
                        )?;
                        let account = prior.ok_or(CACHE_ERROR)?;
                        let gmail = Gmail {
                            http: &http,
                            access: &value,
                        };
                        if cached.legacy_reader() {
                            cached = gmail
                                .thread(&thread)
                                .map_err(String::from)?
                                .ok_or("This message is no longer available.")?;
                        }
                        if cached.needs_reader_data() {
                            gmail.load_reader_images(&mut cached);
                        }
                        store
                            .apply(&account, &account.cursor, &[(thread, Some(cached))])
                            .map_err(|_| CACHE_ERROR)?;
                    }
                    snapshot(&store, &email)
                })();
                let _ = events.send(Event::ReaderReady { email, result });
            }
            Ok(Request::NotificationSnapshot(target)) => {
                let result = snapshot(&store, &target.email);
                let _ = events.send(Event::NotificationSnapshot { target, result });
            }
            Ok(Request::LoadRemoteImages {
                email,
                thread,
                urls,
            }) => {
                let events = events.clone();
                thread::spawn(move || {
                    let images = email_preview::download_remote(urls);
                    let _ = events.send(Event::RemoteImagesReady {
                        email,
                        thread,
                        images,
                    });
                });
            }
            Ok(Request::DownloadAttachment {
                email,
                message,
                part,
                destination,
            }) => {
                if !active_downloads.lock().unwrap().insert(destination.clone()) {
                    let _ = events.send(Event::AttachmentSaved {
                        email,
                        result: Err("A download is already using that destination.".into()),
                    });
                    continue;
                }
                let downloads = active_downloads.clone();
                let access = oauth::Config::load(&config).and_then(|config| {
                    authenticate(&config, &http, &store, SignIn::Refresh(&email), &mut tokens)
                        .map(|(access, _, _)| access)
                });
                let (client, events) = (http.clone(), events.clone());
                thread::spawn(move || {
                    let result = access.and_then(|access| {
                        Gmail {
                            http: &client,
                            access: &access,
                        }
                        .download_attachments(
                            &message,
                            part.as_deref(),
                            &destination,
                        )
                    });
                    downloads.lock().unwrap().remove(&destination);
                    let _ = events.send(Event::AttachmentSaved { email, result });
                });
            }
            Ok(Request::SenderPhotos { email, senders }) => {
                let _ = photo_requests.send(avatars::Request::Senders { email, senders });
            }
            Ok(Request::PrepareDraft {
                tab,
                email,
                thread,
                message,
                mode,
            }) => {
                let result = (|| {
                    let config = oauth::Config::load(&config)?;
                    let (value, profile, _) =
                        authenticate(&config, &http, &store, SignIn::Refresh(&email), &mut tokens)?;
                    Gmail {
                        http: &http,
                        access: &value,
                    }
                    .prepare_draft(
                        &profile.email_address,
                        &thread,
                        message.as_deref(),
                        mode,
                    )
                })();
                let _ = events.send(Event::DraftPrepared {
                    tab,
                    email,
                    thread,
                    mode,
                    result,
                });
            }
            Ok(Request::Send {
                draft,
                email,
                outgoing,
            }) => {
                let result = (|| {
                    let config = oauth::Config::load(&config)?;
                    let (value, profile, _) =
                        authenticate(&config, &http, &store, SignIn::Refresh(&email), &mut tokens)?;
                    Gmail {
                        http: &http,
                        access: &value,
                    }
                    .send_message(&profile.email_address, &outgoing)
                })();
                let sent = result.is_ok();
                let _ = events.send(Event::Sent {
                    draft,
                    email: email.clone(),
                    result,
                });
                if sent {
                    let result = oauth::Config::load(&config).and_then(|config| {
                        sync(
                            &config,
                            &http,
                            &mut store,
                            SignIn::Refresh(&email),
                            &mut tokens,
                            events,
                        )
                    });
                    let _ = events.send(Event::Refreshed { email, result });
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !configured || poll.next > Instant::now() {
                    continue;
                }
                if let Ok(config) = oauth::Config::load(&config) {
                    for account in store.identities().map_err(|_| CACHE_ERROR)? {
                        if account.client_id != config.client_id {
                            continue;
                        }
                        let email = account.email;
                        let _ = events.send(Event::Refreshing(email.clone()));
                        let result = sync(
                            &config,
                            &http,
                            &mut store,
                            SignIn::Refresh(&email),
                            &mut tokens,
                            events,
                        );
                        request_profile_photo(
                            &email,
                            &tokens,
                            &mut profile_checks,
                            &photo_requests,
                        );
                        let _ = events.send(Event::Refreshed { email, result });
                    }
                }
                poll.restart(Instant::now());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

fn request_profile_photo(
    email: &str,
    tokens: &HashMap<String, Access>,
    checks: &mut HashMap<String, Instant>,
    requests: &Sender<avatars::Request>,
) {
    let key = email.to_ascii_lowercase();
    let now = Instant::now();
    if let Some(token) = tokens.get(&key).filter(|token| token.expires_at > now)
        && !checks.get(&key).is_some_and(|next| *next > now)
        && requests
            .send(avatars::Request::Profile {
                email: email.to_owned(),
                access: token.value.clone(),
            })
            .is_ok()
    {
        checks.insert(key, now + Duration::from_secs(1800));
    }
}

fn remove_account(store: &Store, email: &str) -> Result<(), String> {
    if let Some(account) = store.identity(email).map_err(|_| CACHE_ERROR)? {
        // Remove the credential first. If deleting the cache fails, the account
        // remains listed so the user can retry, including when the token is gone.
        match delete_generic_password(KEYCHAIN, &key(&account.client_id, &account.email)) {
            Ok(()) => {}
            Err(error) if error.code() == oauth::ITEM_NOT_FOUND => {}
            Err(_) => return Err("Could not remove the saved sign-in from macOS Keychain.".into()),
        }
        store.remove_account(email).map_err(|_| {
            "Could not remove the local Gmail cache. Try removing the account again.".to_owned()
        })?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum SignIn<'a> {
    Add,
    Reconnect(&'a str),
    Refresh(&'a str),
}

struct Access {
    value: String,
    client_id: String,
    expires_at: Instant,
}

fn change_folder(
    config: &oauth::Config,
    http: &Client,
    store: &Store,
    email: &str,
    action: FolderAction,
    tokens: &mut HashMap<String, Access>,
) -> Result<usize, String> {
    use api::DeleteBatchError;
    let (access, _, _) = authenticate(config, http, store, SignIn::Refresh(email), tokens)?;
    let gmail = Gmail {
        http,
        access: &access,
    };
    if action == FolderAction::MarkInboxRead {
        let ids = gmail
            .folder_message_ids(&["INBOX", "UNREAD"], false)
            .map_err(String::from)?;
        gmail.mark_messages(&ids, false)?;
        return Ok(ids.len());
    }
    const BATCH_SIZE: usize = 500;
    let ids = gmail
        .folder_message_ids(&[action.folder()], true)
        .map_err(String::from)?;
    let mut deleted = 0;
    for batch in ids.chunks(BATCH_SIZE) {
        if let Err(error) = gmail.delete_messages_batch(batch) {
            let reason = match error {
                DeleteBatchError::Permission => {
                    "Reconnect this account in Settings → Accounts and allow full Gmail access to permanently delete messages.".into()
                }
                DeleteBatchError::Failed(error) => error,
            };
            return Err(if deleted == 0 {
                reason
            } else {
                format!("Deleted {deleted} messages before the operation stopped. {reason}")
            });
        }
        deleted += batch.len();
    }
    Ok(deleted)
}

fn sync(
    config: &oauth::Config,
    http: &Client,
    store: &mut Store,
    mode: SignIn<'_>,
    access: &mut HashMap<String, Access>,
    events: &Sender<Event>,
) -> Result<Snapshot, String> {
    let (value, profile, previous) = authenticate(config, http, store, mode, access)?;
    let gmail = Gmail {
        http,
        access: &value,
    };
    let email = profile.email_address;
    let blocked = store.blocked_senders(&email).map_err(|_| CACHE_ERROR)?;
    if let Some(prior) = previous
        .as_ref()
        .filter(|account| account.client_id == config.client_id)
    {
        match gmail.changes(&prior.cursor) {
            Ok(mut changes) => {
                for (id, cached) in &mut changes.threads {
                    if let Some(thread) = cached {
                        let ids = thread.blocked_message_ids(&blocked, Some(&changes.added));
                        if !ids.is_empty() {
                            gmail.modify_messages(&ids, &["SPAM"], &["INBOX"])?;
                            *cached = gmail.thread(id).map_err(String::from)?;
                        }
                    }
                }
                let snoozes_changed = store
                    .apply(prior, &changes.cursor, &changes.threads)
                    .map_err(|_| CACHE_ERROR)?;
                if store.notifications_enabled(&email).unwrap_or(false) {
                    let banners = changes.new_unread_inbox_messages(&email);
                    if !banners.is_empty() {
                        let _ = events.send(Event::NewMail(banners));
                    }
                }
                return finish_sync(&gmail, store, &email, snoozes_changed, events);
            }
            Err(Error::Status(404)) => {} // Gmail expired this history cursor.
            Err(error) => return Err(error.into()),
        }
    }

    let mut threads = gmail.initial().map_err(String::from)?;
    if previous.is_some() {
        let inbox_ids: std::collections::HashSet<_> =
            threads.iter().map(|thread| thread.id.as_str()).collect();
        let cached = store
            .thread_ids(&email)
            .map_err(|_| CACHE_ERROR)?
            .into_iter()
            .filter(|id| !inbox_ids.contains(id.as_str()))
            .collect();
        threads.extend(gmail.reload_cached(cached).map_err(String::from)?);
    }
    if !blocked.is_empty() {
        let mut refreshed = Vec::with_capacity(threads.len());
        for thread in threads {
            let ids = thread.blocked_message_ids(&blocked, None);
            if ids.is_empty() {
                refreshed.push(thread);
            } else {
                gmail.modify_messages(&ids, &["SPAM"], &["INBOX"])?;
                refreshed.extend(gmail.thread(&thread.id).map_err(String::from)?);
            }
        }
        threads = refreshed;
    }
    let name = gmail
        .display_name(&email)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| email.clone());
    let snoozes_changed = store
        .reset(
            &Identity {
                email: email.clone(),
                name,
                client_id: config.client_id.clone(),
                cursor: profile.history_id,
            },
            previous.as_ref(),
            &threads,
        )
        .map_err(|_| CACHE_ERROR)?;
    finish_sync(&gmail, store, &email, snoozes_changed, events)
}

fn finish_sync(
    gmail: &Gmail,
    store: &Store,
    email: &str,
    snoozes_changed: bool,
    events: &Sender<Event>,
) -> Result<Snapshot, String> {
    if let Err(error) = refresh_labels(gmail, store, email) {
        if snoozes_changed && let Ok(cached) = snapshot(store, email) {
            let _ = events.send(Event::SnoozesWoke(cached));
        }
        return Err(error);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CACHE_ERROR)?;
    store
        .record_sync(email, now.as_secs() as i64)
        .map_err(|_| CACHE_ERROR)?;
    snapshot(store, email)
}

fn refresh_labels(gmail: &Gmail, store: &Store, email: &str) -> Result<(), String> {
    let mut labels = gmail.labels().map_err(String::from)?;
    let cached = store.labels(email).unwrap_or_default();
    let ids = ["INBOX", "SPAM", "TRASH"];
    let counts = gmail.unread_counts(&ids);
    merge_unread_counts(
        &mut labels,
        ids.into_iter().zip(counts).filter_map(|(id, result)| {
            result.or_else(|| {
                cached
                    .iter()
                    .find(|label| id != "INBOX" && label.id == id && label.threads_unread.is_some())
                    .cloned()
            })
        }),
    );
    store
        .set_labels(email, &labels)
        .map_err(|_| CACHE_ERROR.into())
}

fn refresh_unread_counts(gmail: &Gmail, store: &Store, email: &str, ids: &[&str]) {
    if let Ok(mut labels) = store.labels(email) {
        if ids.contains(&"INBOX")
            && let Some(inbox) = labels.iter_mut().find(|label| label.id == "INBOX")
        {
            inbox.threads_unread = None;
        }
        merge_unread_counts(&mut labels, gmail.unread_counts(ids).into_iter().flatten());
        let _ = store.set_labels(email, &labels);
    }
}

fn merge_unread_counts(labels: &mut Vec<api::Label>, counts: impl IntoIterator<Item = api::Label>) {
    for count in counts {
        if let Some(label) = labels.iter_mut().find(|label| label.id == count.id) {
            label.threads_unread = count.threads_unread;
        } else {
            labels.push(count);
        }
    }
}

fn authenticate(
    config: &oauth::Config,
    http: &Client,
    store: &Store,
    mode: SignIn<'_>,
    access: &mut HashMap<String, Access>,
) -> Result<(String, api::Profile, Option<Identity>), String> {
    let target = match mode {
        SignIn::Add => None,
        SignIn::Reconnect(email) | SignIn::Refresh(email) => Some(email),
    };
    let interactive = !matches!(mode, SignIn::Refresh(_));
    let mut previous = match target {
        Some(email) => Some(
            store
                .identity(email)
                .map_err(|_| CACHE_ERROR)?
                .ok_or("This account is no longer linked. Add it again in Settings.")?,
        ),
        None => None,
    };
    let (value, tokens) = if interactive {
        let tokens = oauth::authorize(http, config, target)?;
        (tokens.access_token.clone(), Some(tokens))
    } else {
        let account = previous.as_ref().expect("cached sign-in has an account");
        if account.client_id != config.client_id {
            return Err("The OAuth client changed. Add this account again in Settings.".into());
        }
        let token = access
            .get(&account.email.to_ascii_lowercase())
            .filter(|token| {
                token.client_id == config.client_id && token.expires_at > Instant::now()
            });
        if let Some(token) = token {
            (token.value.clone(), None)
        } else {
            let bytes = get_generic_password(KEYCHAIN, &key(&account.client_id, &account.email))
                .map_err(|_| "No refresh token was found in Keychain. Add this account again in Settings.")?;
            let token = String::from_utf8(bytes).map_err(
                |_| "The Keychain token is unreadable. Add this account again in Settings.",
            )?;
            let tokens = oauth::refresh(http, config, &token)?;
            (tokens.access_token.clone(), Some(tokens))
        }
    };
    let gmail = Gmail {
        http,
        access: &value,
    };
    let profile = match gmail.profile() {
        Ok(profile) => profile,
        Err(Error::Status(401)) => {
            if !interactive && let Some(email) = target {
                access.remove(&email.to_ascii_lowercase());
            }
            return Err("Google rejected the access token. Sync again to refresh it.".into());
        }
        Err(error) => return Err(error.into()),
    };
    let email = &profile.email_address;
    if let Some(target) = target {
        if !target.eq_ignore_ascii_case(&email) {
            if !interactive {
                access.remove(&target.to_ascii_lowercase());
            }
            return Err(
                "Google returned a different account. Sign in with the address shown in Settings."
                    .into(),
            );
        }
    } else {
        previous = store.identity(email).map_err(|_| CACHE_ERROR)?;
    }
    if let Some(tokens) = tokens {
        if let Some(refresh) = tokens.refresh_token {
            set_generic_password(KEYCHAIN, &key(&config.client_id, email), refresh.as_bytes())
                .map_err(|_| "Could not save the Gmail refresh token in macOS Keychain.")?;
        } else if interactive
            && get_generic_password(KEYCHAIN, &key(&config.client_id, email)).is_err()
        {
            return Err(
                "Google did not return an offline token. Add this account again in Settings."
                    .into(),
            );
        }
        access.insert(
            email.to_ascii_lowercase(),
            Access {
                value: value.clone(),
                client_id: config.client_id.clone(),
                expires_at: Instant::now()
                    + Duration::from_secs(tokens.expires_in.saturating_sub(60)),
            },
        );
    }
    Ok((value, profile, previous))
}

fn snapshot(store: &Store, email: &str) -> Result<Snapshot, String> {
    store
        .snapshot(email)
        .map_err(|_| CACHE_ERROR)?
        .ok_or_else(|| CACHE_ERROR.into())
}

fn key(client: &str, email: &str) -> String {
    format!("{client}:{}", email.to_ascii_lowercase())
}

pub(crate) fn app_data() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("Could not find your macOS home folder.")?;
    let path = PathBuf::from(home).join("Library/Application Support/GrapeMail");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .map_err(|_| "Could not create GrapeMail’s Application Support directory.")?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_schedule_uses_the_selected_interval_and_refreshes_on_wake_at_five_minutes() {
        let now = Instant::now();
        let wake = now + Duration::from_secs(5);
        for (interval, seconds) in [
            (SyncInterval::ThirtySeconds, 30),
            (SyncInterval::OneMinute, 60),
            (SyncInterval::TwoMinutes, 120),
            (SyncInterval::FiveMinutes, 300),
            (SyncInterval::TenMinutes, 600),
            (SyncInterval::FifteenMinutes, 900),
        ] {
            let mut schedule = PollSchedule::new(interval, now);
            assert_eq!(schedule.next, now + Duration::from_secs(1));
            schedule.restart(now);
            let next = now + Duration::from_secs(seconds);
            assert_eq!(schedule.next, next);
            schedule.mac_woke(wake);
            assert_eq!(schedule.next, if seconds >= 300 { wake } else { next });
        }

        let mut schedule = PollSchedule::new(SyncInterval::TwoMinutes, now);
        schedule.set_interval(SyncInterval::TenMinutes);
        assert_eq!(schedule.next, now + Duration::from_secs(1));
        schedule.restart(now);
        schedule.set_interval(SyncInterval::ThirtySeconds);
        assert_eq!(schedule.next, now + Duration::from_secs(30));
    }
}
