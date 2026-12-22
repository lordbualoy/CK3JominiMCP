//! Jomini parsing, text decoding helpers and diagnostics.

pub mod diagnostics;
pub mod jomini;

pub use crate::parser::jomini::ParsedState;
pub use diagnostics::{
    Diagnostic, DiagnosticSummary, MissingDelimiterJson, RangeJson, build_diagnostics,
    introduces_new_errors, offset_range_json, position, range_json, summarize,
};

use ::jomini::Windows1252Encoding;
use ::jomini::text::syntax::ScalarToken;

/// Decode raw source bytes for JSON output. Valid UTF-8 is decoded as UTF-8;
/// otherwise the bytes are interpreted as Windows-1252 (the common CK3
/// encoding for legacy files).
pub fn decode_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => ::jomini::Encoding::decode(&Windows1252Encoding::new(), bytes).into_owned(),
    }
}

/// Decode a scalar token's value without its surrounding quotes. Quoted escape
/// sequences such as `\"` and `\\` are unescaped.
pub fn decode_scalar_value(token: &ScalarToken<'_, '_>) -> String {
    let bytes = token.as_bytes();
    if let Ok(text) = std::str::from_utf8(bytes) {
        if token.is_quoted() {
            let unescaped = ::jomini::text::unescape(bytes);
            return String::from_utf8_lossy(&unescaped).into_owned();
        }
        return text.to_string();
    }
    let encoding = Windows1252Encoding::new();
    ::jomini::Encoding::decode(&encoding, bytes).into_owned()
}

/// Decode a scalar token exactly as written in the source (including quotes).
pub fn decode_scalar_raw(token: &ScalarToken<'_, '_>) -> String {
    decode_bytes(token.text())
}

/// Maximum length for a value preview string in search/list outputs.
pub fn truncate_preview(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max_chars).collect();
    format!("{truncated}…")
}
