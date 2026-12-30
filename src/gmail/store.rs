use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::api::{CachedThread, Label};
use crate::NotificationSound;

#[derive(Clone, PartialEq)]
pub struct Identity {
    pub email: String,
    pub name: String,
    pub client_id: String,
    pub cursor: String,
}

#[derive(Default, PartialEq)]
pub struct AccountDetails {
    pub nickname: Option<String>,
    pub last_sync: Option<i64>,
    pub notification_sound: NotificationSound,
}

#[derive(PartialEq)]
pub struct Snooze {
    pub until: i64,
    pub resumed_at: Option<i64>,
}

#[derive(PartialEq)]
pub struct Snapshot {
    pub email: String,
    pub name: String,
    pub threads: Vec<CachedThread>,
    pub labels: Vec<Label>,
    pub snoozes: HashMap<String, Snooze>,
    pub blocked_senders: HashMap<String, i64>,
    pub details: AccountDetails,
}

impl Snapshot {
    pub fn inbox_unread_count(&self) -> i32 {
        self.labels
            .iter()
            .find(|label| label.id == "INBOX")
            .and_then(|label| label.threads_unread)
            .filter(|count| *count >= 0)
            .unwrap_or_else(|| {
                self.threads
                    .iter()
                    .filter(|thread| thread.unread_in_inbox())
                    .count()
                    .min(i32::MAX as usize) as i32
            })
    }
}

pub struct Store {
    db: Connection,
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS gmail_accounts (
                email TEXT PRIMARY KEY COLLATE NOCASE NOT NULL,
                name TEXT NOT NULL, client_id TEXT NOT NULL, cursor TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS gmail_threads (
                email TEXT COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                id TEXT NOT NULL, latest_ms INTEGER NOT NULL, payload TEXT NOT NULL,
                PRIMARY KEY(email, id)
             );
             CREATE TABLE IF NOT EXISTS gmail_labels (
                email TEXT PRIMARY KEY COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS gmail_profile_photos (
                email TEXT PRIMARY KEY COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                data TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS gmail_favicons (
                domain TEXT PRIMARY KEY NOT NULL,
                data TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS gmail_account_details (
                email TEXT PRIMARY KEY COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                nickname TEXT, last_sync INTEGER, notifications INTEGER NOT NULL DEFAULT 0,
                notification_sound TEXT
             );
             CREATE TABLE IF NOT EXISTS gmail_blocked_senders (
                email TEXT COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                sender TEXT NOT NULL, since_ms INTEGER NOT NULL, PRIMARY KEY(email, sender)
             );
             CREATE TABLE IF NOT EXISTS gmail_snoozes (
                email TEXT COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                id TEXT NOT NULL, until_ms INTEGER NOT NULL, resumed_ms INTEGER,
                known_messages TEXT NOT NULL, PRIMARY KEY(email, id)
             );
             CREATE INDEX IF NOT EXISTS gmail_snooze_due ON gmail_snoozes(until_ms) WHERE resumed_ms IS NULL;
             CREATE INDEX IF NOT EXISTS gmail_account_latest ON gmail_threads(email, latest_ms DESC, id DESC);",
        )?;
        let has_notifications: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('gmail_account_details') WHERE name='notifications')",
            [],
            |row| row.get(0),
        )?;
        if !has_notifications {
            tx.execute_batch(
                "ALTER TABLE gmail_account_details ADD COLUMN notifications INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        let has_notification_sound: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('gmail_account_details') WHERE name='notification_sound')",
            [],
            |row| row.get(0),
        )?;
        if !has_notification_sound {
            tx.execute_batch(
                "ALTER TABLE gmail_account_details ADD COLUMN notification_sound TEXT",
            )?;
        }
        let legacy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='gmail_account')",
            [],
            |row| row.get(0),
        )?;
        if legacy {
            tx.execute_batch(
                "INSERT INTO gmail_accounts(email, name, client_id, cursor)
                 SELECT email, name, client_id, cursor FROM gmail_account;
                 INSERT INTO gmail_threads(email, id, latest_ms, payload)
                 SELECT a.email, t.id, t.latest_ms, t.payload FROM gmail_account a JOIN gmail_thread t;
                 DROP TABLE gmail_thread;
                 DROP TABLE gmail_account;",
            )?;
        }
        tx.commit()?;
        Ok(Self { db })
    }

    pub fn identities(&self) -> Result<Vec<Identity>> {
        let mut statement = self
            .db
            .prepare("SELECT email, name, client_id, cursor FROM gmail_accounts ORDER BY rowid")?;
        Ok(statement
            .query_map([], read_identity)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn identity(&self, email: &str) -> Result<Option<Identity>> {
        identity(&self.db, email)
    }

    pub fn snapshot(&self, email: &str) -> Result<Option<Snapshot>> {
        let tx = self.db.unchecked_transaction()?;
        let Some(identity) = identity(&tx, email)? else {
            return Ok(None);
        };
        let threads = {
            let mut statement = tx.prepare(
                "SELECT payload FROM gmail_threads WHERE email=?1 ORDER BY latest_ms DESC, id DESC",
            )?;
            let json = statement.query_map([email], |row| row.get::<_, String>(0))?;
            let mut threads = Vec::new();
            for value in json {
                threads.push(serde_json::from_str(&value?)?);
            }
            threads
        };
        let labels = read_labels(&tx, email)?;
        let details = tx
            .query_row(
                "SELECT nickname, last_sync, notifications, notification_sound FROM gmail_account_details WHERE email=?1",
                [email],
                |row| {
                    let enabled: bool = row.get(2)?;
                    let sound: Option<String> = row.get(3)?;
                    let notification_sound = if enabled {
                        sound.as_deref().and_then(NotificationSound::from_key)
                            .unwrap_or(NotificationSound::SystemDefault)
                    } else {
                        NotificationSound::NoNotification
                    };
                    Ok(AccountDetails {
                        nickname: row.get(0)?,
                        last_sync: row.get(1)?,
                        notification_sound,
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        let blocked_senders = read_blocked_senders(&tx, email)?;
        let snoozes = {
            let mut statement =
                tx.prepare("SELECT id, until_ms, resumed_ms FROM gmail_snoozes WHERE email=?1")?;
            statement
                .query_map([email], |row| {
                    Ok((
                        row.get(0)?,
                        Snooze {
                            until: row.get(1)?,
                            resumed_at: row.get(2)?,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        tx.commit()?;
        Ok(Some(Snapshot {
            email: identity.email,
            name: identity.name,
            threads,
            labels,
            snoozes,
            blocked_senders,
            details,
        }))
    }

    pub fn blocked_senders(&self, email: &str) -> Result<HashMap<String, i64>> {
        read_blocked_senders(&self.db, email)
    }

    pub fn set_sender_blocked(&self, email: &str, sender: &str, blocked: bool) -> Result<()> {
        if blocked {
            self.db.execute(
                "INSERT OR IGNORE INTO gmail_blocked_senders(email, sender, since_ms) VALUES(?1, ?2, ?3)",
                params![email, sender, chrono::Utc::now().timestamp_millis()],
            )?;
        } else {
            self.db.execute(
                "DELETE FROM gmail_blocked_senders WHERE email=?1 AND sender=?2",
                params![email, sender],
            )?;
        }
        Ok(())
    }

    pub fn thread(&self, email: &str, id: &str) -> Result<Option<CachedThread>> {
        cached_thread(&self.db, email, id)
    }

    pub fn set_snooze(
        &mut self,
        email: &str,
        id: &str,
        until: Option<i64>,
        now: i64,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(until) = until {
            let thread = cached_thread(&tx, email, id)?
                .filter(|thread| thread.in_folder("INBOX"))
                .ok_or("Only Inbox threads can be snoozed.")?;
            if until <= now {
                return Err("Choose a future time.".into());
            }
            tx.execute(
                "INSERT INTO gmail_snoozes(email, id, until_ms, known_messages)
                 VALUES(?1, ?2, ?3, ?4) ON CONFLICT(email, id) DO UPDATE SET
                 until_ms=excluded.until_ms, resumed_ms=NULL, known_messages=excluded.known_messages",
                params![email, id, until, serde_json::to_string(&thread.message_ids())?],
            )?;
        } else {
            tx.execute(
                "UPDATE gmail_snoozes SET resumed_ms=?3 WHERE email=?1 AND id=?2 AND resumed_ms IS NULL",
                params![email, id, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn next_snooze(&self) -> Result<Option<i64>> {
        Ok(self.db.query_row(
            "SELECT MIN(until_ms) FROM gmail_snoozes WHERE resumed_ms IS NULL",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn wake_due_snoozes(&self, now: i64) -> Result<BTreeSet<String>> {
        let mut statement = self.db.prepare(
            "UPDATE gmail_snoozes SET resumed_ms=?1
             WHERE resumed_ms IS NULL AND until_ms<=?1 RETURNING email",
        )?;
        Ok(statement
            .query_map([now], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn thread_ids(&self, email: &str) -> Result<Vec<String>> {
        let mut statement = self
            .db
            .prepare("SELECT id FROM gmail_threads WHERE email=?1")?;
        Ok(statement
            .query_map([email], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn profile_photo(&self, email: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT data FROM gmail_profile_photos WHERE email=?1",
                [email],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_profile_photo(&self, email: &str, data: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO gmail_profile_photos(email, data) VALUES(?1, ?2)
             ON CONFLICT(email) DO UPDATE SET data=excluded.data WHERE data != excluded.data",
            params![email, data],
        )?;
        Ok(())
    }

    pub fn favicon(&self, domain: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT data FROM gmail_favicons WHERE domain=?1",
                [domain],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn cache_favicon(&self, domain: &str, data: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO gmail_favicons(domain, data) VALUES(?1, ?2)
             ON CONFLICT(domain) DO NOTHING",
            params![domain, data],
        )?;
        Ok(())
    }

    pub fn set_nickname(&self, email: &str, nickname: Option<&str>) -> Result<()> {
        self.db.execute(
            "INSERT INTO gmail_account_details(email, nickname) VALUES(?1, ?2)
             ON CONFLICT(email) DO UPDATE SET nickname=excluded.nickname",
            params![email, nickname],
        )?;
        Ok(())
    }

    pub fn record_sync(&self, email: &str, last_sync: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO gmail_account_details(email, last_sync) VALUES(?1, ?2)
             ON CONFLICT(email) DO UPDATE SET last_sync=excluded.last_sync",
            params![email, last_sync],
        )?;
        Ok(())
    }

    pub fn migrate_inherited_notification_sounds(&self, previous: NotificationSound) -> Result<()> {
        self.db.execute(
            "UPDATE gmail_account_details SET notification_sound=?1
             WHERE notifications != 0 AND notification_sound IS NULL",
            [previous.key().unwrap_or("system-default")],
        )?;
        Ok(())
    }

    pub fn set_notification_sound(&self, email: &str, choice: NotificationSound) -> Result<()> {
        self.db.execute(
            "INSERT INTO gmail_account_details(email, notifications, notification_sound) VALUES(?1, ?2, ?3)
             ON CONFLICT(email) DO UPDATE SET notifications=excluded.notifications,
             notification_sound=excluded.notification_sound",
            params![email, choice.enabled(), choice.key()],
        )?;
        Ok(())
    }

    pub fn notifications_enabled(&self, email: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT notifications FROM gmail_account_details WHERE email=?1",
                [email],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub fn remove_account(&self, email: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM gmail_accounts WHERE email=?1", [email])?;
        Ok(())
    }

    pub fn labels(&self, email: &str) -> Result<Vec<Label>> {
        read_labels(&self.db, email)
    }

    pub fn set_labels(&self, email: &str, labels: &[Label]) -> Result<()> {
        self.db.execute(
            "INSERT INTO gmail_labels(email, payload) VALUES(?1, ?2)
             ON CONFLICT(email) DO UPDATE SET payload=excluded.payload WHERE payload != excluded.payload",
            params![email, serde_json::to_string(labels)?],
        )?;
        Ok(())
    }

    pub fn reset(
        &mut self,
        account: &Identity,
        previous: Option<&Identity>,
        threads: &[CachedThread],
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if identity(&tx, &account.email)?.as_ref() != previous {
            return Err("The cached Gmail account changed during sync.".into());
        }
        tx.execute(
            "INSERT INTO gmail_accounts(email, name, client_id, cursor) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(email) DO UPDATE SET name=excluded.name, client_id=excluded.client_id, cursor=excluded.cursor",
            params![account.email, account.name, account.client_id, account.cursor],
        )?;
        tx.execute("DELETE FROM gmail_threads WHERE email=?1", [&account.email])?;
        let mut snoozes_changed = false;
        for thread in threads {
            snoozes_changed |= put(&tx, &account.email, thread)?;
        }
        snoozes_changed |= tx.execute(
            "DELETE FROM gmail_snoozes AS snooze WHERE snooze.email=?1 AND NOT EXISTS (
                SELECT 1 FROM gmail_threads WHERE email=snooze.email AND id=snooze.id
            )",
            [&account.email],
        )? != 0;
        tx.commit()?;
        Ok(snoozes_changed)
    }

    pub fn apply(
        &mut self,
        account: &Identity,
        cursor: &str,
        changes: &[(String, Option<CachedThread>)],
    ) -> Result<bool> {
        let tx = self.db.transaction()?;
        let rows = tx.execute(
            "UPDATE gmail_accounts SET cursor=?1 WHERE email=?2 AND client_id=?3 AND cursor=?4",
            params![cursor, account.email, account.client_id, account.cursor],
        )?;
        if rows != 1 {
            return Err("The cached Gmail account changed during sync.".into());
        }
        let mut snoozes_changed = false;
        for (id, thread) in changes {
            if let Some(thread) = thread {
                snoozes_changed |= put(&tx, &account.email, thread)?;
            } else {
                tx.execute(
                    "DELETE FROM gmail_threads WHERE email=?1 AND id=?2",
                    params![account.email, id],
                )?;
                snoozes_changed |= tx.execute(
                    "DELETE FROM gmail_snoozes WHERE email=?1 AND id=?2",
                    params![account.email, id],
                )? != 0;
            }
        }
        tx.commit()?;
        Ok(snoozes_changed)
    }
}

fn read_blocked_senders(db: &Connection, email: &str) -> Result<HashMap<String, i64>> {
    let mut statement =
        db.prepare("SELECT sender, since_ms FROM gmail_blocked_senders WHERE email=?1")?;
    Ok(statement
        .query_map([email], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn read_labels(db: &Connection, email: &str) -> Result<Vec<Label>> {
    let json: Option<String> = db
        .query_row(
            "SELECT payload FROM gmail_labels WHERE email=?1",
            [email],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default())
}

fn read_identity(row: &rusqlite::Row<'_>) -> rusqlite::Result<Identity> {
    Ok(Identity {
        email: row.get(0)?,
        name: row.get(1)?,
        client_id: row.get(2)?,
        cursor: row.get(3)?,
    })
}

fn identity(db: &Connection, email: &str) -> Result<Option<Identity>> {
    Ok(db
        .query_row(
            "SELECT email, name, client_id, cursor FROM gmail_accounts WHERE email=?1",
            [email],
            read_identity,
        )
        .optional()?)
}

fn cached_thread(db: &Connection, email: &str, id: &str) -> Result<Option<CachedThread>> {
    let stored: Option<String> = db
        .query_row(
            "SELECT payload FROM gmail_threads WHERE email=?1 AND id=?2",
            params![email, id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stored.as_deref().map(serde_json::from_str).transpose()?)
}

fn put(tx: &Transaction<'_>, email: &str, thread: &CachedThread) -> Result<bool> {
    let mut snoozes_changed = false;
    if !thread.in_folder("INBOX") {
        snoozes_changed = tx.execute(
            "DELETE FROM gmail_snoozes WHERE email=?1 AND id=?2",
            params![email, thread.id],
        )? != 0;
    } else {
        let known: Option<String> = tx.query_row(
            "SELECT known_messages FROM gmail_snoozes WHERE email=?1 AND id=?2 AND resumed_ms IS NULL",
            params![email, thread.id],
            |row| row.get(0),
        ).optional()?;
        if let Some(known) = known {
            // Compare message IDs so read, label, and outgoing-message updates do not wake a thread.
            let ids: BTreeSet<String> = serde_json::from_str(&known)?;
            let ids = ids.iter().map(String::as_str).collect();
            if thread.has_new_reply(&ids) {
                snoozes_changed = tx.execute(
                    "UPDATE gmail_snoozes SET resumed_ms=?3 WHERE email=?1 AND id=?2",
                    params![email, thread.id, chrono::Utc::now().timestamp_millis()],
                )? != 0;
            }
        }
    }
    let mut enriched = None;
    if thread.needs_reader_data()
        && !thread.legacy_reader()
        && let Some(previous) = cached_thread(tx, email, &thread.id)?
        && thread.can_reuse_reader_images(&previous)
    {
        let mut cached = thread.clone();
        cached.reader_images = previous.reader_images;
        enriched = Some(cached);
    }
    let thread = enriched.as_ref().unwrap_or(thread);
    tx.execute(
        "INSERT INTO gmail_threads(email, id, latest_ms, payload) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(email, id) DO UPDATE SET latest_ms=excluded.latest_ms, payload=excluded.payload",
        params![email, thread.id, thread.latest_ms, serde_json::to_string(thread)?],
    )?;
    Ok(snoozes_changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(email: &str) -> Identity {
        Identity {
            email: email.into(),
            name: "User".into(),
            client_id: "client".into(),
            cursor: "19".into(),
        }
    }

    fn thread(subject: &str) -> CachedThread {
        serde_json::from_value(serde_json::json!({
            "id":"same-id", "latest_ms":1, "subject":subject, "sender":"Test",
            "preview":"Hello", "unread":true, "messages":[]
        }))
        .unwrap()
    }

    #[test]
    fn snoozes_are_account_scoped_and_wake_after_reopening_the_cache() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let alice = account("alice@example.test");
        let bob = account("bob@example.test");
        {
            let mut store = Store::open(file.path()).unwrap();
            for identity in [&alice, &bob] {
                store.reset(identity, None, &[thread("Inbox")]).unwrap();
            }
            store
                .set_snooze(&alice.email, "same-id", Some(1_500), 1_000)
                .unwrap();
            store
                .set_snooze(&bob.email, "same-id", Some(2_500), 1_000)
                .unwrap();
            store
                .set_snooze(&alice.email, "same-id", Some(2_000), 1_000)
                .unwrap();
        }
        let mut store = Store::open(file.path()).unwrap();
        assert_eq!(store.next_snooze().unwrap(), Some(2_000));
        assert!(store.wake_due_snoozes(1_999).unwrap().is_empty());
        assert_eq!(
            store.wake_due_snoozes(2_000).unwrap(),
            BTreeSet::from([alice.email.clone()])
        );
        assert_eq!(
            store.snapshot(&alice.email).unwrap().unwrap().snoozes["same-id"].resumed_at,
            Some(2_000)
        );
        assert_eq!(store.next_snooze().unwrap(), Some(2_500));
        store
            .set_snooze(&bob.email, "same-id", None, 2_050)
            .unwrap();
        assert_eq!(
            store.snapshot(&bob.email).unwrap().unwrap().snoozes["same-id"].resumed_at,
            Some(2_050)
        );
        assert_eq!(store.next_snooze().unwrap(), None);
    }

    #[test]
    fn only_a_new_incoming_message_wakes_a_snoozed_thread_early() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let alice = account("alice@example.test");
        let make_thread = |messages: &[(&str, bool)]| {
            let messages: Vec<_> = messages.iter().map(|(id, outgoing)| serde_json::json!({
                "id": id, "outgoing": outgoing, "sender": "Sender", "date": "", "preview": "", "body": "",
            })).collect();
            serde_json::from_value(serde_json::json!({
                "id": "same-id", "latest_ms": 1, "subject": "Inbox", "sender": "Sender",
                "preview": "", "unread": false, "messages": messages,
            }))
            .unwrap()
        };
        store
            .reset(&alice, None, &[make_thread(&[("original", false)])])
            .unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let due = now + 3_600_000;
        store
            .set_snooze(&alice.email, "same-id", Some(due), now)
            .unwrap();
        let outgoing = make_thread(&[("original", false), ("sent", true)]);
        store
            .apply(&alice, &alice.cursor, &[("same-id".into(), Some(outgoing))])
            .unwrap();
        assert_eq!(store.next_snooze().unwrap(), Some(due));

        let reply = make_thread(&[("original", false), ("sent", true), ("reply", false)]);
        // Full-history refreshes use the same early-return logic as incremental updates.
        store.reset(&alice, Some(&alice), &[reply]).unwrap();
        let snapshot = store.snapshot(&alice.email).unwrap().unwrap();
        let resumed = snapshot.snoozes["same-id"].resumed_at.unwrap();
        assert!(resumed >= now && resumed < due);
        assert_eq!(store.next_snooze().unwrap(), None);
    }

    #[test]
    fn accounts_keep_separate_thread_ids_and_history_cursors() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let a = account("alice@example.test");
        let b = account("bob@example.test");
        store.reset(&a, None, &[thread("Alice")]).unwrap();
        store.reset(&b, None, &[thread("Bob")]).unwrap();
        assert_eq!(store.identities().unwrap().len(), 2);
        store.apply(&a, "20", &[]).unwrap();
        assert!(store.apply(&a, "21", &[("same-id".into(), None)]).is_err());
        assert!(store.reset(&a, Some(&a), &[]).is_err());
        let updated = store.identity(&a.email).unwrap().unwrap();
        assert_eq!(updated.cursor, "20");
        store
            .apply(&updated, "21", &[("same-id".into(), None)])
            .unwrap();
        assert!(
            store
                .snapshot(&a.email)
                .unwrap()
                .unwrap()
                .threads
                .is_empty()
        );
        assert_eq!(store.identity(&b.email).unwrap().unwrap().cursor, "19");
        assert_eq!(
            store.snapshot(&b.email).unwrap().unwrap().threads[0].subject,
            "Bob"
        );
    }

    #[test]
    fn profile_photos_survive_restart_and_stay_with_their_account() {
        let cache = tempfile::NamedTempFile::new().unwrap();
        let alice = account("Alice@example.test");
        let bob = account("bob@example.test");
        {
            let mut store = Store::open(cache.path()).unwrap();
            store.reset(&alice, None, &[]).unwrap();
            store.reset(&bob, None, &[]).unwrap();
            store
                .set_profile_photo("alice@example.test", "alice-photo")
                .unwrap();
            store.set_profile_photo(&bob.email, "bob-photo").unwrap();
            store.reset(&alice, Some(&alice), &[]).unwrap();
        }
        let store = Store::open(cache.path()).unwrap();
        assert_eq!(
            store.profile_photo(&alice.email).unwrap().as_deref(),
            Some("alice-photo")
        );
        assert_eq!(
            store.profile_photo(&bob.email).unwrap().as_deref(),
            Some("bob-photo")
        );
    }

    #[test]
    fn account_details_survive_sync_and_are_removed_with_only_that_account() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let alice = account("alice@example.test");
        let bob = account("bob@example.test");
        store.reset(&alice, None, &[thread("Alice")]).unwrap();
        store.reset(&bob, None, &[thread("Bob")]).unwrap();
        store.set_nickname(&alice.email, Some("Work")).unwrap();
        store
            .set_notification_sound("ALICE@example.test", NotificationSound::SystemDefault)
            .unwrap();
        store.record_sync(&alice.email, 120).unwrap();
        store.set_nickname(&bob.email, Some("Personal")).unwrap();
        store
            .set_profile_photo(&alice.email, "alice-photo")
            .unwrap();
        store
            .reset(&alice, Some(&alice), &[thread("Updated")])
            .unwrap();
        let saved = store.snapshot(&alice.email).unwrap().unwrap();
        assert_eq!(saved.details.nickname.as_deref(), Some("Work"));
        assert_eq!(saved.details.last_sync, Some(120));
        assert_eq!(
            saved.details.notification_sound,
            NotificationSound::SystemDefault
        );
        assert!(store.notifications_enabled(&alice.email).unwrap());
        assert!(!store.notifications_enabled(&bob.email).unwrap());
        assert_eq!(saved.name, alice.name);
        store.remove_account(&alice.email).unwrap();
        assert!(store.snapshot(&alice.email).unwrap().is_none());
        assert!(store.profile_photo(&alice.email).unwrap().is_none());
        assert!(store.thread(&alice.email, "same-id").unwrap().is_none());
        assert_eq!(
            store
                .snapshot(&bob.email)
                .unwrap()
                .unwrap()
                .details
                .nickname
                .as_deref(),
            Some("Personal")
        );
        store.reset(&alice, None, &[]).unwrap();
        let readded = store.snapshot(&alice.email).unwrap().unwrap();
        assert!(readded.details.nickname.is_none() && readded.details.last_sync.is_none());
        assert_eq!(
            readded.details.notification_sound,
            NotificationSound::NoNotification
        );
    }

    #[test]
    fn notification_modes_persist_and_legacy_enabled_accounts_keep_their_sound() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let alice = account("alice@example.test");
        let bob = account("bob@example.test");
        let news = account("news@example.test");
        {
            let mut store = Store::open(file.path()).unwrap();
            for identity in [&alice, &bob, &news] {
                store.reset(identity, None, &[]).unwrap();
            }
            store
                .db
                .execute(
                    "INSERT INTO gmail_account_details(email, notifications) VALUES (?1, 1)",
                    [&alice.email],
                )
                .unwrap();
            store
                .set_notification_sound(&bob.email, NotificationSound::Pop)
                .unwrap();
            store
                .migrate_inherited_notification_sounds(NotificationSound::Ripple)
                .unwrap();
        }
        let store = Store::open(file.path()).unwrap();
        store
            .migrate_inherited_notification_sounds(NotificationSound::Chime)
            .unwrap();
        let mode = |email| {
            store
                .snapshot(email)
                .unwrap()
                .unwrap()
                .details
                .notification_sound
        };
        assert_eq!(mode(&alice.email), NotificationSound::Ripple);
        assert_eq!(mode(&bob.email), NotificationSound::Pop);
        assert_eq!(mode(&news.email), NotificationSound::NoNotification);
        store
            .set_notification_sound(&alice.email, NotificationSound::NoSound)
            .unwrap();
        assert_eq!(mode(&alice.email), NotificationSound::NoSound);
        assert!(store.notifications_enabled(&alice.email).unwrap());
        store
            .set_notification_sound(&alice.email, NotificationSound::NoNotification)
            .unwrap();
        assert_eq!(mode(&alice.email), NotificationSound::NoNotification);
        assert!(!store.notifications_enabled(&alice.email).unwrap());
    }

    #[test]
    fn migrates_account_settings_without_enabling_notifications() {
        let file = tempfile::NamedTempFile::new().unwrap();
        {
            let db = Connection::open(file.path()).unwrap();
            db.execute_batch(
                "CREATE TABLE gmail_accounts (
                    email TEXT PRIMARY KEY COLLATE NOCASE NOT NULL,
                    name TEXT NOT NULL, client_id TEXT NOT NULL, cursor TEXT NOT NULL
                 );
                 CREATE TABLE gmail_account_details (
                    email TEXT PRIMARY KEY COLLATE NOCASE NOT NULL REFERENCES gmail_accounts(email) ON DELETE CASCADE,
                    nickname TEXT, last_sync INTEGER
                 );
                 INSERT INTO gmail_accounts VALUES('alice@example.test', 'Alice', 'client', '42');
                 INSERT INTO gmail_account_details VALUES('alice@example.test', 'Work', 120);",
            ).unwrap();
        }
        let store = Store::open(file.path()).unwrap();
        let account = store.snapshot("alice@example.test").unwrap().unwrap();
        assert_eq!(account.details.nickname.as_deref(), Some("Work"));
        assert_eq!(account.details.last_sync, Some(120));
        assert_eq!(
            account.details.notification_sound,
            NotificationSound::NoNotification
        );
        store
            .set_notification_sound(&account.email, NotificationSound::SystemDefault)
            .unwrap();
        drop(store);
        let store = Store::open(file.path()).unwrap();
        assert!(store.notifications_enabled(&account.email).unwrap());
        store
            .set_notification_sound(&account.email, NotificationSound::NoNotification)
            .unwrap();
        assert!(!store.notifications_enabled(&account.email).unwrap());
    }

    #[test]
    fn migrates_single_account_cache_once() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "grapemail-migration-{}-{suffix}.sqlite3",
            std::process::id()
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let path = Cleanup(path);
        {
            let legacy = Connection::open(&path.0).unwrap();
            legacy.execute_batch(
                "CREATE TABLE gmail_account(slot INTEGER PRIMARY KEY, email TEXT, name TEXT, client_id TEXT, cursor TEXT);
                 CREATE TABLE gmail_thread(id TEXT PRIMARY KEY, latest_ms INTEGER, payload TEXT);
                 INSERT INTO gmail_account VALUES(1, 'Alice@example.test', 'Alice', 'old-client', '42');"
            ).unwrap();
            legacy
                .execute(
                    "INSERT INTO gmail_thread VALUES('same-id', 1, ?1)",
                    [serde_json::to_string(&thread("Migrated")).unwrap()],
                )
                .unwrap();
        }
        for _ in 0..2 {
            let store = Store::open(&path.0).unwrap();
            let account = store.identity("alice@example.test").unwrap().unwrap();
            assert_eq!(
                (account.client_id.as_str(), account.cursor.as_str()),
                ("old-client", "42")
            );
            assert_eq!(
                store.snapshot(&account.email).unwrap().unwrap().threads[0].subject,
                "Migrated"
            );
        }
    }
}
