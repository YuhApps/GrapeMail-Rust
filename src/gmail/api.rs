use std::{
    collections::{BTreeSet, HashMap},
    thread,
    time::Duration,
};

use base64::{
    Engine,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use lettre::message::{Attachment, Mailbox, Mailboxes, MultiPart, SinglePart, header::ContentType};
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    ComposeMode, ThreadMode,
    attachments::{FileAttachment, MAX_BYTES, SIZE_ERROR},
    reader::Appearance,
};

use crate::email_preview::{self, ImageData, InlineSource, MAX_THREAD_IMAGE_BYTES, WebBody};

pub const CATEGORIES: [(&str, &str); 5] = [
    ("CATEGORY_PERSONAL", "Primary"),
    ("CATEGORY_SOCIAL", "Social"),
    ("CATEGORY_PROMOTIONS", "Promotions"),
    ("CATEGORY_UPDATES", "Updates"),
    ("CATEGORY_FORUMS", "Forums"),
];

const BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const INITIAL_THREADS: usize = 100;
const FOLDER_PAGE: usize = 50;
const FETCH_CONCURRENCY: usize = 6;
const READER_VERSION: u8 = 6;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct CachedThread {
    pub id: String,
    pub subject: String,
    pub sender: String,
    pub preview: String,
    pub unread: bool,
    pub latest_ms: i64,
    #[serde(default = "legacy_labels")]
    pub labels: BTreeSet<String>,
    #[serde(default)]
    visible_labels: Option<BTreeSet<String>>,
    messages: Vec<CachedMessage>,
    #[serde(default)]
    reader_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_images: Option<ImageData>,
}

fn legacy_labels() -> BTreeSet<String> {
    BTreeSet::from(["INBOX".into()])
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct Label {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(
        default,
        rename = "threadsUnread",
        skip_serializing_if = "Option::is_none"
    )]
    pub threads_unread: Option<i32>,
}

#[derive(Deserialize)]
struct LabelList {
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPatch {
    pub add_label_ids: Vec<String>,
    pub remove_label_ids: Vec<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub enum MailContext {
    #[default]
    New,
    Reply {
        thread_id: String,
        parent: String,
        references: String,
    },
    Forward {
        message_id: String,
        attachments: usize,
    },
}

impl MailContext {
    pub fn attachment_count(&self) -> usize {
        match self {
            Self::Forward { attachments, .. } => *attachments,
            _ => 0,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Outgoing {
    pub plain_mode: bool,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub html: Option<String>,
    pub files: Vec<FileAttachment>,
    pub context: MailContext,
}

impl Outgoing {
    fn rfc822(&self, from: &str, attachments: Vec<SinglePart>) -> Result<Vec<u8>, String> {
        let from = from
            .parse::<Mailbox>()
            .map_err(|_| "The Gmail sender address is invalid.")?;
        if self.subject.contains(['\r', '\n']) {
            return Err("Enter a subject on a single line.".into());
        }
        let to = parse_recipients(&self.to, "To")?;
        let cc = parse_recipients(&self.cc, "Cc")?;
        let bcc = parse_recipients(&self.bcc, "Bcc")?;
        if to
            .iter()
            .chain(cc.iter())
            .chain(bcc.iter())
            .next()
            .is_none()
        {
            return Err("Enter at least one recipient.".into());
        }

        // Gmail uses the headers of the submitted message to route delivery.
        let mut builder = lettre::Message::builder()
            .from(from)
            .subject(&self.subject)
            .keep_bcc();
        for recipient in to {
            builder = builder.to(recipient);
        }
        for recipient in cc {
            builder = builder.cc(recipient);
        }
        for recipient in bcc {
            builder = builder.bcc(recipient);
        }
        if let MailContext::Reply {
            parent, references, ..
        } = &self.context
        {
            builder = builder
                .in_reply_to(parent.clone())
                .references(references.clone());
        }
        let rich_body = self
            .html
            .as_deref()
            .filter(|html| !self.plain_mode && !html.is_empty());
        let alternative = rich_body.map(|html| {
            let (html, images) = clean_composer_html(html);
            let plain = SinglePart::plain(self.body.clone());
            let html = SinglePart::html(html);
            let alternative = MultiPart::alternative().singlepart(plain);
            if images.is_empty() {
                alternative.singlepart(html)
            } else {
                let related = images
                    .into_iter()
                    .fold(MultiPart::related().singlepart(html), MultiPart::singlepart);
                alternative.multipart(related)
            }
        });
        let message = if attachments.is_empty() {
            match alternative {
                Some(body) => builder.multipart(body),
                None => builder.singlepart(SinglePart::plain(self.body.clone())),
            }
        } else {
            let mixed = match alternative {
                Some(body) => MultiPart::mixed().multipart(body),
                None => MultiPart::mixed().singlepart(SinglePart::plain(self.body.clone())),
            };
            builder.multipart(attachments.into_iter().fold(mixed, MultiPart::singlepart))
        }
        .map_err(|_| "Could not format the outgoing message.")?;
        Ok(message.formatted())
    }
}

fn parse_recipients(value: &str, field: &str) -> Result<Mailboxes, String> {
    if value.contains(['\r', '\n']) {
        return Err(format!("Enter {field} recipients on a single line."));
    }
    if value.trim().is_empty() {
        return Ok(Mailboxes::default());
    }
    value
        .parse()
        .map_err(|_| format!("Enter valid {field} addresses separated by commas."))
}

fn clean_composer_html(html: &str) -> (String, Vec<SinglePart>) {
    use std::{
        borrow::Cow,
        sync::{Arc, Mutex},
    };

    let images = Arc::new(Mutex::new(Vec::new()));
    let inline_parts = images.clone();
    let content = ammonia::Builder::default()
        .tags(
            [
                "a",
                "b",
                "blockquote",
                "br",
                "div",
                "em",
                "font",
                "h2",
                "h3",
                "hr",
                "i",
                "img",
                "li",
                "ol",
                "p",
                "s",
                "span",
                "strike",
                "strong",
                "sub",
                "sup",
                "u",
                "ul",
            ]
            .into_iter()
            .collect(),
        )
        .generic_attributes(["style", "dir", "align"].into_iter().collect())
        .add_tag_attributes("font", ["face", "size", "color"])
        .add_tag_attributes("img", ["alt", "src", "width", "height"])
        .filter_style_properties(
            [
                "background-color",
                "color",
                "direction",
                "font-family",
                "font-size",
                "font-style",
                "font-weight",
                "margin-left",
                "margin-right",
                "text-align",
                "text-decoration",
                "text-decoration-line",
                "vertical-align",
                "white-space",
            ]
            .into_iter()
            .collect(),
        )
        .url_schemes(
            ["http", "https", "mailto", "data", "cid"]
                .into_iter()
                .collect(),
        )
        .url_relative(ammonia::UrlRelative::Deny)
        .attribute_filter(move |tag, attribute, value| match (tag, attribute) {
            ("a", "href") => url::Url::parse(value)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https" | "mailto"))
                .map(|_| Cow::Borrowed(value)),
            ("img", "src") => {
                let (mime, encoded) = value.strip_prefix("data:")?.split_once(";base64,")?;
                if encoded.len() > 2_800_000 {
                    return None;
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .ok()?;
                let valid = match mime {
                    "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
                    "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
                    "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
                    _ => false,
                };
                if !valid {
                    return None;
                }
                let mut parts = inline_parts.lock().expect("inline image list");
                let cid = format!("grapemail-image-{}@grapemail", parts.len() + 1);
                parts.push(
                    Attachment::new_inline(cid.clone()).body(bytes, ContentType::parse(mime).ok()?),
                );
                Some(Cow::Owned(format!("cid:{cid}")))
            }
            _ => Some(Cow::Borrowed(value)),
        })
        .clean(html);
    let images = std::mem::take(&mut *images.lock().expect("inline image list"));
    (
        format!("<!doctype html><html><body>{content}</body></html>"),
        images,
    )
}

fn file_part(file: &FileAttachment) -> SinglePart {
    let mime = ContentType::parse(&file.mime).unwrap_or_else(|_| {
        ContentType::parse("application/octet-stream").expect("valid MIME type")
    });
    Attachment::new(file.name.clone()).body(file.bytes.to_vec(), mime)
}

fn upload_body(mime: &[u8], thread_id: Option<&str>, boundary: &str) -> Vec<u8> {
    let meta = thread_id.map_or_else(
        || serde_json::json!({}),
        |id| serde_json::json!({ "threadId": id }),
    );
    let header = format!(
        "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: message/rfc822\r\n\r\n"
    );
    let footer = format!("\r\n--{boundary}--\r\n");
    let mut bytes = Vec::with_capacity(header.len() + mime.len() + footer.len());
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(mime);
    bytes.extend_from_slice(footer.as_bytes());
    bytes
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct CachedMessage {
    #[serde(default)]
    attachments: Vec<ReceivedAttachment>,
    #[serde(default)]
    spam: bool,
    #[serde(default)]
    id: String,
    #[serde(default)]
    incoming_inbox: bool,
    #[serde(default)]
    outgoing: bool,
    #[serde(default)]
    trashed: bool,
    #[serde(default)]
    unread: bool,
    sender: String,
    #[serde(default)]
    subject: Option<String>,
    date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internal_date_ms: Option<i64>,
    preview: String,
    body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    web_body: Option<WebBody>,
}

impl CachedMessage {
    fn local_timestamp(&self, zone: &impl chrono::TimeZone) -> Option<chrono::NaiveDateTime> {
        let date = self.date.trim();
        chrono::DateTime::parse_from_rfc2822(date)
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(date))
            .ok()
            .map(|date| date.with_timezone(zone).naive_local())
            .or_else(|| {
                let date = chrono::DateTime::from_timestamp_millis(self.internal_date_ms?)?;
                Some(date.with_timezone(zone).naive_local())
            })
    }

    fn calendar_date(&self) -> Option<chrono::NaiveDate> {
        let date = self.date.trim();
        chrono::NaiveDate::parse_from_str(date, "%a, %d %b %Y")
            .or_else(|_| chrono::NaiveDate::parse_from_str(date, "%d %b %Y"))
            .ok()
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct ReceivedAttachment {
    id: String,
    name: String,
    mime: String,
    size: Option<u64>,
}

impl ReceivedAttachment {
    fn from_part(part: &Part) -> Self {
        Self {
            id: part.part_id.clone(),
            name: part.filename.clone(),
            mime: part.mime_type.clone(),
            size: part.body.as_ref().and_then(|body| body.size),
        }
    }

    fn html(&self, message: &str, forbidden: bool) -> String {
        let name = email_preview::attribute(&self.name);
        let message = email_preview::attribute(message);
        let id = email_preview::attribute(&self.id);
        let size = self.size.map_or_else(String::new, |size| {
            if size < 1024 {
                format!("{size} B")
            } else if size < 1024 * 1024 {
                format!("{:.1} KB", size as f64 / 1024.0)
            } else {
                format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
            }
        });
        let blocked = if forbidden {
            Some("Downloads are disabled in Spam and Trash.")
        } else if crate::attachments::blocked_type(&self.name, &self.mime) {
            Some(crate::attachments::DOWNLOAD_BLOCKED)
        } else {
            None
        };
        let access = if let Some(reason) = blocked {
            format!(r#"<span class="attachment-blocked" title="{reason}">Blocked</span>"#)
        } else {
            format!(
                r#"<button type="button" class="attachment-download" data-message="{message}" data-attachment="{id}" aria-label="Download {name}">Download</button>"#
            )
        };
        format!(
            r#"<li><span class="attachment-name" title="{name}">{name}</span><small>{size}</small>{access}</li>"#
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub email_address: String,
    pub history_id: String,
}

#[derive(Deserialize)]
struct UserInfo {
    email: String,
    email_verified: bool,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    threads: Vec<ThreadRef>,
    next_page_token: Option<String>,
}
#[derive(Deserialize)]
struct ThreadRef {
    id: String,
}

#[derive(Deserialize)]
struct ThreadEnvelope {
    #[serde(default)]
    messages: Vec<Message>,
}

impl ThreadEnvelope {
    fn inbox_restore_ids(self, selected: Option<&str>) -> Vec<String> {
        self.messages
            .into_iter()
            .filter(|message| {
                let has_label = |id: &str| message.label_ids.iter().any(|label| label == id);
                !message.id.is_empty()
                    && selected.is_none_or(|id| id == message.id)
                    && has_label("TRASH")
                    && !has_label("DRAFT")
                    && !has_label("SPAM")
                    && (!has_label("SENT") || has_label("INBOX"))
            })
            .map(|message| message.id)
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label_ids: Vec<String>,
    #[serde(default)]
    internal_date: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    payload: Part,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    #[serde(default)]
    part_id: String,
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    filename: String,
    #[serde(default)]
    headers: Vec<Header>,
    #[serde(default)]
    parts: Vec<Part>,
    body: Option<Body>,
}
#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Body {
    size: Option<u64>,
    data: Option<String>,
    attachment_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryPage {
    history_id: String,
    next_page_token: Option<String>,
    #[serde(default)]
    history: Vec<History>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    #[serde(default)]
    messages: Vec<HistoryMessage>,
    #[serde(default)]
    messages_added: Vec<Change>,
    #[serde(default)]
    messages_deleted: Vec<Change>,
    #[serde(default)]
    labels_added: Vec<Change>,
    #[serde(default)]
    labels_removed: Vec<Change>,
}
#[derive(Deserialize)]
struct Change {
    message: HistoryMessage,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryMessage {
    id: Option<String>,
    thread_id: Option<String>,
}

pub struct HistoryChanges {
    pub cursor: String,
    pub threads: Vec<(String, Option<CachedThread>)>,
    pub added: BTreeSet<String>,
}

impl HistoryChanges {
    pub fn new_unread_inbox_messages(&self, email: &str) -> Vec<crate::notifications::MailBanner> {
        self.threads
            .iter()
            .filter_map(|(_, thread)| thread.as_ref())
            .flat_map(|thread| {
                thread.messages.iter().filter_map(|message| {
                    (message.incoming_inbox && message.unread && self.added.contains(&message.id))
                        .then(|| thread.mail_banner(email, message))
                })
            })
            .collect()
    }
}

#[derive(Debug, PartialEq)]
pub enum Error {
    Status(u16),
    Network,
    Data,
}

pub enum DeleteBatchError {
    Permission,
    Failed(String),
}

impl From<Error> for String {
    fn from(error: Error) -> Self {
        match error {
            Error::Status(code) => format!("Gmail API returned HTTP {code}."),
            Error::Network => "Could not reach Gmail. Cached mail is still available.".into(),
            Error::Data => "Gmail returned an unreadable response.".into(),
        }
    }
}

pub struct Gmail<'a> {
    pub http: &'a Client,
    pub access: &'a str,
}

impl Gmail<'_> {
    pub fn profile(&self) -> Result<Profile, Error> {
        self.get("/profile", &[])
    }

    pub fn display_name(&self, email: &str) -> Option<String> {
        let user: UserInfo = self
            .http
            .get("https://openidconnect.googleapis.com/v1/userinfo")
            .bearer_auth(self.access)
            .send()
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .ok()?;
        (user.email_verified && user.email.eq_ignore_ascii_case(email))
            .then_some(user.name)
            .flatten()
    }

    pub fn labels(&self) -> Result<Vec<Label>, Error> {
        self.get::<LabelList>("/labels", &[])
            .map(|list| list.labels)
    }

    pub fn unread_counts(&self, ids: &[&str]) -> Vec<Option<Label>> {
        let get = |id: &str| {
            self.http
                .get(format!("{BASE}/labels/{id}"))
                .query(&[("fields", "id,name,type,threadsUnread")])
                .bearer_auth(self.access)
                .timeout(std::time::Duration::from_secs(4))
                .send()
                .ok()?
                .error_for_status()
                .ok()?
                .json::<Label>()
                .ok()
                .filter(|label| label.id == id && label.threads_unread.is_some())
        };
        std::thread::scope(|scope| {
            let workers: Vec<_> = ids.iter().map(|&id| scope.spawn(move || get(id))).collect();
            workers
                .into_iter()
                .map(|worker| worker.join().ok().flatten())
                .collect()
        })
    }

    pub fn initial(&self) -> Result<Vec<CachedThread>, Error> {
        self.folder("INBOX", None, INITIAL_THREADS)
            .map(|(threads, _)| threads)
    }

    pub fn folder_page(
        &self,
        label: &str,
        token: Option<&str>,
    ) -> Result<(Vec<CachedThread>, Option<String>), Error> {
        let limit = if label == "INBOX" {
            INITIAL_THREADS
        } else {
            FOLDER_PAGE
        };
        self.folder(label, token, limit)
    }

    fn folder(
        &self,
        label: &str,
        token: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<CachedThread>, Option<String>), Error> {
        let limit = limit.to_string();
        let mut query = vec![("maxResults", limit.as_str())];
        match label {
            "ALL_MAIL" => {}
            "ARCHIVE" => query.push(("q", "-in:inbox -in:spam -in:trash -in:drafts")),
            _ => query.push(("labelIds", label)),
        }
        if matches!(label, "SPAM" | "TRASH") {
            query.push(("includeSpamTrash", "true"));
        }
        if let Some(token) = token {
            query.push(("pageToken", token));
        }
        let page: Page = self.get("/threads", &query)?;
        let threads =
            self.fetch_many(page.threads.into_iter().map(|thread| thread.id).collect())?;
        Ok((
            threads
                .into_iter()
                .filter_map(|(_, thread)| thread)
                .collect(),
            page.next_page_token,
        ))
    }

    pub fn modify(&self, id: &str, patch: &ThreadPatch) -> Result<(), String> {
        let mut url = thread_url(id);
        url.path_segments_mut()
            .expect("hierarchical Gmail API URL")
            .push("modify");
        let _: ThreadRef = self
            .send(self.http.post(url).json(patch))
            .map_err(write_error)?;
        Ok(())
    }

    pub fn mark_messages(&self, ids: &[String], unread: bool) -> Result<(), String> {
        let (add, remove): (&[&str], &[&str]) = if unread {
            (&["UNREAD"], &[])
        } else {
            (&[], &["UNREAD"])
        };
        self.modify_messages(ids, add, remove)
    }

    pub fn modify_messages(
        &self,
        ids: &[String],
        add: &[&str],
        remove: &[&str],
    ) -> Result<(), String> {
        for batch in ids.chunks(1000) {
            self.send_response(self.http.post(format!("{BASE}/messages/batchModify")).json(
                &serde_json::json!({
                    "ids": batch,
                    "addLabelIds": add,
                    "removeLabelIds": remove,
                }),
            ))
            .map_err(write_error)?;
        }
        Ok(())
    }

    pub fn folder_message_ids(
        &self,
        labels: &[&str],
        include_spam_trash: bool,
    ) -> Result<Vec<String>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct MessagePage {
            #[serde(default)]
            messages: Vec<ThreadRef>,
            next_page_token: Option<String>,
        }
        let mut ids = BTreeSet::new();
        let mut seen_tokens = BTreeSet::new();
        let mut token = None::<String>;
        loop {
            let mut query = vec![
                ("maxResults", "500"),
                ("fields", "messages(id),nextPageToken"),
            ];
            query.extend(labels.iter().map(|&label| ("labelIds", label)));
            if include_spam_trash {
                query.push(("includeSpamTrash", "true"));
            }
            if let Some(token) = token.as_deref() {
                query.push(("pageToken", token));
            }
            let page: MessagePage = self.get("/messages", &query)?;
            ids.extend(
                page.messages
                    .into_iter()
                    .filter_map(|item| (!item.id.is_empty()).then_some(item.id)),
            );
            let Some(next) = page.next_page_token else {
                return Ok(ids.into_iter().collect());
            };
            if !seen_tokens.insert(next.clone()) {
                return Err(Error::Data);
            }
            token = Some(next);
        }
    }

    pub fn delete_messages_batch(&self, ids: &[String]) -> Result<(), DeleteBatchError> {
        let response = self
            .http
            .post(format!("{BASE}/messages/batchDelete"))
            .bearer_auth(self.access)
            .json(&serde_json::json!({"ids": ids}))
            .send()
            .map_err(|_| DeleteBatchError::Failed(Error::Network.into()))?;
        let status = response.status().as_u16();
        if response.status().is_success() {
            return Ok(());
        }
        if status == 403 {
            let insufficient = response
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("insufficient_scope"));
            let error = response.json::<serde_json::Value>().unwrap_or_default();
            let scope_error = error["error"]["errors"].as_array().is_some_and(|errors| {
                errors
                    .iter()
                    .any(|reason| reason["reason"] == "insufficientPermissions")
            }) || error["error"]["details"].as_array().is_some_and(|details| {
                details
                    .iter()
                    .any(|detail| detail["reason"] == "ACCESS_TOKEN_SCOPE_INSUFFICIENT")
            });
            if insufficient || scope_error {
                return Err(DeleteBatchError::Permission);
            }
        }
        Err(DeleteBatchError::Failed(write_error(Error::Status(status))))
    }

    pub fn trash(&self, thread: &str, message: Option<&str>, restore: bool) -> Result<(), String> {
        // Untrash clears TRASH. Gmail needs a separate label update to return incoming mail to Inbox.
        let restore_ids = if restore {
            let source: ThreadEnvelope = self
                .send(
                    self.http
                        .get(thread_url(thread))
                        .query(&[("format", "minimal"), ("fields", "messages(id,labelIds)")]),
                )
                .map_err(write_error)?;
            source.inbox_restore_ids(message)
        } else {
            Vec::new()
        };
        let _: ThreadRef = self
            .send(self.trash_request(thread, message, restore))
            .map_err(write_error)?;
        self.modify_messages(&restore_ids, &["INBOX"], &[])
            .map_err(|error| {
                format!("Removed from Trash. Could not move the mail to Inbox. {error}")
            })?;
        Ok(())
    }

    fn trash_request(&self, thread: &str, message: Option<&str>, restore: bool) -> RequestBuilder {
        let mut url = message.map_or_else(|| thread_url(thread), message_url);
        url.path_segments_mut()
            .expect("hierarchical Gmail API URL")
            .push(if restore { "untrash" } else { "trash" });
        // Gmail requires the length even though these POST requests have no body.
        self.http
            .post(url)
            .header(reqwest::header::CONTENT_LENGTH, "0")
    }

    pub fn thread(&self, id: &str) -> Result<Option<CachedThread>, Error> {
        let request = self.http.get(thread_url(id)).query(&[("format", "full")]);
        match self.send::<ThreadEnvelope>(request) {
            Ok(thread) => Ok(build_thread(id.into(), thread.messages)),
            Err(Error::Status(404)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn download_attachments(
        &self,
        message: &str,
        part_id: Option<&str>,
        destination: &std::path::Path,
    ) -> Result<String, String> {
        let url = message_url(message);
        let source: Message = self
            .send(self.http.get(url.clone()).query(&[("format", "full")]))
            .map_err(String::from)?;
        if source
            .label_ids
            .iter()
            .any(|label| matches!(label.as_str(), "SPAM" | "TRASH"))
        {
            return Err("Downloads are disabled in Spam and Trash.".into());
        }
        let mut parts = Vec::new();
        source.payload.received_files(&mut parts);
        if let Some(id) = part_id {
            let part = parts
                .into_iter()
                .find(|part| part.part_id == id)
                .ok_or("Gmail did not return this attachment.")?;
            self.download_part(url, part, destination, false)?;
            return Ok("Attachment saved.".into());
        }
        if parts.is_empty() {
            return Err("Gmail did not return any attachments.".into());
        }
        let mut saved = 0;
        let mut blocked = 0;
        let mut failed = 0;
        let mut first_error = None;
        for part in parts {
            let path = destination.join(crate::attachments::safe_name(&part.filename));
            match self.download_part(url.clone(), part, &path, true) {
                Ok(()) => saved += 1,
                Err(error) if error == crate::attachments::DOWNLOAD_BLOCKED => blocked += 1,
                Err(error) => {
                    failed += 1;
                    first_error.get_or_insert(error);
                }
            }
        }
        let mut status = format!("Saved {saved} attachments.");
        if blocked > 0 {
            status.push_str(&format!(" {blocked} blocked."));
        }
        if let Some(error) = first_error {
            status.push_str(&format!(" {failed} failed. {error}"));
        }
        if saved == 0 { Err(status) } else { Ok(status) }
    }

    fn download_part(
        &self,
        mut url: reqwest::Url,
        part: &Part,
        destination: &std::path::Path,
        keep_existing: bool,
    ) -> Result<(), String> {
        if crate::attachments::blocked_type(&part.filename, &part.mime_type) {
            return Err(crate::attachments::DOWNLOAD_BLOCKED.into());
        }
        let body = part
            .body
            .as_ref()
            .ok_or("Gmail did not return this attachment.")?;
        if let Some(attachment) = &body.attachment_id {
            url.path_segments_mut()
                .expect("hierarchical Gmail API URL")
                .push("attachments")
                .push(attachment);
            let data: Body = self
                .send(self.http.get(url).timeout(Duration::from_secs(180)))
                .map_err(String::from)?;
            let encoded = data
                .data
                .as_deref()
                .or_else(|| (data.size == Some(0)).then_some(""))
                .ok_or("Gmail did not return attachment data.")?;
            crate::attachments::save_received(
                destination,
                encoded,
                body.size.or(data.size),
                keep_existing,
            )
        } else {
            let encoded = body
                .data
                .as_deref()
                .or_else(|| (body.size == Some(0)).then_some(""))
                .ok_or("Gmail did not return attachment data.")?;
            crate::attachments::save_received(destination, encoded, body.size, keep_existing)
        }
    }

    pub fn load_reader_images(&self, thread: &mut CachedThread) {
        let mut images = ImageData::new();
        let mut seen = BTreeSet::new();
        let mut remaining = MAX_THREAD_IMAGE_BYTES * 4 / 3;
        for (message_id, attachment_id) in thread.inline_attachments() {
            if remaining == 0 || seen.len() >= 24 {
                break;
            }
            let key = email_preview::attachment_key(message_id, attachment_id);
            if !seen.insert(key.clone()) {
                continue;
            }
            let mut url = message_url(message_id);
            url.path_segments_mut()
                .expect("hierarchical Gmail API URL")
                .push("attachments")
                .push(attachment_id);
            let result = self
                .send::<Body>(self.http.get(url))
                .ok()
                .and_then(|body| email_preview::inline_data(body.data.as_deref()?));
            if let Some(data) = result.filter(|data| data.len() <= remaining) {
                remaining -= data.len();
                images.insert(key, data);
            }
        }
        thread.reader_images = Some(images);
    }

    pub fn prepare_draft(
        &self,
        email: &str,
        thread: &str,
        message: Option<&str>,
        mode: ComposeMode,
    ) -> Result<Outgoing, String> {
        if let Some(id) = message {
            let message: Message = self
                .send(self.http.get(message_url(id)).query(&[("format", "full")]))
                .map_err(String::from)?;
            return prepare_outgoing(email, thread, mode, message);
        }
        let request = self
            .http
            .get(thread_url(thread))
            .query(&[("format", "full")]);
        let source: ThreadEnvelope = self.send(request).map_err(String::from)?;
        let message = source
            .messages
            .into_iter()
            .filter(|message| !message.label_ids.iter().any(|id| id == "DRAFT"))
            .max_by_key(|message| message.internal_date.parse::<i64>().unwrap_or(0))
            .ok_or("There is no message in this thread to use.")?;
        prepare_outgoing(email, thread, mode, message)
    }

    fn forwarded_attachments(
        &self,
        message_id: &str,
        mut remaining: u64,
    ) -> Result<Vec<SinglePart>, String> {
        let mut url = message_url(message_id);
        let message: Message = self
            .send(self.http.get(url.clone()).query(&[("format", "full")]))
            .map_err(String::from)?;
        url.path_segments_mut()
            .expect("hierarchical Gmail API URL")
            .push("attachments");
        let mut parts = Vec::new();
        message.payload.file_parts(&mut parts);
        parts
            .into_iter()
            .map(|part| {
                let body = part
                    .body
                    .as_ref()
                    .ok_or("Gmail did not return a forwarded attachment.")?;
                let fetched;
                let data = if let Some(id) = &body.attachment_id {
                    let mut attachment_url = url.clone();
                    attachment_url
                        .path_segments_mut()
                        .expect("hierarchical Gmail API URL")
                        .push(id);
                    fetched = self
                        .send::<Body>(self.http.get(attachment_url))
                        .map_err(String::from)?;
                    fetched.data.as_deref()
                } else {
                    body.data.as_deref()
                }
                .ok_or("Gmail did not return a forwarded attachment.")?;
                let bytes = decode_body(data)
                    .ok_or("Gmail returned an unreadable forwarded attachment.")?;
                if bytes.len() as u64 > remaining {
                    return Err(SIZE_ERROR.into());
                }
                remaining -= bytes.len() as u64;
                let mime = ContentType::parse(&part.mime_type).unwrap_or_else(|_| {
                    ContentType::parse("application/octet-stream").expect("valid MIME type")
                });
                Ok(Attachment::new(part.filename.clone()).body(bytes, mime))
            })
            .collect()
    }

    pub fn send_message(&self, from: &str, outgoing: &Outgoing) -> Result<(), String> {
        let total = outgoing
            .files
            .iter()
            .map(|file| file.bytes.len() as u64)
            .sum::<u64>();
        let remaining = MAX_BYTES.checked_sub(total).ok_or(SIZE_ERROR)?;
        let mut attachments = match &outgoing.context {
            MailContext::Forward {
                message_id,
                attachments,
            } if *attachments > 0 => self.forwarded_attachments(message_id, remaining)?,
            _ => Vec::new(),
        };
        attachments.extend(outgoing.files.iter().map(file_part));
        let has_files = !attachments.is_empty();
        let mime = outgoing.rfc822(from, attachments)?;
        let thread_id = match &outgoing.context {
            MailContext::Reply { thread_id, .. } => Some(thread_id.as_str()),
            _ => None,
        };
        let request = if has_files {
            let mut boundary = [0u8; 24];
            getrandom::fill(&mut boundary).map_err(|_| "Could not prepare the Gmail upload.")?;
            let boundary = URL_SAFE_NO_PAD.encode(boundary);
            self.http
                .post("https://gmail.googleapis.com/upload/gmail/v1/users/me/messages/send")
                .query(&[("uploadType", "multipart")])
                .header(
                    reqwest::header::CONTENT_TYPE,
                    format!("multipart/related; boundary={boundary}"),
                )
                .timeout(Duration::from_secs(180))
                .body(upload_body(&mime, thread_id, &boundary))
        } else {
            let mut payload = serde_json::json!({ "raw": URL_SAFE_NO_PAD.encode(mime) });
            if let Some(thread_id) = thread_id {
                payload["threadId"] = thread_id.into();
            }
            self.http
                .post(format!("{BASE}/messages/send"))
                .json(&payload)
        };
        let response = request
            .bearer_auth(self.access)
            .send()
            .map_err(|_| "Gmail did not confirm delivery. Check Sent before trying again.")?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        if status.is_server_error() {
            return Err("Gmail did not confirm delivery. Check Sent before trying again.".into());
        }
        if status.as_u16() == 413 {
            return Err("Gmail rejected the message because it is too large.".into());
        }
        Err(write_error(Error::Status(status.as_u16())))
    }

    pub fn reload_cached(&self, ids: Vec<String>) -> Result<Vec<CachedThread>, Error> {
        self.fetch_many(ids).map(|threads| {
            threads
                .into_iter()
                .filter_map(|(_, thread)| thread)
                .collect()
        })
    }

    pub fn changes(&self, cursor: &str) -> Result<HistoryChanges, Error> {
        let mut ids = BTreeSet::new();
        let mut added = BTreeSet::new();
        let mut next = None;
        let cursor = loop {
            let mut query = vec![("startHistoryId", cursor), ("maxResults", "500")];
            if let Some(token) = next.as_deref() {
                query.push(("pageToken", token));
            }
            let page: HistoryPage = self.get("/history", &query)?;
            for change in page.history {
                added.extend(
                    change
                        .messages_added
                        .iter()
                        .filter_map(|change| change.message.id.clone()),
                );
                ids.extend(
                    change
                        .messages
                        .into_iter()
                        .chain(change.messages_added.into_iter().map(|c| c.message))
                        .chain(change.messages_deleted.into_iter().map(|c| c.message))
                        .chain(change.labels_added.into_iter().map(|c| c.message))
                        .chain(change.labels_removed.into_iter().map(|c| c.message))
                        .filter_map(|message| message.thread_id),
                );
            }
            next = page.next_page_token;
            if next.is_none() {
                break page.history_id;
            }
        };
        Ok(HistoryChanges {
            cursor,
            threads: self.fetch_many(ids.into_iter().collect())?,
            added,
        })
    }

    fn fetch_many(&self, ids: Vec<String>) -> Result<Vec<(String, Option<CachedThread>)>, Error> {
        thread::scope(|scope| {
            let chunks = ids.len().div_ceil(FETCH_CONCURRENCY).max(1);
            let workers = ids
                .chunks(chunks)
                .map(|chunk| {
                    scope.spawn(move || {
                        chunk
                            .iter()
                            .map(|id| {
                                let thread = self.thread(id)?;
                                Ok((id.clone(), thread))
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                })
                .collect::<Vec<_>>();
            let mut threads = Vec::with_capacity(ids.len());
            for worker in workers {
                threads.extend(worker.join().map_err(|_| Error::Data)??);
            }
            Ok(threads)
        })
    }

    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T, Error> {
        self.send(self.http.get(format!("{BASE}{path}")).query(query))
    }

    fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, Error> {
        self.send_response(request)?.json().map_err(|_| Error::Data)
    }

    fn send_response(&self, request: RequestBuilder) -> Result<Response, Error> {
        let request = request.bearer_auth(self.access);
        for attempt in 0..=2 {
            let response = request
                .try_clone()
                .ok_or(Error::Data)?
                .send()
                .map_err(|_| Error::Network)?;
            let status = response.status().as_u16();
            if (status == 429 || (500..600).contains(&status)) && attempt < 2 {
                let delay = retry_delay(&response, attempt);
                thread::sleep(delay);
                continue;
            }
            return if response.status().is_success() {
                Ok(response)
            } else {
                Err(Error::Status(status))
            };
        }
        unreachable!("retry loop always returns at its last attempt")
    }
}

fn message_url(id: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(&format!("{BASE}/messages")).expect("static Gmail API URL");
    url.path_segments_mut()
        .expect("hierarchical Gmail API URL")
        .push(id);
    url
}

fn prepare_outgoing(
    email: &str,
    thread: &str,
    mode: ComposeMode,
    message: Message,
) -> Result<Outgoing, String> {
    let header = |name| message.payload.header(name).unwrap_or("");
    let subject = header("Subject")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let from = header("From");
    if mode == ComposeMode::Forward {
        let plain = message
            .payload
            .content("text/plain")
            .or_else(|| {
                let html = message.payload.content("text/html")?;
                html2text::config::plain_no_decorate()
                    .string_from_read(html.as_bytes(), 78)
                    .ok()
            })
            .unwrap_or(message.snippet.clone());
        let mut files = Vec::new();
        message.payload.file_parts(&mut files);
        return Ok(Outgoing {
            subject: prefixed_subject("Fwd:", &subject),
            body: format!(
                "\n\n---------- Forwarded message ---------\nFrom: {from}\nDate: {}\nSubject: {subject}\nTo: {}\n\n{plain}",
                header("Date"),
                header("To")
            ),
            context: MailContext::Forward {
                message_id: message.id,
                attachments: files.len(),
            },
            ..Outgoing::default()
        });
    }
    let addresses = |value: &str| value.parse::<Mailboxes>().unwrap_or_default().into_iter();
    let mut seen = BTreeSet::from([email.to_ascii_lowercase()]);
    let mut take = |boxes: Vec<Mailbox>| -> Mailboxes {
        boxes
            .into_iter()
            .filter(|box_| seen.insert(box_.email.to_string().to_ascii_lowercase()))
            .collect()
    };
    let target = header("Reply-To");
    let mut to = take(addresses(if target.is_empty() { from } else { target }).collect());
    let to_was_empty = to.clone().into_iter().next().is_none();
    if to_was_empty || mode == ComposeMode::ReplyAll {
        let extra = take(addresses(header("To")).collect());
        if mode == ComposeMode::ReplyAll {
            to.extend(extra);
        } else if let Some(first) = extra.into_iter().next() {
            to.extend([first]);
        }
    }
    let cc = if mode == ComposeMode::ReplyAll {
        take(addresses(header("Cc")).collect()).to_string()
    } else {
        String::new()
    };
    let parent = message_id(header("Message-ID").trim()).map(str::to_owned);
    let context = parent.map_or(MailContext::New, |parent| {
        let mut ids = header("References")
            .split_ascii_whitespace()
            .filter_map(message_id)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            ids.extend(
                header("In-Reply-To")
                    .split_ascii_whitespace()
                    .filter_map(message_id),
            );
        }
        if !ids.contains(&parent.as_str()) {
            ids.push(&parent);
        }
        MailContext::Reply {
            thread_id: thread.into(),
            references: ids.join(" "),
            parent,
        }
    });
    Ok(Outgoing {
        to: to.to_string(),
        cc,
        subject: prefixed_subject("Re:", &subject),
        context,
        ..Outgoing::default()
    })
}

fn prefixed_subject(prefix: &str, subject: &str) -> String {
    if subject
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    {
        subject.into()
    } else if subject.is_empty() {
        prefix.into()
    } else {
        format!("{prefix} {subject}")
    }
}

fn message_id(value: &str) -> Option<&str> {
    let inner = value.strip_prefix('<')?.strip_suffix('>')?;
    (inner.contains('@')
        && inner
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'<' | b'>')))
    .then_some(value)
}

fn decode_body(data: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(data)
        .or_else(|_| URL_SAFE.decode(data))
        .ok()
}

fn thread_url(id: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(&format!("{BASE}/threads")).expect("static Gmail API URL");
    url.path_segments_mut()
        .expect("hierarchical Gmail API URL")
        .push(id);
    url
}

fn write_error(error: Error) -> String {
    match error {
        Error::Status(403) => "Gmail denied this action. Add this account again in Settings and approve permission to modify Gmail.".into(),
        _ => error.into(),
    }
}

fn retry_delay(response: &Response, attempt: u32) -> Duration {
    let seconds = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1 << attempt)
        .clamp(1, 15);
    Duration::from_secs(seconds)
}

fn build_thread(id: String, mut messages: Vec<Message>) -> Option<CachedThread> {
    let labels: BTreeSet<_> = messages
        .iter()
        .flat_map(|message| message.label_ids.iter().cloned())
        .collect();
    let visible_labels: BTreeSet<_> = messages
        .iter()
        .filter(|message| {
            !message
                .label_ids
                .iter()
                .any(|id| matches!(id.as_str(), "TRASH" | "SPAM"))
        })
        .flat_map(|message| message.label_ids.iter().cloned())
        .collect();
    let unread = labels.contains("UNREAD");
    let timestamp = |message: &Message| message.internal_date.parse::<i64>().unwrap_or(0);
    messages.sort_by_key(timestamp);
    let latest = messages
        .iter()
        .rev()
        .find(|message| !message.label_ids.iter().any(|label| label == "TRASH"))
        .or_else(|| messages.last())?;
    let subject = latest
        .payload
        .header("Subject")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("(No subject)");
    let sender = latest.payload.header("From").unwrap_or("(Unknown sender)");
    let preview = latest.snippet.clone();
    Some(CachedThread {
        id,
        subject: subject.into(),
        sender: sender.into(),
        preview,
        unread,
        latest_ms: timestamp(latest),
        labels,
        visible_labels: Some(visible_labels),
        messages: messages
            .into_iter()
            .map(|message| {
                let sender = message
                    .payload
                    .header("From")
                    .unwrap_or("(Unknown sender)")
                    .to_owned();
                let date = message.payload.header("Date").unwrap_or("").to_owned();
                let original_html = message.payload.content("text/html");
                let body = if original_html.is_some() {
                    String::new()
                } else {
                    message
                        .payload
                        .content("text/plain")
                        .map(|plain| {
                            format!("<pre>{}</pre>", email_preview::linkify_plain_text(&plain))
                        })
                        .unwrap_or_else(|| {
                            format!(
                                "<p>{}</p>",
                                email_preview::linkify_plain_text(&message.snippet)
                            )
                        })
                };
                let web_body = original_html.map(|html| {
                    let mut images = HashMap::new();
                    let mut remaining = MAX_THREAD_IMAGE_BYTES * 4 / 3;
                    message
                        .payload
                        .find_inline_images(&message.id, &mut images, &mut remaining);
                    WebBody::new(&html, images)
                });
                let mut files = Vec::new();
                message.payload.received_files(&mut files);
                let outgoing = message
                    .label_ids
                    .iter()
                    .any(|label| matches!(label.as_str(), "SENT" | "DRAFT"));
                let spam = message.label_ids.iter().any(|label| label == "SPAM");
                let trashed = message.label_ids.iter().any(|label| label == "TRASH");
                let incoming_inbox = !outgoing
                    && !spam
                    && !trashed
                    && message.label_ids.iter().any(|label| label == "INBOX");
                CachedMessage {
                    attachments: files
                        .into_iter()
                        .map(ReceivedAttachment::from_part)
                        .collect(),
                    spam,
                    id: message.id,
                    incoming_inbox,
                    outgoing,
                    trashed,
                    unread: message.label_ids.iter().any(|label| label == "UNREAD"),
                    sender,
                    subject: Some(message.payload.header("Subject").unwrap_or("").into()),
                    date,
                    internal_date_ms: message.internal_date.parse().ok(),
                    preview: message.snippet,
                    body,
                    web_body,
                }
            })
            .collect(),
        reader_version: READER_VERSION,
        reader_images: None,
    })
}

impl Part {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str())
    }

    fn file_parts<'a>(&'a self, files: &mut Vec<&'a Part>) {
        if !self.filename.is_empty() {
            files.push(self);
        } else {
            for part in &self.parts {
                part.file_parts(files);
            }
        }
    }

    fn received_files<'a>(&'a self, files: &mut Vec<&'a Part>) {
        let disposition = self.header("Content-Disposition").unwrap_or("");
        let attachment = disposition
            .split(';')
            .next()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("attachment"));
        let embedded_image = self.mime_type.starts_with("image/")
            && self.header("Content-ID").is_some()
            && !attachment;
        if !self.filename.is_empty() && self.body.is_some() && !embedded_image {
            files.push(self);
        } else {
            for part in &self.parts {
                part.received_files(files);
            }
        }
    }

    fn find_inline_images(
        &self,
        message: &str,
        images: &mut HashMap<String, InlineSource>,
        remaining: &mut usize,
    ) {
        if self.mime_type.starts_with("image/")
            && let Some(cid) = self.header("Content-ID")
            && let Some(body) = &self.body
            && images.len() < 24
        {
            let cid = cid.trim().trim_matches(['<', '>']).to_ascii_lowercase();
            if let Some(attachment) = &body.attachment_id {
                images.insert(
                    cid,
                    InlineSource::Attachment {
                        message_id: message.into(),
                        attachment_id: attachment.clone(),
                    },
                );
            } else if let Some(data) = body.data.as_deref().and_then(email_preview::inline_data)
                && data.len() <= *remaining
            {
                *remaining -= data.len();
                images.insert(cid, InlineSource::Data(data));
            }
        }
        for part in &self.parts {
            part.find_inline_images(message, images, remaining);
        }
    }

    fn content(&self, mime_type: &str) -> Option<String> {
        if !self.filename.is_empty()
            || self
                .header("Content-Disposition")
                .is_some_and(|value| value.trim().to_ascii_lowercase().starts_with("attachment"))
        {
            return None;
        }
        if self.mime_type.eq_ignore_ascii_case(mime_type)
            && let Some(data) = self.body.as_ref().and_then(|body| body.data.as_deref())
        {
            let bytes = decode_body(data)?;
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        self.parts.iter().find_map(|part| part.content(mime_type))
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl CachedThread {
    pub fn in_folder(&self, label: &str) -> bool {
        let visible = self.visible_labels.as_ref().unwrap_or(&self.labels);
        match label {
            "ALL_MAIL" => {
                !visible.is_empty()
                    || !self
                        .labels
                        .iter()
                        .any(|id| matches!(id.as_str(), "TRASH" | "SPAM"))
            }
            "ARCHIVE" => {
                !visible.contains("INBOX")
                    && !visible.contains("DRAFT")
                    && self.in_folder("ALL_MAIL")
            }
            "SPAM" | "TRASH" => self.labels.contains(label),
            _ => visible.contains(label),
        }
    }

    pub fn message_ids(&self) -> BTreeSet<&str> {
        self.messages
            .iter()
            .filter_map(|message| (!message.id.is_empty()).then_some(message.id.as_str()))
            .collect()
    }

    pub fn has_new_reply(&self, known: &BTreeSet<&str>) -> bool {
        self.messages.iter().any(|message| {
            !message.outgoing
                && !message.spam
                && !message.trashed
                && !message.id.is_empty()
                && !known.contains(message.id.as_str())
        })
    }

    pub fn unread_in_inbox(&self) -> bool {
        let mut incoming = self
            .messages
            .iter()
            .filter(|message| message.incoming_inbox)
            .peekable();
        if incoming.peek().is_none() {
            return self.unread && self.in_folder("INBOX");
        }
        incoming.any(|message| message.unread)
    }

    pub fn unread_in_protected_folder(&self, label: &str) -> bool {
        if self.reader_version < 2 || self.messages.is_empty() {
            return self.unread && self.in_folder(label);
        }
        self.messages.iter().any(|message| {
            message.unread
                && match label {
                    "SPAM" => message.spam,
                    "TRASH" => message.trashed,
                    _ => false,
                }
        })
    }

    pub fn date_label(&self, today: chrono::NaiveDate, trash_folder: bool) -> String {
        let message = self
            .visible_messages(trash_folder)
            .last()
            .or_else(|| self.messages.last());
        if let Some(date) = message.and_then(|message| message.local_timestamp(&chrono::Local)) {
            let format = if date.date() == today {
                "%H:%M"
            } else {
                "%d %b"
            };
            return date.format(format).to_string();
        }
        if let Some(date) = message.and_then(CachedMessage::calendar_date) {
            return date.format("%d %b").to_string();
        }
        if self.latest_ms <= 0 {
            return String::new();
        }
        chrono::DateTime::from_timestamp_millis(self.latest_ms).map_or_else(String::new, |date| {
            let date = date.with_timezone(&chrono::Local);
            let format = if date.date_naive() == today {
                "%H:%M"
            } else {
                "%d %b"
            };
            date.format(format).to_string()
        })
    }

    pub fn remote_urls(&self) -> Vec<String> {
        self.visible_messages(false)
            .filter(|message| !message.spam)
            .filter_map(|message| message.web_body.as_ref())
            .flat_map(WebBody::remote_urls)
            .map(str::to_owned)
            .collect()
    }

    fn inline_attachments(&self) -> impl Iterator<Item = (&str, &str)> {
        self.messages
            .iter()
            .filter_map(|message| message.web_body.as_ref())
            .flat_map(WebBody::inline_attachments)
    }

    pub fn needs_reader_data(&self) -> bool {
        self.legacy_reader()
            || (self.reader_images.is_none() && self.inline_attachments().next().is_some())
    }

    pub fn legacy_reader(&self) -> bool {
        self.reader_version < READER_VERSION
    }

    pub fn can_reuse_reader_images(&self, previous: &Self) -> bool {
        self.reader_images.is_none()
            && previous.reader_images.is_some()
            && self.inline_attachments().eq(previous.inline_attachments())
    }

    fn visible_messages(&self, trash_folder: bool) -> impl Iterator<Item = &CachedMessage> {
        self.messages
            .iter()
            .filter(move |message| self.reader_version < 2 || message.trashed == trash_folder)
    }

    pub fn click_focus(&self, trash_folder: bool) -> crate::reader::Focus {
        let unread: Vec<_> = self
            .visible_messages(trash_folder)
            .filter(|message| message.unread && !message.id.is_empty())
            .map(|message| message.id.clone())
            .collect();
        if unread.is_empty() {
            crate::reader::Focus::Last
        } else {
            crate::reader::Focus::Unread(unread)
        }
    }

    pub fn has_message(&self, id: &str, trash_folder: bool) -> bool {
        !id.is_empty()
            && self
                .visible_messages(trash_folder)
                .any(|message| message.id == id)
    }

    fn mail_banner(
        &self,
        email: &str,
        message: &CachedMessage,
    ) -> crate::notifications::MailBanner {
        use crate::notifications::{MailBanner, Target};
        let sender = sender_mailbox(&message.sender)
            .map(|sender| sender.name.unwrap_or_else(|| sender.email.to_string()))
            .unwrap_or_else(|| message.sender.clone());
        MailBanner {
            target: Target {
                email: email.into(),
                thread: self.id.clone(),
                message: message.id.clone(),
            },
            sender,
            subject: message
                .subject
                .clone()
                .unwrap_or_else(|| self.subject.clone()),
            preview: message.preview.clone(),
        }
    }

    pub fn test_banner(&self, email: &str) -> Option<crate::notifications::MailBanner> {
        let mut messages = self
            .visible_messages(false)
            .filter(|message| !message.id.is_empty());
        messages
            .next()
            .map(|message| self.mail_banner(email, message))
    }

    pub fn message_ids_from(&self, id: &str, trash_folder: bool) -> Vec<String> {
        self.visible_messages(trash_folder)
            .skip_while(|message| message.id != id)
            .filter(|message| !message.id.is_empty())
            .map(|message| message.id.clone())
            .collect()
    }

    fn downloadable_attachments(&self, message: &str) -> impl Iterator<Item = &ReceivedAttachment> {
        self.messages
            .iter()
            .find(|item| item.id == message && !item.spam && !item.trashed)
            .into_iter()
            .flat_map(|item| &item.attachments)
            .filter(|item| !crate::attachments::blocked_type(&item.name, &item.mime))
    }

    pub fn has_downloadable_attachments(&self, message: &str) -> bool {
        self.downloadable_attachments(message).next().is_some()
    }

    pub fn attachment_name(&self, message: &str, part: &str) -> Option<&str> {
        self.downloadable_attachments(message)
            .find(|item| item.id == part)
            .map(|item| item.name.as_str())
    }

    pub fn sender_for_message(&self, id: &str) -> Option<(String, bool)> {
        let message = self
            .messages
            .iter()
            .find(|message| message.id == id && !message.outgoing && !message.trashed)?;
        Some((sender_address(&message.sender)?, message.spam))
    }

    pub fn block_candidates(&self) -> impl Iterator<Item = (&str, String, bool)> {
        self.messages.iter().rev().filter_map(|message| {
            if message.id.is_empty() || message.outgoing || message.trashed {
                return None;
            }
            Some((
                message.id.as_str(),
                sender_address(&message.sender)?,
                message.spam,
            ))
        })
    }

    pub fn blocked_message_ids(
        &self,
        blocked: &HashMap<String, i64>,
        added: Option<&BTreeSet<String>>,
    ) -> Vec<String> {
        self.messages
            .iter()
            .filter_map(|message| {
                if message.outgoing || message.spam || message.trashed || message.id.is_empty() {
                    return None;
                }
                let address = sender_address(&message.sender)?;
                let since = *blocked.get(&address)?;
                let added_now = added.is_some_and(|ids| ids.contains(&message.id));
                let eligible = message
                    .internal_date_ms
                    .map_or(added_now, |date| date >= since);
                (eligible && (added.is_none() || added_now)).then(|| message.id.clone())
            })
            .collect()
    }

    pub fn sender_addresses(&self, trash_folder: bool) -> impl Iterator<Item = String> + '_ {
        self.visible_messages(trash_folder)
            .filter(|message| !message.spam && !message.trashed)
            .filter_map(|message| sender_mailbox(&message.sender))
            .map(|mailbox| mailbox.email.to_string().to_ascii_lowercase())
    }

    pub fn html(
        &self,
        appearance: Appearance,
        mode: ThreadMode,
        remote: Option<&ImageData>,
        tab: i32,
        folder: &str,
        avatars: Option<SenderAvatars<'_>>,
        focus: Option<&crate::reader::Focus>,
    ) -> String {
        let dark = appearance.dark;
        let menu_hover = crate::css_color(appearance.menu_hover);
        let trash_folder = folder == "TRASH";
        let attachments_blocked = matches!(folder, "SPAM" | "TRASH");
        let (ink, muted, panel, line, preview) = if dark {
            ("#f1ecfb", "#b7afca", "#242032", "#463d57", "#d0bde9")
        } else {
            ("#252039", "#625c74", "#fff", "#e4deec", "#554774")
        };
        let visible = self.visible_labels.as_ref().unwrap_or(&self.labels);
        let categories: String = CATEGORIES
            .into_iter()
            .filter(|(id, _)| visible.contains(*id))
            .map(|(_, name)| {
                format!(
                    r#"<span class="category">{}{name}</span>"#,
                    include_str!("../../ui/icons/lucide/layout-grid.svg")
                )
            })
            .collect();
        let mut cards = String::new();
        let empty = ImageData::new();
        let inline = self.reader_images.as_ref().unwrap_or(&empty);
        let remote = remote.unwrap_or(&empty);
        use crate::reader::Focus;
        let mut did_focus = false;
        let mut messages = self.visible_messages(trash_folder).enumerate().peekable();
        while let Some((index, message)) = messages.next() {
            use std::fmt::Write;
            let last = messages.peek().is_none();
            let (focused, open) = match focus {
                Some(Focus::Last) => (last, last),
                Some(Focus::Unread(unread)) => {
                    let unread = unread.contains(&message.id);
                    let focused = !did_focus && (unread || last);
                    (focused, unread || focused)
                }
                focus => {
                    let focused = matches!(focus, Some(Focus::Message(id)) if id == &message.id);
                    (
                        focused,
                        focused || mode == ThreadMode::All || (mode == ThreadMode::Last && last),
                    )
                }
            };
            did_focus |= focused;
            let (body_class, body) = if let Some(web) = &message.web_body {
                let srcdoc = email_preview::attribute(&web.document(inline, remote));
                (
                    "html-body",
                    format!(
                        r#"<iframe data-email title="Email message" sandbox="allow-same-origin" srcdoc="{srcdoc}"></iframe>"#
                    ),
                )
            } else {
                ("plain-body", message.body.clone())
            };
            let (full_date, compact_date) = match message.local_timestamp(&chrono::Local) {
                Some(date) => (
                    date.format("%a, %-d %b %Y %H:%M:%S").to_string(),
                    date.format("%d/%m/%y %H:%M").to_string(),
                ),
                None => message.calendar_date().map_or_else(
                    || (String::new(), String::new()),
                    |date| {
                        (
                            date.format("%a, %-d %b %Y").to_string(),
                            date.format("%d/%m/%y").to_string(),
                        )
                    },
                ),
            };
            let has_attachments = !message.attachments.is_empty();
            let can_download = has_attachments
                && !attachments_blocked
                && self.has_downloadable_attachments(&message.id);
            let action = if message.id.is_empty() {
                String::new()
            } else {
                let id = email_preview::attribute(&message.id);
                let unread = message.unread;
                let sender_action = sender_address(&message.sender)
                    .filter(|address| {
                        !message.outgoing
                            && !message.trashed
                            && avatars.is_some_and(|info| {
                                info.blocked.is_some()
                                    && !address.eq_ignore_ascii_case(info.account)
                            })
                    })
                    .and_then(|address| {
                        let blocked = avatars.is_some_and(|info| {
                            info.blocked
                                .is_some_and(|senders| senders.contains_key(&address))
                        });
                        if blocked && folder == "SPAM" && message.spam {
                            Some("unblocksender")
                        } else if !blocked {
                            Some("blocksender")
                        } else {
                            None
                        }
                    })
                    .unwrap_or("");
                format!(
                    r#"<button type="button" class="message-menu-trigger" data-message="{id}" data-sender-action="{sender_action}" data-unread="{unread}" data-has-attachments="{has_attachments}" data-can-download="{can_download}" aria-label="Message actions" aria-controls="message-menu" aria-expanded="false" title="Message actions">{}</button>"#,
                    include_str!("../../ui/icons/lucide/ellipsis.svg")
                )
            };
            let avatar = sender_avatar(&message.sender, avatars);
            let files = if !has_attachments {
                String::new()
            } else {
                let items: String = message
                    .attachments
                    .iter()
                    .map(|file| {
                        file.html(
                            &message.id,
                            attachments_blocked || message.spam || message.trashed,
                        )
                    })
                    .collect();
                let id = email_preview::attribute(&message.id);
                let all = if message.attachments.len() > 1 && can_download {
                    format!(
                        r#"<button type="button" class="attachment-download" data-message="{id}">Download all</button>"#
                    )
                } else {
                    String::new()
                };
                let count = message.attachments.len();
                let count_label = if count == 1 {
                    "1 attachment".to_owned()
                } else {
                    format!("{count} attachments")
                };
                let clip = include_str!("../../ui/icons/lucide/paperclip.svg");
                let chevron = include_str!("../../ui/icons/lucide/chevron-down.svg");
                format!(
                    r#"<div class="message-attachments"><div class="attachments-toolbar"><button type="button" class="attachments-toggle" aria-expanded="false" aria-controls="attachments-{index}">{clip}<span>{count_label}</span>{chevron}</button>{all}</div><ul class="attachments" id="attachments-{index}" aria-label="Attachments" hidden>{items}</ul></div>"#
                )
            };
            let _ = write!(
                cards,
                r#"<details{}{anchor}><summary>{avatar}<span class="message-heading"><strong>{}</strong><small class="timestamp" title="{date_title}"><span class="timestamp-full">{full_date}</span><span class="timestamp-compact">{compact_date}</span></small></span><span class="collapsed-preview">{}</span>{action}</summary>{files}<section class="{body_class}">{body}</section></details>"#,
                if open { " open" } else { "" },
                escape(&message.sender),
                escape(&message.preview),
                date_title = email_preview::attribute(&full_date),
                anchor = if focused {
                    " id=\"notification-message\""
                } else {
                    ""
                }
            );
        }
        let policy = email_preview::READER_POLICY;
        let script = email_preview::RESIZE_SCRIPT;
        let thread_id = email_preview::attribute(&self.id);
        let reply_icon = include_str!("../../ui/icons/lucide/reply.svg");
        let forward_icon = include_str!("../../ui/icons/lucide/forward.svg");
        let mail_icon = include_str!("../../ui/icons/lucide/mail.svg");
        let (delete_label, delete_icon) = if trash_folder {
            (
                "Restore from Trash",
                include_str!("../../ui/icons/lucide/undo-2.svg"),
            )
        } else {
            (
                "Delete this",
                include_str!("../../ui/icons/lucide/trash.svg"),
            )
        };
        let delete_class = if trash_folder { "" } else { "destructive" };
        format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="{policy}">
<style>
{font_face}
html{{--menu-hover:{menu_hover};background:{panel};color:{ink};color-scheme:{scheme};font:15px/1.55 "Google Sans Flex",system-ui}}
body{{margin:0;padding:24px clamp(18px,4vw,38px) 40px;overflow-wrap:anywhere}}
h1{{font-size:22px;line-height:1.2;margin:0 0 18px}}
details{{border:1px solid {line};border-radius:9px;margin-bottom:9px;overflow:hidden}}
summary{{position:relative;display:grid;grid-template-columns:12px 26px minmax(0,1fr);column-gap:7px;cursor:pointer;padding:12px;list-style:none}}
summary::-webkit-details-marker{{display:none}}
summary::before{{content:"";width:6px;height:6px;justify-self:center;margin-top:8px;border:solid currentColor;border-width:0 1.5px 1.5px 0;transform:rotate(-45deg)}}
details[open] summary::before{{transform:rotate(45deg)}}
.timestamp{{display:block;color:{muted}}}
details[open] .timestamp-compact,details:not([open]) .timestamp-full{{display:none}}
details:not([open]) .message-heading{{display:flex;align-items:baseline;justify-content:space-between;gap:12px}}
details:not([open]) .message-heading strong,.collapsed-preview,.timestamp{{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}
details:not([open]) .timestamp{{flex:none;max-width:65%;text-align:right}}
.collapsed-preview{{grid-column:3;padding-top:6px;color:{preview}}}
details[open] .collapsed-preview,details:not([open]) .message-menu-trigger{{display:none}}
details[open] summary:has(.message-menu-trigger){{padding-right:48px}}
.message-menu-trigger{{position:absolute;right:12px;top:10px;width:30px;height:30px;display:grid;place-items:center;padding:0;border:0;border-radius:7px;background:transparent;color:{muted};cursor:pointer}}
.message-menu-trigger:hover,.message-menu-trigger:focus-visible{{color:{ink};background:var(--menu-hover)}}
.message-menu-trigger svg{{width:16px;height:16px;pointer-events:none}}
{menu_style}
#message-menu button[hidden]{{display:none}}
#message-menu,#link-menu{{position:fixed;inset:auto;--menu-line:{line};--menu-panel:{panel};--menu-ink:{ink};max-width:calc(100vw - 12px)}}
 .sender-avatar{{width:26px;height:26px;display:grid;place-items:center;border-radius:50%;overflow:hidden;background:{line};color:{ink};font-size:10px;font-weight:650}}
.sender-avatar img{{width:100%;height:100%;object-fit:cover}}
.sender-avatar.domain-avatar,.sender-avatar.google-avatar{{background:#fff}}
.sender-avatar.domain-avatar img,.sender-avatar.google-avatar img{{width:16px;height:16px;object-fit:contain}}
.message-attachments{{border-top:1px solid {line};padding:4px 12px;font-size:13px}}
.attachments-toolbar{{display:flex;align-items:center;justify-content:space-between;gap:8px}}
.attachments-toggle{{display:inline-flex;align-items:center;gap:6px;min-height:28px;padding:3px 6px;color:{ink};font:inherit;background:transparent;border:0;border-radius:6px;cursor:pointer}}
.attachments-toggle svg{{width:14px;height:14px;flex:none;color:{muted}}}
.attachments-toggle[aria-expanded="true"] svg:last-child{{transform:rotate(180deg)}}
.attachments-toggle:hover,.attachments-toggle:focus-visible{{background:var(--menu-hover)}}
.attachments{{list-style:none;margin:2px 0 0;padding:0}}
.attachments li{{display:flex;align-items:center;gap:8px;min-height:32px}}
.attachment-name{{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}
.attachments small,.attachment-blocked{{color:{muted}}}
.attachment-download{{color:{ink};background:{panel};border:1px solid {line};border-radius:6px;padding:4px 8px;cursor:pointer}}
.attachment-download:hover,.attachment-download:focus-visible{{background:{line}}}
.category{{display:inline-flex;align-items:center;gap:4px;vertical-align:middle;margin-left:8px;padding:3px 6px;border:1px solid {line};border-radius:6px;color:{muted};font-size:11px;font-weight:500;white-space:nowrap}}
.category svg{{width:12px;height:12px}}
section{{border-top:1px solid {line};padding:12px}}
.plain-body{{font-size:13px}}
.plain-body p,.plain-body pre{{margin:0}}
pre{{font:inherit;white-space:pre-wrap}}
.html-body iframe{{display:block;width:100%;min-height:36px;border:0;background:#fff}}
table{{max-width:100%}}section>img{{display:none}}
</style></head>
<body data-tab="{tab}" data-thread="{thread_id}" data-trash="{trash_folder}"><h1>{}{categories}</h1>{cards}
<div id="message-menu" class="mail-menu" popover="auto" aria-label="Message actions">
<button type="button" data-action="reply">{reply_icon}Reply from here</button>
<button type="button" data-action="read">{mail_icon}<span></span></button>
<button type="button" data-action="forward">{forward_icon}Forward from here</button>
<button type="button" data-action="download-attachments" hidden><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v12m-5-5 5 5 5-5M5 16v4h14v-4"/></svg>Download all attachments</button>
<button type="button" data-sender-command data-action="blocksender" hidden>{block_icon}<span></span></button>
<button type="button" data-action="delete" class="{delete_class}">{delete_icon}{delete_label}</button>
</div>
<div id="link-menu" class="mail-menu" popover="manual" role="menu" aria-label="Link actions">
<button type="button" role="menuitem" data-link-action="open">{open_link_icon}Open in Browser</button>
<button type="button" role="menuitem" data-link-action="copy">{copy_link_icon}Copy Link</button>
<button type="button" role="menuitem" data-link-action="share">{share_link_icon}Share…</button>
</div>
<script nonce="grapemail-reader">
{link_menu_script}
{script}
{message_menu_script}
const notificationMessage = document.getElementById("notification-message");
if (notificationMessage) {{
    window.addEventListener("load", () => requestAnimationFrame(() => requestAnimationFrame(() => {{
        notificationMessage.scrollIntoView({{ block: "start" }});
    }})), {{ once: true }});
}}
</script></body></html>"#,
            escape(&self.subject),
            font_face = crate::ui_font::FACE,
            menu_style = include_str!("../../ui/mail-menu.css"),
            link_menu_script = include_str!("../../ui/link-menu.js"),
            open_link_icon = include_str!("../../ui/icons/lucide/arrow-up-right.svg"),
            copy_link_icon = include_str!("../../ui/icons/lucide/copy.svg"),
            share_link_icon = include_str!("../../ui/icons/lucide/share.svg"),
            scheme = if dark { "dark" } else { "light" },
            block_icon = include_str!("../../ui/icons/lucide/ban.svg"),
            message_menu_script = include_str!("../../ui/message-menu.js")
        )
    }
}

#[derive(Clone, Copy)]
pub struct SenderAvatars<'a> {
    pub account: &'a str,
    pub images: &'a ImageData,
    pub blocked: Option<&'a HashMap<String, i64>>,
}

fn sender_address(sender: &str) -> Option<String> {
    sender_mailbox(sender).map(|mailbox| mailbox.email.to_string().to_ascii_lowercase())
}

fn sender_mailbox(sender: &str) -> Option<Mailbox> {
    sender.trim().parse().ok()
}

fn sender_avatar(sender: &str, avatars: Option<SenderAvatars<'_>>) -> String {
    use std::sync::LazyLock;

    static GOOGLE_LOGO: LazyLock<String> = LazyLock::new(|| {
        let logo = include_bytes!("../../ui/icons/google-avatar.png");
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(logo)
        )
    });
    let mailbox = sender_mailbox(sender);
    if let Some(mailbox) = &mailbox {
        let address = mailbox.email.to_string().to_ascii_lowercase();
        let own = avatars.is_some_and(|avatars| avatars.account.eq_ignore_ascii_case(&address));
        let avatar = if !own && mailbox.email.domain().eq_ignore_ascii_case("gmail.com") {
            Some((GOOGLE_LOGO.as_str(), " google-avatar"))
        } else {
            avatars.and_then(|avatars| {
                if own {
                    avatars.images.get(&address).map(|data| (data.as_str(), ""))
                } else {
                    let domain = super::avatars::favicon_domain(&address)?;
                    avatars
                        .images
                        .get(&domain)
                        .map(|data| (data.as_str(), " domain-avatar"))
                }
            })
        };
        if let Some((image, class)) = avatar {
            let image = email_preview::attribute(image);
            return format!(
                r#"<span class="sender-avatar{class}" aria-hidden="true"><img src="{image}" alt=""></span>"#
            );
        }
    }
    let name = mailbox
        .as_ref()
        .and_then(|mailbox| mailbox.name.as_deref())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| sender.split('@').next().unwrap_or(sender));
    let initials: String = name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    let initials = if initials.is_empty() { "?" } else { &initials };
    format!(r#"<span class="sender-avatar" aria-hidden="true">{initials}</span>"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_targets_only_future_incoming_messages_from_the_exact_sender() {
        let message = |id: &str, sender: &str, date: i64, outgoing: bool| {
            serde_json::json!({
                "id": id, "sender": sender, "date": "", "preview": "", "body": "",
                "internal_date_ms": date, "outgoing": outgoing,
            })
        };
        let thread: CachedThread = serde_json::from_value(serde_json::json!({
            "id": "thread", "subject": "Conversation", "sender": "", "preview": "", "unread": true,
            "latest_ms": 200, "labels": ["INBOX", "CATEGORY_SOCIAL"],
            "messages": [
                message("matching", "Example <SENDER@example.test>", 200, false),
                message("other", "Another <other@example.test>", 200, false),
                message("old", "sender@example.test", 50, false),
                message("sent", "sender@example.test", 200, true),
            ],
        }))
        .unwrap();
        let blocked = HashMap::from([("sender@example.test".into(), 100)]);
        assert_eq!(thread.blocked_message_ids(&blocked, None), ["matching"]);
        let added = BTreeSet::from(["other".to_owned(), "sent".to_owned()]);
        assert!(
            thread
                .blocked_message_ids(&blocked, Some(&added))
                .is_empty()
        );
        let html = thread.html(
            Appearance::default(),
            ThreadMode::All,
            None,
            4,
            "INBOX",
            None,
            None,
        );
        assert!(html.contains(r#"<span class="category">"#) && html.contains("Social</span>"));
    }

    #[test]
    fn mail_timestamps_use_the_local_day_and_accept_cached_dates() {
        let thread: CachedThread = serde_json::from_value(serde_json::json!({
            "id": "thread", "subject": "Subject", "sender": "Sender",
            "preview": "", "unread": false, "latest_ms": 0,
            "messages": [
                {"sender": "Sender", "date": "Mon, 7 Dec 2026 01:57:36 +0700", "preview": "", "body": ""}
            ]
        }))
        .unwrap();
        let message = &thread.messages[0];
        let negative_offset = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        let date = message.local_timestamp(&negative_offset).unwrap();
        assert_eq!(date.to_string(), "2026-12-06 13:57:36");

        let local = message.local_timestamp(&chrono::Local).unwrap();
        assert_eq!(
            thread.date_label(local.date(), false),
            local.format("%H:%M").to_string()
        );
        assert_eq!(
            thread.date_label(local.date().succ_opt().unwrap(), false),
            local.format("%d %b").to_string()
        );

        let mut cached = message.clone();
        cached.date = "Mon, 7 Dec 2026".into();
        assert_eq!(
            cached.calendar_date().unwrap().format("%d %b").to_string(),
            "07 Dec"
        );
        cached.internal_date_ms = Some(
            date.and_local_timezone(negative_offset)
                .unwrap()
                .timestamp_millis(),
        );
        assert_eq!(cached.local_timestamp(&negative_offset), Some(date));
    }

    #[test]
    fn received_files_and_sender_avatars_render_with_the_download_policy() {
        let fixture: Message = serde_json::from_value(serde_json::json!({
            "id": "msg",
            "labelIds": ["INBOX"],
            "payload": {
                "headers": [{"name": "From", "value": "Ada Lovelace <ada@example.test>"}],
                "parts": [
                    {"partId": "1", "filename": "report.pdf", "mimeType": "application/pdf", "body": {"size": 12000, "attachmentId": "external"}},
                    {"partId": "2", "filename": "unsafe.EXE", "mimeType": "application/octet-stream", "body": {"size": 6, "data": "YWJjZGVm"}},
                    {"partId": "3", "filename": "inline.png", "mimeType": "image/png", "headers": [{"name": "Content-ID", "value": "<picture>"}], "body": {"size": 7, "attachmentId": "inline"}}
                ]
            }
        })).unwrap();
        let thread = build_thread("thread".into(), vec![fixture]).unwrap();
        assert_eq!(thread.attachment_name("msg", "1"), Some("report.pdf"));
        assert!(thread.attachment_name("msg", "2").is_none());
        assert_eq!(
            thread.sender_addresses(false).collect::<Vec<_>>(),
            ["ada@example.test"]
        );
        let appearance = Appearance {
            menu_hover: slint::Color::from_rgb_u8(221, 239, 225),
            ..Appearance::default()
        };
        let archive = thread.html(appearance, ThreadMode::All, None, 4, "ARCHIVE", None, None);
        assert!(archive.contains("--menu-hover:#ddefe1"));
        assert!(archive.contains(r#"data-attachment="1""#));
        assert!(archive.contains(">Download all</button>"));
        assert!(archive.contains(r#"data-has-attachments="true" data-can-download="true""#));
        let download_action = archive
            .find(r#"data-action="download-attachments""#)
            .unwrap();
        let delete_action = archive.find(r#"data-action="delete""#).unwrap();
        assert!(download_action < delete_action);
        let header = archive.find("</summary>").unwrap();
        let attachment_row = archive.find("<div class=\"message-attachments\">").unwrap();
        let body = archive.find("<section").unwrap();
        assert!(header < attachment_row && attachment_row < body);
        assert!(archive.contains(r#"id="attachments-0" aria-label="Attachments" hidden"#));
        assert!(!archive.contains(r#"data-attachment="2""#) && !archive.contains("inline.png"));
        assert!(archive.contains(r#"aria-hidden="true">AL</span>"#));
        let spam = thread.html(
            Appearance::default(),
            ThreadMode::All,
            None,
            4,
            "SPAM",
            None,
            None,
        );
        assert!(spam.contains("report.pdf") && !spam.contains(r#"data-attachment="1""#));
        assert!(!spam.contains(">Download all</button>"));
        assert!(spam.contains(r#"data-has-attachments="true" data-can-download="false""#));
        let mut single = thread.clone();
        single.messages[0].attachments.truncate(1);
        let single = single.html(appearance, ThreadMode::All, None, 4, "INBOX", None, None);
        assert!(single.contains(r#"data-has-attachments="true" data-can-download="true""#));
        assert!(!single.contains(">Download all</button>"));
        let photo = HashMap::from([(
            "ada@example.test".into(),
            "data:image/png;base64,fixture".into(),
        )]);
        let with_photo = thread.html(
            Appearance::default(),
            ThreadMode::All,
            None,
            4,
            "INBOX",
            Some(SenderAvatars {
                account: "ada@example.test",
                images: &photo,
                blocked: None,
            }),
            None,
        );
        assert!(with_photo.contains(r#"<img src="data:image/png;base64,fixture" alt="">"#));
    }

    #[test]
    fn avatar_prefers_my_photo_and_uses_domain_fallbacks_for_other_senders() {
        let images = ImageData::from([
            (
                "me@gmail.com".into(),
                "data:image/png;base64,own-photo".into(),
            ),
            (
                "example.test".into(),
                "data:image/x-icon;base64,company-favicon".into(),
            ),
        ]);
        let avatars = Some(SenderAvatars {
            account: "me@gmail.com",
            images: &images,
            blocked: None,
        });
        assert!(sender_avatar("Me <ME@gmail.com>", avatars).contains("own-photo"));
        let google = sender_avatar("contact@GMAIL.com", avatars);
        assert!(google.contains("google-avatar"));
        let company = sender_avatar("Alex <alex@news.example.test>", avatars);
        assert!(company.contains("domain-avatar") && company.contains("company-favicon"));
        let own_company = Some(SenderAvatars {
            account: "alex@news.example.test",
            images: &images,
            blocked: None,
        });
        assert!(
            sender_avatar("Alex Rivera <alex@news.example.test>", own_company)
                .contains(">AR</span>")
        );
        let empty = ImageData::new();
        let own_without_photo = Some(SenderAvatars {
            account: "me@gmail.com",
            images: &empty,
            blocked: None,
        });
        assert!(
            sender_avatar("My Account <me@gmail.com>", own_without_photo).contains(">MA</span>")
        );
    }

    #[test]
    fn clicking_a_thread_opens_the_unread_messages_or_the_last_message() {
        let messages = [false, true, false, true, false]
            .into_iter()
            .enumerate()
            .map(|(index, unread)| {
                let labels = if unread {
                    vec!["INBOX", "UNREAD"]
                } else {
                    vec!["INBOX"]
                };
                serde_json::from_value(serde_json::json!({
                    "id": index.to_string(), "internalDate": index.to_string(), "labelIds": labels
                }))
                .unwrap()
            })
            .collect();
        let mut thread = build_thread("conversation".into(), messages).unwrap();
        let focus = thread.click_focus(false);
        for message in &mut thread.messages {
            message.unread = false;
        }
        let cards = |focus| {
            let html = thread.html(
                Appearance::default(),
                ThreadMode::All,
                None,
                4,
                "INBOX",
                None,
                Some(focus),
            );
            html.split("<details")
                .skip(1)
                .map(|card| card.split_once('>').unwrap().0.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            cards(&focus),
            ["", " open id=\"notification-message\"", "", " open", ""]
        );
        assert_eq!(
            cards(&thread.click_focus(false)),
            ["", "", "", "", " open id=\"notification-message\""]
        );
    }

    #[test]
    fn new_mail_counts_only_added_unread_inbox_messages() {
        let added = [
            "reply", "reply", "another", "read", "archive", "sent", "spam", "trash", "draft",
        ]
        .map(|id| serde_json::json!({"message": {"id": id, "threadId": "thread"}}));
        let history: History = serde_json::from_value(serde_json::json!({
            "messagesAdded": added,
            "labelsAdded": [{"message": {"id": "existing", "threadId": "thread"}}]
        }))
        .unwrap();
        let messages = [
            ("existing", &["INBOX", "UNREAD"][..]),
            ("reply", &["INBOX", "UNREAD"]),
            ("another", &["INBOX", "UNREAD"]),
            ("read", &["INBOX"]),
            ("archive", &["UNREAD"]),
            ("sent", &["INBOX", "UNREAD", "SENT"]),
            ("spam", &["INBOX", "UNREAD", "SPAM"]),
            ("trash", &["INBOX", "UNREAD", "TRASH"]),
            ("draft", &["INBOX", "UNREAD", "DRAFT"]),
        ]
        .into_iter()
        .map(|(id, labels)| {
            serde_json::from_value(serde_json::json!({
                "id": id, "labelIds": labels, "snippet": format!("Preview for {id}"),
                "payload": {"headers": [
                    {"name": "From", "value": "Ada Lovelace <ada@example.test>"},
                    {"name": "Subject", "value": format!("Subject for {id}")}
                ]}
            }))
            .unwrap()
        })
        .collect();
        let changes = HistoryChanges {
            cursor: "42".into(),
            threads: vec![("thread".into(), build_thread("thread".into(), messages))],
            added: history
                .messages_added
                .into_iter()
                .filter_map(|change| change.message.id)
                .collect(),
        };
        let banners = changes.new_unread_inbox_messages("account@example.test");
        assert_eq!(banners.len(), 2);
        assert_eq!(banners[0].target.email, "account@example.test");
        assert_eq!(banners[0].target.thread, "thread");
        assert_eq!(banners[0].target.message, "reply");
        assert_eq!(banners[0].sender, "Ada Lovelace");
        assert_eq!(banners[0].subject, "Subject for reply");
        assert_eq!(banners[0].preview, "Preview for reply");
        assert_eq!(banners[1].target.message, "another");
    }

    #[test]
    fn trash_and_restore_send_empty_posts_with_an_explicit_length() {
        let http = Client::new();
        let gmail = Gmail {
            http: &http,
            access: "fixture",
        };
        for (message, restore, path) in [
            (None, false, "/threads/thread/trash"),
            (None, true, "/threads/thread/untrash"),
            (Some("message"), false, "/messages/message/trash"),
            (Some("message"), true, "/messages/message/untrash"),
        ] {
            let request = gmail
                .trash_request("thread", message, restore)
                .build()
                .unwrap();
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(request.url().as_str(), format!("{BASE}{path}"));
            assert_eq!(request.headers()[reqwest::header::CONTENT_LENGTH], "0");
            assert!(request.body().is_none());
        }
    }

    #[test]
    fn restoring_from_trash_targets_only_eligible_messages_in_the_selection() {
        let source = || -> ThreadEnvelope {
            serde_json::from_value(serde_json::json!({"messages": [
                {"id": "incoming", "labelIds": ["TRASH", "UNREAD"]},
                {"id": "another", "labelIds": ["TRASH"]},
                {"id": "to-self", "labelIds": ["TRASH", "SENT", "INBOX"]},
                {"id": "archived-reply", "labelIds": ["Label_1"]},
                {"id": "sent", "labelIds": ["TRASH", "SENT"]},
                {"id": "draft", "labelIds": ["TRASH", "DRAFT"]},
                {"id": "spam", "labelIds": ["TRASH", "SPAM"]}
            ]}))
            .unwrap()
        };
        assert_eq!(
            source().inbox_restore_ids(None),
            ["incoming", "another", "to-self"]
        );
        assert_eq!(source().inbox_restore_ids(Some("another")), ["another"]);
        assert!(source().inbox_restore_ids(Some("sent")).is_empty());
        assert!(
            source()
                .inbox_restore_ids(Some("archived-reply"))
                .is_empty()
        );
    }

    #[test]
    fn reader_separates_trashed_messages_from_the_rest_of_a_thread() {
        let message = |id: &str, date: &str, labels: &[&str]| {
            serde_json::from_value::<Message>(serde_json::json!({
                "id": id, "snippet": id, "internalDate": date, "labelIds": labels
            }))
            .unwrap()
        };
        let thread = build_thread(
            "thread".into(),
            vec![
                message("inbox-message", "10", &["INBOX"]),
                message("trashed-message", "20", &["TRASH"]),
            ],
        )
        .unwrap();
        assert_eq!(thread.preview, "inbox-message");
        assert!(thread.in_folder("INBOX") && thread.in_folder("TRASH"));
        assert!(thread.has_message("inbox-message", false));
        assert!(!thread.has_message("trashed-message", false));
        assert!(!thread.has_message("inbox-message", true));
        assert!(thread.has_message("trashed-message", true));

        let inbox = thread.html(
            Appearance::default(),
            ThreadMode::Last,
            None,
            4,
            "INBOX",
            None,
            None,
        );
        assert!(inbox.contains(r#"data-message="inbox-message""#));
        assert!(inbox.contains("Delete this"));
        assert!(inbox.contains("Reply from here") && inbox.contains("Forward from here"));
        assert!(!inbox.contains("trashed-message"));
        let trash = thread.html(
            Appearance::default(),
            ThreadMode::Last,
            None,
            4,
            "TRASH",
            None,
            None,
        );
        assert!(trash.contains(r#"data-message="trashed-message""#));
        assert!(trash.contains("Restore from Trash"));
        assert!(!trash.contains("inbox-message"));
    }

    #[test]
    fn folders_keep_archived_and_trashed_threads_distinct() {
        let fixture = |labels: &[&str]| -> Message {
            serde_json::from_value(serde_json::json!({ "labelIds": labels })).unwrap()
        };
        let archived = build_thread("a".into(), vec![fixture(&["UNREAD", "Label_1"])]).unwrap();
        assert!(archived.in_folder("ARCHIVE") && archived.in_folder("Label_1") && archived.unread);
        assert!(!archived.in_folder("INBOX"));
        let trash = build_thread("b".into(), vec![fixture(&["TRASH", "Label_1"])]).unwrap();
        assert!(trash.in_folder("TRASH"));
        assert!(!trash.in_folder("ALL_MAIL") && !trash.in_folder("Label_1"));
        let mixed =
            build_thread("c".into(), vec![fixture(&["TRASH"]), fixture(&["INBOX"])]).unwrap();
        assert!(mixed.in_folder("TRASH") && mixed.in_folder("INBOX"));
    }

    fn conversation_message() -> Message {
        serde_json::from_value(serde_json::json!({
            "id": "source-message", "snippet": "Fallback",
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [
                    {"name": "From", "value": "sender@example.test"},
                    {"name": "Reply-To", "value": "team@example.test"},
                    {"name": "To", "value": "me@example.test, other@example.test"},
                    {"name": "Cc", "value": "other@example.test, copied@example.test, ME@example.test"},
                    {"name": "Subject", "value": "Original"},
                    {"name": "Message-ID", "value": "<parent@example.test>"},
                    {"name": "References", "value": "<root@example.test>"}
                ],
                "parts": [
                    { "mimeType": "text/html", "body": { "data": URL_SAFE_NO_PAD.encode("<p>Hello <strong>there</strong>.</p>") } },
                    { "mimeType": "text/plain", "filename": "notes.txt", "body": { "attachmentId": "file" } }
                ]
            }
        })).unwrap()
    }

    #[test]
    fn reply_all_keeps_thread_headers_and_removes_self_and_duplicates() {
        let reply = prepare_outgoing(
            "me@example.test",
            "thread-7",
            ComposeMode::ReplyAll,
            conversation_message(),
        )
        .unwrap();
        assert_eq!(reply.subject, "Re: Original");
        assert_eq!(reply.to, "team@example.test, other@example.test");
        assert_eq!(reply.cc, "copied@example.test");
        assert!(
            matches!(&reply.context, MailContext::Reply { thread_id, .. } if thread_id == "thread-7")
        );
        let wire = String::from_utf8(reply.rfc822("me@example.test", Vec::new()).unwrap()).unwrap();
        assert!(wire.contains("In-Reply-To: <parent@example.test>"));
        assert!(wire.contains("References: <root@example.test> <parent@example.test>"));
        let direct = prepare_outgoing(
            "me@example.test",
            "thread-7",
            ComposeMode::Reply,
            conversation_message(),
        )
        .unwrap();
        assert_eq!(direct.to, "team@example.test");
        assert!(direct.cc.is_empty());
    }

    #[test]
    fn forward_includes_the_source_text_and_files_in_a_new_message() {
        let mut forward = prepare_outgoing(
            "me@example.test",
            "thread-7",
            ComposeMode::Forward,
            conversation_message(),
        )
        .unwrap();
        assert!(forward.to.is_empty());
        assert_eq!(forward.subject, "Fwd: Original");
        assert!(forward.body.contains("Hello there."));
        assert!(
            matches!(&forward.context, MailContext::Forward { message_id, attachments: 1 } if message_id == "source-message")
        );
        forward.to = "recipient@example.test".into();
        let file = Attachment::new("notes.txt".into())
            .body(b"Original file".to_vec(), ContentType::TEXT_PLAIN);
        let wire =
            String::from_utf8(forward.rfc822("me@example.test", vec![file]).unwrap()).unwrap();
        assert!(wire.contains("multipart/mixed"));
        assert!(wire.contains("notes.txt"));
        assert!(!wire.contains("In-Reply-To:"));
    }

    #[test]
    fn sends_colored_text_and_inline_images_with_a_plain_text_alternative() {
        let html = "<div dir='rtl' style='text-align:right;color:#2b5588;position:fixed'>Hello</div>
            <img alt='Pixel' src='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNYLWQCAAJdAPKFMXapAAAAAElFTkSuQmCC'>
            <a href='data:text/html,example'>Untrusted</a><img src='https://example.test/remote.png'>";
        let (clean, parts) = clean_composer_html(html);
        assert!(
            clean.contains("text-align:right") && clean.contains("color:#2b5588"),
            "{clean}"
        );
        assert!(clean.contains("cid:grapemail-image-1@grapemail"), "{clean}");
        assert!(
            !clean.contains("position")
                && !clean.contains("data:")
                && !clean.contains("remote.png")
        );
        assert_eq!(parts.len(), 1);
        let mut draft = Outgoing {
            to: "recipient@example.test".into(),
            body: "Hello".into(),
            html: Some(html.into()),
            ..Outgoing::default()
        };
        let wire = String::from_utf8(draft.rfc822("me@example.test", Vec::new()).unwrap()).unwrap();
        assert!(
            wire.contains("multipart/related")
                && wire.contains("text/plain")
                && wire.contains("image/png")
        );
        draft.plain_mode = true;
        let wire = String::from_utf8(draft.rfc822("me@example.test", Vec::new()).unwrap()).unwrap();
        assert!(
            wire.contains("Hello") && !wire.contains("text/html") && !wire.contains("image/png")
        );
    }

    #[test]
    fn rich_body_with_attachment_has_text_fallback_and_gmail_thread_metadata() {
        let draft = Outgoing {
            to: "recipient@example.test".into(),
            subject: "Formatting and attachment".into(),
            body: "Hello world.".into(),
            html: Some("<p><b>Hello</b> <a href='https://example.test/'>world</a>.</p><img src='https://example.test/tracker'><script>alert(1)</script>".into()),
            ..Outgoing::default()
        };
        let file = FileAttachment {
            name: "notes.txt".into(),
            mime: "text/plain".into(),
            bytes: std::sync::Arc::from(&b"Attachment contents"[..]),
        };
        let message = draft
            .rfc822("sender@example.test", vec![file_part(&file)])
            .unwrap();
        let message_text = String::from_utf8_lossy(&message);
        assert!(message_text.contains("multipart/mixed"));
        assert!(message_text.contains("multipart/alternative"));
        assert!(message_text.contains("text/plain"));
        assert!(message_text.contains("text/html"));
        assert!(message_text.contains("Hello world."));
        assert!(message_text.contains("<b>Hello</b>"));
        assert!(message_text.contains("notes.txt"));
        assert!(!message_text.contains("tracker") && !message_text.contains("alert"));
        let upload = upload_body(&message, Some("thread-123"), "test-boundary");
        let request = String::from_utf8_lossy(&upload);
        assert!(
            request.starts_with("--test-boundary\r\nContent-Type: application/json; charset=UTF-8")
        );
        assert!(request.contains(r#"{"threadId":"thread-123"}"#));
        assert!(request.contains("Content-Type: message/rfc822\r\n\r\n"));
        assert!(request.ends_with("\r\n--test-boundary--\r\n"));
        assert!(
            clean_composer_html("<a href='javascript:alert(1)'>bad</a>")
                .0
                .contains("<a")
        );
        assert!(
            !clean_composer_html("<a href='javascript:alert(1)'>bad</a>")
                .0
                .contains("javascript:")
        );
    }

    #[test]
    fn gmail_submission_keeps_blind_recipients_in_their_own_header() {
        let mut draft = Outgoing {
            to: "visible@example.test".into(),
            cc: "copied@example.test".into(),
            bcc: "first@example.test, second@example.test".into(),
            ..Outgoing::default()
        };
        let mime =
            String::from_utf8(draft.rfc822("sender@example.test", Vec::new()).unwrap()).unwrap();
        assert!(mime.contains("To: visible@example.test\r\n"));
        assert!(mime.contains("Cc: copied@example.test\r\n"));
        assert!(mime.contains("Bcc: first@example.test, second@example.test\r\n"));

        draft.to.clear();
        draft.cc.clear();
        let mime =
            String::from_utf8(draft.rfc822("sender@example.test", Vec::new()).unwrap()).unwrap();
        assert!(mime.contains("Bcc: first@example.test, second@example.test\r\n"));
        assert!(!mime.contains("\r\nTo:") && !mime.contains("\r\nCc:"));

        draft.bcc = "first@example.test\r\nTo: unexpected@example.test".into();
        assert!(draft.rfc822("sender@example.test", Vec::new()).is_err());
        draft.bcc.clear();
        assert!(draft.rfc822("sender@example.test", Vec::new()).is_err());
    }

    #[test]
    fn outgoing_message_is_addressed_and_base64url_encoded() {
        let mut outgoing = Outgoing {
            to: "Alice <alice@example.test>, bob@example.test".into(),
            subject: "Meeting notes".into(),
            body: "Hello from GrapeMail.".into(),
            ..Outgoing::default()
        };
        let message =
            String::from_utf8(outgoing.rfc822("sender@example.test", Vec::new()).unwrap()).unwrap();
        assert!(message.contains("From: sender@example.test"));
        assert!(
            message.contains("Alice <alice@example.test>") && message.contains("bob@example.test")
        );
        assert!(message.contains("Subject: Meeting notes"));
        assert!(message.contains("\r\n\r\nHello from GrapeMail."));
        outgoing.subject = "Subject\r\nBcc: injected@example.test".into();
        assert!(outgoing.rfc822("sender@example.test", Vec::new()).is_err());
    }

    #[test]
    fn cached_inbox_html_cannot_load_remote_content() {
        let data = URL_SAFE_NO_PAD.encode("<p>Hello</p><script>alert(1)</script><img src='https://example.test/pixel' onload='alert(1)'>");
        let mail: ThreadEnvelope = serde_json::from_value(serde_json::json!({
            "messages": [{"labelIds":["INBOX","UNREAD"], "internalDate":"150", "payload":{"mimeType":"text/html",
                "headers":[{"name":"Subject","value":"<receipt>"}], "body":{"data":data}}}]
        })).unwrap();
        let thread = build_thread("thread-1".into(), mail.messages).unwrap();
        assert!(thread.unread);
        let html = thread.html(
            Appearance::default(),
            ThreadMode::Last,
            None,
            4,
            "INBOX",
            None,
            None,
        );
        assert!(html.contains("&lt;p&gt;Hello&lt;/p&gt;"));
        assert!(html.contains("&lt;receipt&gt;"));
        assert!(
            !html.contains("example.test")
                && !html.contains("alert(1)")
                && !html.contains("onload")
        );
        assert!(build_thread("gone".into(), vec![]).is_none());
    }
}
