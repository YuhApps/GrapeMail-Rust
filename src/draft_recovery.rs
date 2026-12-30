use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use crate::gmail::Outgoing;

#[derive(Serialize, Deserialize)]
pub(crate) struct Draft {
    pub email: String,
    pub title: String,
    pub show_bcc: bool,
    pub outgoing: Outgoing,
}

pub(crate) struct Store(PathBuf);

impl Store {
    pub fn new(app_data: PathBuf) -> Self {
        Self(app_data.join("pending-drafts"))
    }

    pub fn new_id() -> io::Result<String> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(URL_SAFE_NO_PAD.encode(id))
    }

    fn path(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.json"))
    }

    pub fn save(&self, id: &str, draft: &Draft) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.0)?;
        {
            let mut writer = BufWriter::new(temporary.as_file_mut());
            serde_json::to_writer(&mut writer, draft)?;
            writer.flush()?;
        }
        temporary.as_file().sync_all()?;
        temporary.persist(self.path(id))?;
        Ok(())
    }

    pub fn remove(&self, id: &str) -> io::Result<()> {
        fs::remove_file(self.path(id))
    }

    pub fn load(&self) -> io::Result<Vec<(String, Draft)>> {
        let entries = match fs::read_dir(&self.0) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut drafts = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json")
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if URL_SAFE_NO_PAD
                .decode(id)
                .map_or(true, |bytes| bytes.len() != 16)
            {
                continue;
            }
            let draft = File::open(&path).and_then(|file| {
                serde_json::from_reader(BufReader::new(file)).map_err(io::Error::from)
            });
            match draft {
                Ok(draft) => drafts.push((id.to_owned(), draft)),
                Err(error) => eprintln!("Could not recover a pending GrapeMail draft: {error}"),
            }
        }
        Ok(drafts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{attachments::FileAttachment, gmail::MailContext};

    #[test]
    fn recovers_rich_draft_and_attachment_after_reopening_store() {
        let directory = tempfile::tempdir().unwrap();
        let id = Store::new_id().unwrap();
        let outgoing = Outgoing {
            html: Some(r#"<b>Formatted</b><img src="data:image/png;base64,AA==">"#.into()),
            body: "Formatted".into(),
            bcc: "copy@example.test".into(),
            context: MailContext::Reply {
                thread_id: "thread-id".into(),
                parent: "<parent@example.test>".into(),
                references: "<original@example.test>".into(),
            },
            files: vec![FileAttachment {
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                bytes: Vec::from([0, 127, 255]).into(),
            }],
            ..Default::default()
        };
        let draft = Draft {
            email: "sender@example.test".into(),
            title: "Reply".into(),
            show_bcc: true,
            outgoing,
        };
        Store::new(directory.path().into())
            .save(&id, &draft)
            .unwrap();
        let reopened = Store::new(directory.path().into());
        let mut recovered = reopened.load().unwrap();
        assert_eq!(recovered.len(), 1);
        let (restored_id, restored) = recovered.pop().unwrap();
        assert_eq!(restored_id, id);
        assert_eq!(restored.email, draft.email);
        assert_eq!(restored.outgoing.html, draft.outgoing.html);
        assert_eq!(restored.outgoing.bcc, draft.outgoing.bcc);
        assert!(restored.show_bcc);
        assert!(
            matches!(restored.outgoing.context, MailContext::Reply { thread_id, .. } if thread_id == "thread-id")
        );
        let file = &restored.outgoing.files[0];
        assert_eq!(file.name, "report.pdf");
        assert_eq!(file.mime, "application/pdf");
        assert_eq!(file.bytes.as_ref(), &[0, 127, 255]);
        reopened.remove(&id).unwrap();
        assert!(reopened.load().unwrap().is_empty());
    }
}
