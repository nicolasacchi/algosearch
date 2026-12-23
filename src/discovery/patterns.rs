use regex::Regex;
use std::sync::LazyLock;

/// Algolia application ID: exactly 10 uppercase alphanumeric chars.
pub static APP_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Z0-9]{10}").unwrap());

/// Legacy DocSearch API key: exactly 32 lowercase hex chars.
pub static LEGACY_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-f0-9]{32}").unwrap());

/// Modern Algolia API key: 20-64 mixed alphanumeric chars.
/// Must contain at least one letter and one digit (to exclude plain words or numbers).
pub static MODERN_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z0-9]{20,64}").unwrap());

/// Known property names that hold API keys.
pub const API_KEY_PROPERTIES: &[&str] = &[
    "apiKey",
    "apikey",
    "api_key",
    "api-key",
    "searchApiKey",
    "search_api_key",
    "searchKey",
    "algoliaApiKey",
    "algolia_api_key",
    "searchOnlyApiKey",
    "ALGOLIA_SEARCH_API_KEY",
    "ALGOLIA_API_KEY",
];

/// Known property names that hold application IDs.
pub const APP_ID_PROPERTIES: &[&str] = &[
    "appId",
    "appid",
    "app_id",
    "app-id",
    "applicationId",
    "application_id",
    "algoliaAppId",
    "algolia_app_id",
    "algoliaApplicationId",
    "ALGOLIA_APPLICATION_ID",
    "ALGOLIA_APP_ID",
];

/// Known property names that hold index names.
pub const INDEX_NAME_PROPERTIES: &[&str] = &[
    "indexName",
    "indexname",
    "index_name",
    "index-name",
    "algoliaIndex",
    "algolia_index",
    "algoliaIndexName",
    "ALGOLIA_INDEX_NAME",
];

/// Check if a potential modern key has mixed content (not all-alpha, not all-digit).
pub fn is_mixed_alphanumeric(s: &str) -> bool {
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    let has_alpha = s.chars().any(|c| c.is_ascii_alphabetic());
    has_digit && has_alpha
}

/// The part of `text` between two byte offsets, widened where an offset falls
/// inside a multi-byte character. Offsets past the end stop at the end.
pub fn window(text: &str, start: usize, end: usize) -> &str {
    &text[text.floor_char_boundary(start)..text.ceil_char_boundary(end)]
}

/// Score a potential API key based on surrounding context.
/// Higher score = more confident this is a real API key.
pub fn context_score(text: &str, key_offset: usize, key_len: usize) -> u8 {
    let mut score: u8 = 0;

    // Check if there's an app ID pattern within 500 chars
    let near = window(
        text,
        key_offset.saturating_sub(500),
        key_offset + key_len + 500,
    );

    if APP_ID_RE.is_match(near) {
        score += 3;
    }

    // Check if preceded by a known property name
    let prefix = window(text, key_offset.saturating_sub(50), key_offset);
    let prefix_lower = prefix.to_lowercase();

    for prop in API_KEY_PROPERTIES {
        if prefix_lower.contains(&prop.to_lowercase()) {
            score += 3;
            break;
        }
    }

    // Check for algolia/docsearch context in surrounding 2000 chars
    let ctx = window(
        text,
        key_offset.saturating_sub(1000),
        key_offset + key_len + 1000,
    )
    .to_lowercase();

    if ctx.contains("algolia") || ctx.contains("docsearch") {
        score += 2;
    }

    score
}

/// Minimum confidence score for a modern key to be considered a candidate.
pub const MIN_CONFIDENCE: u8 = 3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_id_regex_matches_valid() {
        assert!(APP_ID_RE.is_match("TESTAPP001"));
        assert!(APP_ID_RE.is_match("TESTAPP002"));
        assert!(APP_ID_RE.is_match("1TESTAPP03"));
    }

    #[test]
    fn test_app_id_regex_rejects_lowercase() {
        // Should not match a purely lowercase string of 10 chars
        assert!(!APP_ID_RE.is_match("abcdefghij"));
    }

    #[test]
    fn test_legacy_key_matches_32_hex() {
        assert!(LEGACY_KEY_RE.is_match("00000000000000000000000000000001"));
        assert!(LEGACY_KEY_RE.is_match("00000000000000000000000000000002"));
    }

    #[test]
    fn test_legacy_key_rejects_short() {
        assert!(!LEGACY_KEY_RE.is_match("00000000000000000001"));
    }

    #[test]
    fn test_modern_key_matches_long_alphanumeric() {
        assert!(MODERN_KEY_RE.is_match("Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv"));
    }

    #[test]
    fn test_is_mixed_alphanumeric() {
        assert!(is_mixed_alphanumeric("abc123def"));
        assert!(!is_mixed_alphanumeric("abcdefgh"));
        assert!(!is_mixed_alphanumeric("12345678"));
    }

    #[test]
    fn test_windows_never_split_a_character() {
        let key = "Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv";
        for pad in 0..3 {
            let side = "€".repeat(1000);
            let text = format!("{}{side}{key}{side}{}", "a".repeat(pad), "a".repeat(pad));
            let offset = text.find(key).unwrap();
            assert_eq!(context_score(&text, offset, key.len()), 0);
        }
        assert_eq!(window("aèb", 2, 2), "è");
        assert_eq!(window("abc", 1, 99), "bc");
    }

    #[test]
    fn test_context_score_near_app_id() {
        let text = "var appId='TESTAPP001'; var apiKey='Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv';";
        // The key starts at index 42
        let key_offset = text.find("Ab1Cd2").unwrap();
        let score = context_score(text, key_offset, 32);
        // Should have: +3 for nearby app_id, +3 for apiKey property name
        assert!(score >= 3);
    }

    #[test]
    fn test_context_score_isolated_string() {
        // No algolia context, no app_id nearby
        let text = "var something = 'Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv';";
        let key_offset = text.find("Ab1Cd2").unwrap();
        let score = context_score(text, key_offset, 32);
        assert!(score < MIN_CONFIDENCE);
    }

    #[test]
    fn test_context_score_algolia_context() {
        let text = "algolia: { key: 'Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv' }";
        let key_offset = text.find("Ab1Cd2").unwrap();
        let score = context_score(text, key_offset, 32);
        // Should get +2 for algolia context
        assert!(score >= 2);
    }
}
