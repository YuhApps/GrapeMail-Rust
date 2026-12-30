use std::{
    collections::HashMap,
    path::PathBuf,
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

use reqwest::blocking::Client;
use serde::Deserialize;
use url::{Host, Url};

use super::{Event, store::Store};
use crate::email_preview::{ImageData, remote_favicon, remote_image};

pub(super) enum Request {
    Profile { email: String, access: String },
    Senders { email: String, senders: Vec<String> },
}

#[derive(Deserialize)]
struct Profile {
    email: String,
    picture: Option<String>,
}

pub(super) fn run(http: Client, cache: PathBuf, jobs: Receiver<Request>, events: Sender<Event>) {
    let store = Store::open(&cache).ok();
    let mut favicons = HashMap::<String, Option<String>>::new();
    for job in jobs {
        let (email, senders) = match job {
            Request::Profile { email, access } => {
                if let Some(data) =
                    fetch_profile_url(&http, &access, &email).and_then(|url| remote_image(&url))
                {
                    if let Some(store) = &store {
                        let _ = store.set_profile_photo(&email, &data);
                    }
                    let _ = events.send(Event::ProfilePhoto { email, data });
                }
                continue;
            }
            Request::Senders { email, senders } => (email, senders),
        };
        let mut images = ImageData::new();
        for sender in senders {
            let Some(domain) = favicon_domain(&sender) else {
                continue;
            };
            if favicons.len() >= 256 && !favicons.contains_key(&domain) {
                favicons.clear();
            }
            if let Some(data) = favicons
                .entry(domain.clone())
                .or_insert_with(|| cached_favicon(store.as_ref(), &domain, remote_favicon))
            {
                images.insert(domain, data.clone());
            }
        }
        let _ = events.send(Event::SenderPhotos { email, images });
    }
}

fn cached_favicon(
    store: Option<&Store>,
    domain: &str,
    download: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    if let Some(data) = store.and_then(|store| store.favicon(domain).ok().flatten()) {
        return Some(data);
    }
    let data = download(domain)?;
    if let Some(store) = store {
        let _ = store.cache_favicon(domain, &data);
    }
    Some(data)
}

pub(super) fn favicon_domain(address: &str) -> Option<String> {
    let (_, host) = address.rsplit_once('@')?;
    let Host::Domain(host) = Host::parse(host.trim_end_matches('.')).ok()? else {
        return None;
    };
    psl::domain_str(&host).map(str::to_owned)
}

fn fetch_profile_url(http: &Client, access: &str, email: &str) -> Option<String> {
    let profile = http
        .get("https://openidconnect.googleapis.com/v1/userinfo")
        .bearer_auth(access)
        .timeout(Duration::from_secs(8))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Profile>()
        .ok()?;
    if !profile.email.eq_ignore_ascii_case(email) {
        return None;
    }
    photo_url(profile.picture.as_deref()?)
}

fn photo_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let host = url.domain()?;
    (url.scheme() == "https"
        && host.ends_with(".googleusercontent.com")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none())
    .then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::{Store, cached_favicon, favicon_domain};

    #[test]
    fn favicon_is_reused_after_restart_across_subdomains() {
        let cache = tempfile::NamedTempFile::new().unwrap();
        let first_domain = favicon_domain("sender@insideapple.apple.com").unwrap();
        let second_domain = favicon_domain("sender@news.apple.com").unwrap();
        let fixture = "data:image/x-icon;base64,fixture";
        {
            let store = Store::open(cache.path()).unwrap();
            assert!(cached_favicon(Some(&store), &first_domain, |_| None).is_none());
            let data = cached_favicon(Some(&store), &first_domain, |domain| {
                assert_eq!(domain, "apple.com");
                Some(fixture.into())
            });
            assert_eq!(data.as_deref(), Some(fixture));
        }
        let store = Store::open(cache.path()).unwrap();
        let data = cached_favicon(Some(&store), &second_domain, |_| {
            panic!("the cached favicon must be used without a download");
        });
        assert_eq!(data.as_deref(), Some(fixture));
        drop(store);

        let (requests, jobs) = std::sync::mpsc::channel();
        let (events, replies) = std::sync::mpsc::channel();
        requests
            .send(super::Request::Senders {
                email: "user@example.test".into(),
                senders: vec!["sender@news.apple.com".into()],
            })
            .unwrap();
        drop(requests);
        super::run(
            reqwest::blocking::Client::new(),
            cache.path().to_owned(),
            jobs,
            events,
        );
        let super::Event::SenderPhotos { images, .. } = replies.try_recv().unwrap() else {
            panic!("expected cached sender photos");
        };
        assert_eq!(images.get("apple.com").map(String::as_str), Some(fixture));
    }

    #[test]
    fn favicon_uses_the_registrable_domain() {
        for (address, domain) in [
            ("sender@insideapple.apple.com", "apple.com"),
            ("sender@news.Shop.CO.UK", "shop.co.uk"),
            ("sender@alerts.example.github.io", "example.github.io"),
            ("sender@briefing.bücher.de", "xn--bcher-kva.de"),
        ] {
            assert_eq!(favicon_domain(address).as_deref(), Some(domain));
        }
        for address in ["sender@co.uk", "sender@localhost", "sender@127.0.0.1"] {
            assert_eq!(favicon_domain(address), None);
        }
    }
}
