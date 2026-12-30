use std::{
    collections::{HashMap, HashSet},
    io::Read,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
};
use reqwest::{blocking::Client, header::LOCATION};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_THREAD_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGES: usize = 24;
const IMAGE_MARKER: &str = "grapemail-image:";
pub const MAIL_LINK_PREFIX: &str = "https://link.grapemail.invalid/";

pub fn external_mail_link(value: &str) -> Option<Url> {
    if value.len() > 8192 {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if url.scheme() == "mailto" {
        return crate::mailto::parse(value).map(|_| url);
    }
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.host_str() != Some("link.grapemail.invalid")
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub fn decode_mail_link(value: &str) -> Option<Url> {
    let encoded = value.strip_prefix(MAIL_LINK_PREFIX)?;
    if encoded.len() > 12_000 {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    external_mail_link(std::str::from_utf8(&decoded).ok()?)
}

pub fn linkify_plain_text(text: &str) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for token in text.split_inclusive(char::is_whitespace) {
        let word = token.trim_end_matches(char::is_whitespace);
        let url = word.trim_start_matches(['(', '[', '<', '"', '\'']);
        let mut candidate = url.trim_end_matches(['.', ',', ';', '!', '>', '"', '\'']);
        for (left, right) in [('(', ')'), ('[', ']')] {
            while candidate.ends_with(right)
                && candidate.matches(right).count() > candidate.matches(left).count()
            {
                candidate = &candidate[..candidate.len() - right.len_utf8()];
                candidate = candidate.trim_end_matches(['.', ',', ';', '!']);
            }
        }
        if let Some(link) = external_mail_link(candidate) {
            let start = word.len() - url.len();
            result.push_str(&attribute(&token[..start]));
            let _ = write!(
                result,
                "<a href=\"{}\">{}</a>",
                attribute(link.as_str()),
                attribute(candidate)
            );
            result.push_str(&attribute(&token[start + candidate.len()..]));
        } else {
            result.push_str(&attribute(token));
        }
    }
    result
}

pub const BODY_POLICY: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'none'; base-uri 'none'; form-action 'none'";
pub const READER_POLICY: &str = "default-src 'none'; frame-src 'self' about:; img-src data:; font-src grapemail-font:; style-src 'unsafe-inline'; script-src 'nonce-grapemail-reader'; base-uri 'none'; form-action 'none'";

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub enum InlineSource {
    Data(String),
    Attachment {
        message_id: String,
        attachment_id: String,
    },
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
enum ImageSource {
    Inline(InlineSource),
    Remote(String),
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct WebBody {
    fragment: String,
    body_style: String,
    body_class: String,
    images: Vec<ImageSource>,
}

pub type ImageData = HashMap<String, String>;

impl WebBody {
    pub fn new(html: &str, inline: HashMap<String, InlineSource>) -> Self {
        let (body_style, body_class) = body_attributes(html);
        let images = Arc::new(Mutex::new(Vec::new()));
        let capture = images.clone();
        let fragment = ammonia::Builder::default()
            .rm_clean_content_tags(["style"])
            .add_tags(["style"])
            .add_generic_attributes(["style", "class", "id", "dir"])
            .add_tag_attributes("img", ["src", "width", "height", "alt"])
            .url_schemes(
                [
                    "http",
                    "https",
                    "mailto",
                    "cid",
                    "data",
                    IMAGE_MARKER.trim_end_matches(':'),
                ]
                .into_iter()
                .collect(),
            )
            .url_relative(ammonia::UrlRelative::PassThrough)
            .attribute_filter(move |tag, name, value| {
                if tag == "a" && name == "href" {
                    return external_mail_link(value).map(|url| url.to_string().into());
                }
                if tag != "img" || name != "src" {
                    return Some(value.into());
                }
                let source =
                    if let Some(cid) = value.get(..4).filter(|v| v.eq_ignore_ascii_case("cid:")) {
                        let cid = value[cid.len()..]
                            .trim_matches(['<', '>'])
                            .to_ascii_lowercase();
                        inline.get(&cid).cloned().map(ImageSource::Inline)
                    } else if value.starts_with("data:image/") {
                        decode_inline_data(value)
                            .map(|data| ImageSource::Inline(InlineSource::Data(data)))
                    } else {
                        canonical_remote_url(value).map(ImageSource::Remote)
                    }?;
                let mut images = capture.lock().expect("preview image list");
                if let Some(existing) = images.iter().position(|image| image == &source) {
                    return Some(format!("{IMAGE_MARKER}{existing}").into());
                }
                if images.len() >= MAX_IMAGES {
                    return None;
                }
                let index = images.len();
                images.push(source);
                Some(format!("{IMAGE_MARKER}{index}").into())
            })
            .clean(html)
            .to_string();
        let images = std::mem::take(&mut *images.lock().expect("preview image list"));
        Self {
            fragment,
            body_style,
            body_class,
            images,
        }
    }

    pub fn remote_urls(&self) -> impl Iterator<Item = &str> {
        self.images.iter().filter_map(|source| match source {
            ImageSource::Remote(url) => Some(url.as_str()),
            _ => None,
        })
    }

    pub fn inline_attachments(&self) -> impl Iterator<Item = (&str, &str)> {
        self.images.iter().filter_map(|source| match source {
            ImageSource::Inline(InlineSource::Attachment {
                message_id,
                attachment_id,
            }) => Some((message_id.as_str(), attachment_id.as_str())),
            _ => None,
        })
    }

    pub fn document(&self, inline: &ImageData, remote: &ImageData) -> String {
        let mut fragment = self.fragment.clone();
        for (index, source) in self.images.iter().enumerate() {
            let raster = match source {
                ImageSource::Inline(InlineSource::Data(data)) => Some(data),
                ImageSource::Inline(InlineSource::Attachment {
                    message_id,
                    attachment_id,
                }) => inline.get(&attachment_key(message_id, attachment_id)),
                ImageSource::Remote(url) => remote.get(url),
            };
            let marker = format!(r#" src="{IMAGE_MARKER}{index}""#);
            match raster {
                Some(raster) => {
                    fragment = fragment.replace(&marker, &format!(r#" src="{raster}""#))
                }
                None => fragment = fragment.replace(&marker, ""),
            }
        }
        let body_style = attribute(&self.body_style);
        let body_class = attribute(&self.body_class);
        format!(
            r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="{BODY_POLICY}">
<style>html,body{{margin:0;padding:0}}body{{font:14px/1.5 system-ui;color:#201b30;background:#fff;overflow-wrap:anywhere;height:auto!important;min-height:0!important}}#grapemail-mail-content{{display:flow-root;min-width:0}}
body:not([style*="font" i]):not(:has(style, table, img, font, [style*="font" i])){{font-size:13px}}
img{{max-width:100%;height:auto}}img:not([src]){{display:none}}pre{{white-space:pre-wrap}}</style>
</head><body class="{body_class}" style="{body_style}"><div id="grapemail-mail-content">{fragment}</div></body></html>"#
        )
    }
}

fn body_attributes(html: &str) -> (String, String) {
    let Ok(dom) = html2text::config::plain_no_decorate().parse_html(html.as_bytes()) else {
        return (String::new(), String::new());
    };
    let mut nodes = vec![dom.document.clone()];
    while let Some(node) = nodes.pop() {
        if let html2text::Element { name, attrs, .. } = &node.data
            && &*name.local == "body"
        {
            let attrs = attrs.borrow();
            let get = |name| {
                attrs
                    .iter()
                    .find(|attr| &*attr.name.local == name)
                    .map_or("", |attr| &*attr.value)
                    .to_owned()
            };
            return (get("style"), get("class"));
        }
        nodes.extend(node.children.borrow().iter().cloned());
    }
    (String::new(), String::new())
}

pub fn attribute(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn attachment_key(message_id: &str, attachment_id: &str) -> String {
    format!("{message_id}:{attachment_id}")
}

pub fn inline_data(encoded: &str) -> Option<String> {
    if encoded.len() > 4 * MAX_IMAGE_BYTES / 3 + 4 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .or_else(|_| URL_SAFE.decode(encoded))
        .ok()?;
    raster_data(&bytes)
}

fn decode_inline_data(uri: &str) -> Option<String> {
    let (mime, encoded) = uri.split_once(',')?;
    if !mime.ends_with(";base64") || encoded.len() > 4 * MAX_IMAGE_BYTES / 3 + 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    raster_data(&bytes)
}

fn raster_data(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mime = match bytes {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        [
            _,
            _,
            _,
            _,
            b'f',
            b't',
            b'y',
            b'p',
            b'a',
            b'v',
            b'i',
            b'f' | b's',
            ..,
        ] => "image/avif",
        _ => return None,
    };
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

fn canonical_remote_url(value: &str) -> Option<String> {
    let normalized = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value.into()
    };
    let mut url = Url::parse(&normalized).ok()?;
    let port = url.port_or_known_default()?;
    if !matches!((url.scheme(), port), ("https", 443) | ("http", 80))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    match url.host()? {
        Host::Domain(host)
            if host.contains('.')
                && !host.ends_with(".local")
                && !host.ends_with(".localhost")
                && !host.ends_with(".internal") => {}
        Host::Ipv4(ip) if public_v4(ip) => {}
        Host::Ipv6(ip) if public_v6(ip) => {}
        _ => return None,
    }
    url.set_fragment(None);
    Some(url.into())
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127 | 224..=255, ..)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 168, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    )
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return public_v4(mapped);
    }
    let [a, b, ..] = ip.segments();
    // Limit connections to global IPv6 unicast and exclude transition and special ranges.
    (0x2000..=0x3fff).contains(&a) && a != 0x2002 && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
}

pub(crate) fn remote_image(value: &str) -> Option<String> {
    raster_data(&download_public_image(value, MAX_IMAGE_BYTES)?)
}

pub(crate) fn remote_favicon(domain: &str) -> Option<String> {
    let bytes = download_public_image(&format!("https://{domain}/favicon.ico"), 128 * 1024)?;
    if matches!(bytes.as_slice(), [0, 0, 1, 0, ..]) {
        Some(format!(
            "data:image/x-icon;base64,{}",
            STANDARD.encode(bytes)
        ))
    } else {
        raster_data(&bytes)
    }
}

fn download_public_image(value: &str, limit: usize) -> Option<Vec<u8>> {
    let mut current = canonical_remote_url(value)?;
    for _ in 0..=3 {
        let url = Url::parse(&current).ok()?;
        let mut client = Client::builder()
            .no_proxy()
            .referer(false)
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none());
        if let Host::Domain(host) = url.host()? {
            let port = url.port_or_known_default()?;
            let addresses: Vec<_> = (host, port)
                .to_socket_addrs()
                .ok()?
                .filter(|address| match address.ip() {
                    IpAddr::V4(ip) => public_v4(ip),
                    IpAddr::V6(ip) => public_v6(ip),
                })
                .collect();
            if addresses.is_empty() {
                return None;
            }
            client = client.resolve_to_addrs(host, &addresses);
        }
        let response = client.build().ok()?.get(url.clone()).send().ok()?;
        if response.status().is_redirection() {
            let location = response.headers().get(LOCATION)?.to_str().ok()?;
            current = canonical_remote_url(url.join(location).ok()?.as_str())?;
            continue;
        }
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|length| length > limit as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        response
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        return (bytes.len() <= limit).then_some(bytes);
    }
    None
}

pub fn download_remote(urls: Vec<String>) -> ImageData {
    let mut seen = HashSet::new();
    let urls: Vec<_> = urls
        .into_iter()
        .filter(|url| seen.insert(url.clone()))
        .take(MAX_IMAGES)
        .collect();
    thread::scope(|scope| {
        let size = urls.len().div_ceil(6).max(1);
        let workers = urls
            .chunks(size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|url| remote_image(url).map(|image| (url.clone(), image)))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let mut total = 0;
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap_or_default())
            .filter(|(_, image)| {
                total += image.len();
                total <= MAX_THREAD_IMAGE_BYTES * 4 / 3
            })
            .collect()
    })
}

pub const RESIZE_SCRIPT: &str = r##"
const frames = [...document.querySelectorAll("iframe[data-email]")];
function fit(frame) {
  if (frame.getBoundingClientRect().width === 0) return;
  const body = frame.contentDocument?.body;
  if (!body) return;
  const original = frame.contentDocument.querySelector("#grapemail-mail-content");
  if (!original) return;
  const style = frame.contentWindow.getComputedStyle(body);
  const chrome = ["marginTop","marginBottom","paddingTop","paddingBottom","borderTopWidth","borderBottomWidth"]
    .reduce((sum, key) => sum + (parseFloat(style[key]) || 0), 0);
  const height = Math.min(16000, Math.max(36, Math.ceil(Math.max(original.scrollHeight, original.getBoundingClientRect().height) + chrome) + 3));
  if (frame.height !== String(height)) frame.height = String(height);
}
for (const frame of frames) {
  let observer;
  const setup = () => {
    observer?.disconnect();
    const doc = frame.contentDocument;
    const content = doc?.querySelector("#grapemail-mail-content");
    if (!content) return;
    bindMailLinks(doc);
    observer = new ResizeObserver(() => fit(frame));
    observer.observe(content);
    fit(frame);
  };
  frame.addEventListener("load", setup);
  frame.closest("details")?.addEventListener("toggle", () => requestAnimationFrame(() => fit(frame)));
  setup();
}
window.addEventListener("resize", () => frames.forEach(fit));
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_links_keep_only_clickable_http_and_https_destinations() {
        let body = WebBody::new(
            r#"<a href="https://example.test/?a=1&amp;b=2">Open</a>
            <a href="javascript:alert(1)">Script</a><a href="file:///tmp/local">File</a>
            <a href="https://someone@example.test/">Credentials</a><a href="/relative">Relative</a>"#,
            HashMap::new(),
        );
        let document = body.document(&ImageData::new(), &ImageData::new());
        assert_eq!(document.matches(" href=").count(), 1);
        let href = document
            .split_once(" href=\"")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0;
        assert_eq!(href, "https://example.test/?a=1&amp;b=2");
    }

    #[test]
    fn plain_text_linkification_keeps_punctuation_and_escapes_markup() {
        let body = linkify_plain_text(
            "<b>Read</b> (https://example.test/a_(b)).\nhttps://example.test/?a=1&b=2",
        );
        assert!(body.starts_with("&lt;b&gt;Read&lt;/b&gt; ("));
        assert!(body.contains("https://example.test/a_(b)</a>).\n"));
        assert!(body.ends_with("https://example.test/?a=1&amp;b=2</a>"));
        assert_eq!(body.matches("<a href=").count(), 2);
        assert!(body.contains("href=\"https://example.test/?a=1&amp;b=2\""));
    }

    #[test]
    fn web_document_keeps_email_css_without_active_content_or_external_requests() {
        let html = r#"<html><head><style>.hero{color:#ab1234}</style></head><body class="mail" style="background:#fed">
            <table class="hero"><tr><td style="padding:9px">Message</td></tr></table>
            <img src="cid:picture"><img src="https://example.test/pixel" onerror="alert(1)">
            <script>alert(2)</script><iframe src="https://example.test/form"></iframe></body></html>"#;
        let source = InlineSource::Attachment {
            message_id: "m".into(),
            attachment_id: "a".into(),
        };
        let body = WebBody::new(html, HashMap::from([("picture".into(), source)]));
        assert_eq!(
            body.remote_urls().collect::<Vec<_>>(),
            ["https://example.test/pixel"]
        );
        assert_eq!(body.inline_attachments().collect::<Vec<_>>(), [("m", "a")]);
        let blocked = body.document(&ImageData::new(), &ImageData::new());
        assert!(blocked.contains(".hero{color:#ab1234}"));
        assert!(blocked.contains("padding:9px"));
        assert!(blocked.contains(r#"class="mail" style="background:#fed""#));
        assert!(!blocked.contains("example.test") && !blocked.contains("alert("));
        assert!(!blocked.contains("<iframe") && !blocked.contains(IMAGE_MARKER));
        let allowed = body.document(
            &HashMap::from([("m:a".into(), "data:image/png;base64,abc".into())]),
            &HashMap::from([(
                "https://example.test/pixel".into(),
                "data:image/png;base64,def".into(),
            )]),
        );
        assert!(allowed.contains("data:image/png;base64,abc"));
        assert!(allowed.contains("data:image/png;base64,def"));
        assert!(!allowed.contains("example.test"));
    }

    #[test]
    fn remote_images_reject_local_addresses_and_non_web_schemes() {
        for url in [
            "file:///Users",
            "http://127.0.0.1/x",
            "https://16843009@8.8.8.8/",
            "http://169.254.169.254/x",
            "http://[::ffff:10.0.0.1]/",
            "http://192.168.1.1/",
            "http://server.local/img",
            "https://example.test:8443/",
        ] {
            assert!(canonical_remote_url(url).is_none(), "{url}");
        }
        assert!(canonical_remote_url("https://8.8.8.8/example").is_some());
        assert_eq!(
            canonical_remote_url("//example.test/image#part").as_deref(),
            Some("https://example.test/image")
        );
        assert!(inline_data("PHN2Zz4=").is_none());
    }
}
