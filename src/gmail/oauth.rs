use std::{
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::blocking::Client;
use security_framework::passwords::{get_generic_password, set_generic_password};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

const KEYCHAIN_SERVICE: &str = "dev.grapemail.gmail.oauth";
const KEYCHAIN_ACCOUNT: &str = "google-desktop-client";
pub(super) const ITEM_NOT_FOUND: i32 = -25300;
pub const MISSING_CONFIG: &str =
    "Enter a Google Desktop app client ID and secret in Gmail settings.";

const AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const FULL_MAIL_SCOPE: &str = "https://mail.google.com/";
const SIGN_IN_SCOPES: [&str; 4] = ["openid", "email", "profile", FULL_MAIL_SCOPE];

#[derive(Deserialize)]
struct ClientFile {
    installed: Option<Config>,
}

#[derive(Deserialize, Serialize)]
pub struct Config {
    pub client_id: String,
    client_secret: String,
}

#[derive(Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: u64,
    scope: Option<String>,
}

impl Config {
    pub fn new(client_id: String, client_secret: String) -> Result<Self, String> {
        let client_id = client_id.trim();
        let client_secret = client_secret.trim();
        let valid_id = client_id
            .strip_suffix(".apps.googleusercontent.com")
            .is_some_and(|prefix| {
                !prefix.is_empty()
                    && prefix
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            });
        if !valid_id {
            return Err("Enter the client ID from a Google Desktop app OAuth client.".into());
        }
        if client_secret.is_empty() || client_secret.chars().any(char::is_whitespace) {
            return Err("Enter the Google OAuth client secret.".into());
        }
        Ok(Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
        })
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(KEYCHAIN_ACCOUNT)
    }

    fn save_to(&self, account: &str) -> Result<(), String> {
        let data = serde_json::to_vec(self)
            .map_err(|_| "Could not prepare the Google OAuth credentials.")?;
        set_generic_password(KEYCHAIN_SERVICE, account, &data)
            .map_err(|_| "Could not save the Google OAuth credentials in macOS Keychain.".into())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        if let Some(config) = Self::load_from(KEYCHAIN_ACCOUNT)? {
            return Ok(config);
        }
        let file = std::fs::File::open(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => MISSING_CONFIG.to_owned(),
            _ => "Could not read the Google OAuth client file.".to_owned(),
        })?;
        let parsed: ClientFile = serde_json::from_reader(file)
            .map_err(|_| "The Google OAuth file is not valid Desktop app JSON.".to_owned())?;
        let config = parsed.installed.ok_or_else(|| MISSING_CONFIG.to_owned())?;
        Self::new(config.client_id, config.client_secret)
    }

    fn load_from(account: &str) -> Result<Option<Self>, String> {
        match get_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(data) => serde_json::from_slice(&data).map(Some)
                .map_err(|_| "The saved Google OAuth credentials are unreadable. Enter them again in Settings.".into()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(_) => Err("Could not read the Google OAuth credentials from macOS Keychain.".into()),
        }
    }
}

pub fn authorize(
    http: &Client,
    config: &Config,
    login_hint: Option<&str>,
) -> Result<Tokens, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Could not open the local Google sign-in callback.")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not open the local Google sign-in callback.")?
        .port();
    let redirect = format!("http://127.0.0.1:{port}");
    let state = random_value()?;
    let verifier = random_value()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let scopes = SIGN_IN_SCOPES.join(" ");
    let mut url = Url::parse(AUTH).expect("static Google authorization URL");
    url.query_pairs_mut().extend_pairs([
        ("client_id", config.client_id.as_str()),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("scope", &scopes),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("access_type", "offline"),
        ("prompt", "consent select_account"),
    ]);
    if let Some(email) = login_hint {
        url.query_pairs_mut().append_pair("login_hint", email);
    }
    listener
        .set_nonblocking(true)
        .map_err(|_| "Could not start the local Google sign-in callback.")?;
    webbrowser::open(url.as_str())
        .map_err(|_| "Could not open Google sign-in in the system browser.")?;
    let code = wait_for_code(&listener, &state)?;
    let tokens = token_request(
        http,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
            ("client_id", &config.client_id),
            ("client_secret", &config.client_secret),
        ],
    )?;
    if tokens.scope.as_deref().is_some_and(|scope| {
        !scope
            .split_ascii_whitespace()
            .any(|granted| granted == FULL_MAIL_SCOPE)
    }) {
        return Err("Google did not grant full Gmail access. Sign in again and allow access to read, send, and permanently delete Gmail messages.".into());
    }
    Ok(tokens)
}

pub fn refresh(http: &Client, config: &Config, token: &str) -> Result<Tokens, String> {
    token_request(
        http,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
            ("client_id", &config.client_id),
            ("client_secret", &config.client_secret),
        ],
    )
}

fn token_request(http: &Client, form: &[(&str, &str)]) -> Result<Tokens, String> {
    let response = http
        .post(TOKEN)
        .form(form)
        .send()
        .map_err(|_| "Could not reach Google’s sign-in service.")?;
    if response.status().is_success() {
        return response
            .json()
            .map_err(|_| "Google returned an unreadable token response.".into());
    }
    if response.status().as_u16() == 400 {
        if response
            .json::<serde_json::Value>()
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .as_deref()
            == Some("invalid_grant")
        {
            return Err(
                "Google sign-in expired or was revoked. Add the account again in Settings.".into(),
            );
        }
        return Err("Google rejected the OAuth request. Check the Desktop app client ID and secret in Settings.".into());
    }
    Err(format!(
        "Google sign-in failed (HTTP {}).",
        response.status().as_u16()
    ))
}

fn random_value() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "Could not generate the Google sign-in challenge.")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                if let Some(callback) = receive_callback(&mut stream, state) {
                    let message = if callback.is_ok() {
                        "Google sign-in received. You can return to GrapeMail."
                    } else {
                        "Google sign-in was canceled. You can return to GrapeMail."
                    };
                    let _ = respond(&mut stream, "200 OK", message);
                    return callback;
                }
                let _ = respond(
                    &mut stream,
                    "400 Bad Request",
                    "This is not a valid GrapeMail sign-in callback.",
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80))
            }
            Err(_) => return Err("The Google sign-in callback could not be read.".into()),
        }
    }
    Err("Google sign-in timed out. Try adding the account again.".into())
}

fn receive_callback(stream: &mut TcpStream, expected: &str) -> Option<Result<String, String>> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut line = String::new();
    use std::io::Read;
    BufReader::new(stream.take(8192))
        .read_line(&mut line)
        .ok()?;
    parse_request(&line, expected)
}

fn parse_request(line: &str, expected: &str) -> Option<Result<String, String>> {
    let mut parts = line.split_ascii_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    if !target.starts_with("/?") {
        return None;
    }
    let url = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let query = url.query_pairs().collect::<Vec<_>>();
    let mut states = query.iter().filter(|(key, _)| key == "state");
    if states.next()?.1 != expected || states.next().is_some() {
        return None;
    }
    if query.iter().any(|(key, _)| key == "error") {
        return Some(Err("Google sign-in was canceled or denied.".into()));
    }
    let code = query
        .iter()
        .find(|(key, value)| key == "code" && !value.is_empty())?
        .1
        .to_string();
    Some(Ok(code))
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{message}",
        message.len()
    )
}

#[cfg(test)]
mod tests {
    use super::parse_request;

    #[test]
    fn credentials_validate_and_trim_pasted_values() {
        assert!(super::Config::new("https://example.test".into(), "fake".into()).is_err());
        assert!(
            super::Config::new("sample.apps.googleusercontent.com".into(), " ".into()).is_err()
        );
        let config = super::Config::new(
            " sample.apps.googleusercontent.com ".into(),
            " sample-secret ".into(),
        )
        .unwrap();
        assert_eq!(config.client_id, "sample.apps.googleusercontent.com");
        assert_eq!(config.client_secret, "sample-secret");
    }

    #[test]
    #[ignore = "requires an unlocked macOS login Keychain"]
    fn keychain_credentials_round_trip_and_replace() {
        use security_framework::passwords::delete_generic_password;
        let account = format!("test-{}", super::random_value().unwrap());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = delete_generic_password(super::KEYCHAIN_SERVICE, &self.0);
            }
        }
        let cleanup = Cleanup(account);
        assert!(super::Config::load_from(&cleanup.0).unwrap().is_none());
        for secret in ["sample-secret", "replacement-secret"] {
            let config =
                super::Config::new("sample.apps.googleusercontent.com".into(), secret.into())
                    .unwrap();
            config.save_to(&cleanup.0).unwrap();
            let saved = super::Config::load_from(&cleanup.0).unwrap().unwrap();
            assert_eq!(saved.client_id, config.client_id);
            assert_eq!(saved.client_secret, secret);
        }
    }

    #[test]
    fn callback_requires_the_loopback_path_and_unique_state() {
        assert_eq!(
            parse_request("GET /?code=test%2Fok&state=nonce HTTP/1.1", "nonce"),
            Some(Ok("test/ok".into()))
        );
        for target in [
            "/wrong?code=x&state=nonce",
            "/?code=x&state=wrong",
            "/?code=x&state=nonce&state=second",
            "/?state=nonce",
        ] {
            assert!(parse_request(&format!("GET {target} HTTP/1.1"), "nonce").is_none());
        }
    }
}
