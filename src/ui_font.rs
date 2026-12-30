use std::borrow::Cow;

use wry::{
    WebViewBuilder,
    http::{Method, Response, StatusCode},
};

const SCHEME: &str = "grapemail-font";
const FONT: &[u8] = include_bytes!("../ui/fonts/GoogleSansFlex-UI.woff2");

pub const FACE: &str = r#"@font-face{font-family:"Google Sans Flex";src:url("grapemail-font://assets/ui.woff2") format("woff2");font-weight:100 1000;font-display:swap}"#;

pub fn add_to(builder: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    builder.with_custom_protocol(SCHEME.into(), |_, request| {
        let response = Response::builder();
        if request.method() == Method::GET && request.uri() == "grapemail-font://assets/ui.woff2" {
            response
                .header("Content-Type", "font/woff2")
                .header("Access-Control-Allow-Origin", "*")
                .header("Cache-Control", "public, max-age=31536000, immutable")
                .body(Cow::Borrowed(FONT))
        } else {
            response
                .status(StatusCode::NOT_FOUND)
                .body(Cow::Borrowed(&[] as &[u8]))
        }
        .expect("static font response")
    })
}
