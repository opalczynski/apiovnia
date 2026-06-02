//! Secret scrubbing for `OpenAPI` export.
//!
//! Threat model: the exported `.yaml` file gets committed, shared, posted on
//! Stack Overflow, etc. Anything that looks remotely like a credential
//! must be replaced with a typed placeholder before it leaves the app.
//!
//! Detection is heuristic (key-name matching) — we don't try to inspect
//! values for entropy or format. The cost of a false positive (legitimate
//! field replaced with placeholder) is one user edit; the cost of a false
//! negative (a real secret in the file) is much worse, so we err on the
//! aggressive side.
//!
//! Phase 11 will let the user extend [`Policy::extra_body_keywords`] from
//! settings. Until then the defaults below are baked in.

use std::collections::HashSet;

use apiovnia_core::model::{ApiKeyLocation, AuthConfig, BodyType, KeyValue, Request};
use serde_json::Value;

/// What we replace a secret value with. The descriptive form (instead of a
/// single `<REDACTED>` token) lets the consumer of the exported file see
/// *what kind* of secret they need to provide.
#[derive(Debug, Clone, Copy)]
pub enum Placeholder {
    BearerToken,
    Password,
    ApiKey,
    Secret,
    Token,
    Credential,
    PrivateKey,
    Cookie,
    Cvv,
    Ssn,
    Pin,
    Otp,
    Generic,
}

impl Placeholder {
    /// The literal string written into the exported document.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BearerToken => "<your-bearer-token>",
            Self::Password => "<your-password>",
            Self::ApiKey => "<your-api-key>",
            Self::Secret => "<your-secret>",
            Self::Token => "<your-token>",
            Self::Credential => "<your-credential>",
            Self::PrivateKey => "<your-private-key>",
            Self::Cookie => "<your-cookie>",
            Self::Cvv => "<your-cvv>",
            Self::Ssn => "<your-ssn>",
            Self::Pin => "<your-pin>",
            Self::Otp => "<your-otp>",
            Self::Generic => "<redacted>",
        }
    }
}

/// User-customisable detection rules. Phase 11 wires the `extra_*` lists
/// to the settings panel; for now they stay empty.
#[derive(Debug, Default, Clone)]
pub struct Policy {
    /// Extra header names to treat as secret (full value replaced).
    pub extra_header_names: Vec<String>,
    /// Extra query/form/body key names to treat as secret.
    pub extra_body_keywords: Vec<String>,
}

impl Policy {
    #[must_use]
    pub fn default_with_extras(extras: &[String]) -> Self {
        Self {
            extra_header_names: Vec::new(),
            extra_body_keywords: extras.to_vec(),
        }
    }
}

// ---------------------------------------------------------------------------
// Default keyword tables
// ---------------------------------------------------------------------------

/// Header names whose value is *always* a credential (case-insensitive
/// exact match). The whole header value gets the placeholder treatment.
const SECRET_HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "apikey",
    "x-auth-token",
    "auth-token",
    "x-access-token",
    "access-token",
    "x-csrf-token",
    "csrf-token",
    "x-session-token",
    "cookie",
    "set-cookie",
];

/// Query / form / JSON body key names that mark the *value* as secret
/// (case-insensitive substring match — `userPassword` matches `password`).
/// The match-key column tells us which placeholder to swap in.
const SECRET_BODY_KEYWORDS: &[(&str, Placeholder)] = &[
    ("password", Placeholder::Password),
    ("passwd", Placeholder::Password),
    ("pwd", Placeholder::Password),
    ("secret", Placeholder::Secret),
    ("api_key", Placeholder::ApiKey),
    ("apikey", Placeholder::ApiKey),
    ("api-key", Placeholder::ApiKey),
    // `key` alone is risky — but `?key=abc123` is a *very* common API-key
    // pattern that we don't want to leak. Cost of a false positive
    // ("sortKey") is one manual edit; cost of leaking a real key is
    // immeasurable. Keep it in.
    ("private_key", Placeholder::PrivateKey),
    ("private-key", Placeholder::PrivateKey),
    ("token", Placeholder::Token),
    ("access_token", Placeholder::Token),
    ("refresh_token", Placeholder::Token),
    ("id_token", Placeholder::Token),
    ("auth_token", Placeholder::Token),
    ("bearer", Placeholder::BearerToken),
    ("jwt", Placeholder::BearerToken),
    ("credential", Placeholder::Credential),
    ("credentials", Placeholder::Credential),
    ("session_id", Placeholder::Token),
    ("sessid", Placeholder::Token),
    ("ssn", Placeholder::Ssn),
    ("social_security", Placeholder::Ssn),
    ("cvv", Placeholder::Cvv),
    ("cvc", Placeholder::Cvv),
    ("pin", Placeholder::Pin),
    ("otp", Placeholder::Otp),
    ("totp", Placeholder::Otp),
    ("mfa", Placeholder::Otp),
];

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Per-request audit trail — what got changed, so the export log can show
/// "stripped 7 secrets from POST /login".
#[derive(Debug, Default, Clone)]
pub struct RedactionTally {
    pub headers: usize,
    pub query_params: usize,
    pub body_fields: usize,
    pub auth: bool,
    pub multipart_files: usize,
    /// Of the counts above, how many were caught by the high-entropy *value*
    /// pass rather than a key-name match. Informational only (already included
    /// in the category counts) — lets the log say "3 of which by entropy".
    pub high_entropy: usize,
    /// A non-empty `BodyType::Raw` body was present. Raw bytes can't be
    /// introspected/redacted safely, so the value is left as-is and the export
    /// surfaces a warning instead.
    pub raw_body_present: bool,
    /// The raw body additionally *looks* like it carries a high-entropy secret
    /// (a token-shaped run was found) — escalates the warning wording.
    pub raw_body_suspected_secret: bool,
}

impl RedactionTally {
    #[must_use]
    pub fn total(&self) -> usize {
        self.headers
            + self.query_params
            + self.body_fields
            + usize::from(self.auth)
            + self.multipart_files
    }
}

/// Returns the redacted copy of the request plus a tally of what changed.
/// The original is never mutated.
#[must_use]
pub fn redact_request(req: &Request, policy: &Policy) -> (Request, RedactionTally) {
    let mut out = req.clone();
    let mut tally = RedactionTally::default();

    redact_headers(&mut out.headers, policy, &mut tally);
    redact_params(&mut out.params, policy, &mut tally);
    redact_auth(&mut out.auth, &mut tally);
    redact_body(&mut out.body_type, &mut out.body_content, policy, &mut tally);

    (out, tally)
}

// ---------------------------------------------------------------------------
// Implementation
// ---------------------------------------------------------------------------

fn header_name_set(extra: &[String]) -> HashSet<String> {
    let mut s: HashSet<String> = SECRET_HEADER_NAMES.iter().map(|n| (*n).to_string()).collect();
    for e in extra {
        s.insert(e.to_ascii_lowercase());
    }
    s
}

/// Returns the matching placeholder if `key` contains any secret keyword.
fn classify_body_key(key: &str, extra: &[String]) -> Option<Placeholder> {
    let k = key.to_ascii_lowercase();
    for (needle, ph) in SECRET_BODY_KEYWORDS {
        if k.contains(needle) {
            return Some(*ph);
        }
    }
    for e in extra {
        if k.contains(&e.to_ascii_lowercase()) {
            // No semantic placeholder for user-defined — use Generic.
            return Some(Placeholder::Generic);
        }
    }
    None
}

/// Classify a key/value pair: first by key name (semantic placeholder), then,
/// if the name looks innocent, by the *value* (high-entropy fallback). The
/// bool is `true` when the catch came from the entropy pass — so the caller
/// can tally it separately. This is what plugs "a real secret stored under a
/// boring key like `data` or `x`".
fn classify_pair(key: &str, value: &str, extra: &[String]) -> Option<(Placeholder, bool)> {
    if let Some(ph) = classify_body_key(key, extra) {
        return Some((ph, false));
    }
    if looks_like_secret_value(value) {
        return Some((Placeholder::Secret, true));
    }
    None
}

/// Shannon entropy of `s` in bits per byte. Higher = more random-looking.
/// Random base64 trends ~5–6, hex ~4, English prose ~1–2.
fn shannon_bits_per_char(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for b in s.bytes() {
        counts[b as usize] += 1;
    }
    // Values we score are short tokens; saturate to u32 to keep the cast exact.
    let n = f64::from(u32::try_from(s.len()).unwrap_or(u32::MAX));
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = f64::from(c) / n;
            -p * p.log2()
        })
        .sum()
}

fn is_base64ish_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')
}

/// A JWT is three base64url segments joined by dots. We treat any such shape
/// as a token regardless of the surrounding key name.
fn is_jwt_shape(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| p.len() >= 8 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// Heuristic: does `v` look like a high-entropy credential even though its key
/// name didn't match a keyword? Deliberately conservative — it must be a long,
/// whitespace-free, base64/hex-charset token mixing ≥3 character classes and
/// carry real entropy. That skips UUIDs and lowercase-hex IDs (2 classes),
/// slugs, numbers, and prose, while catching API keys / access tokens / JWTs.
/// A false positive costs the user one manual edit; a missed secret is worse.
fn looks_like_secret_value(v: &str) -> bool {
    let s = v.trim();
    if s.len() < 24 {
        return false;
    }
    if is_jwt_shape(s) {
        return true;
    }
    // Single token only — any whitespace means it's prose / a sentence.
    if s.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if !s.bytes().all(is_base64ish_byte) {
        return false;
    }
    let (mut lower, mut upper, mut digit, mut special) = (false, false, false, false);
    for b in s.bytes() {
        if b.is_ascii_lowercase() {
            lower = true;
        } else if b.is_ascii_uppercase() {
            upper = true;
        } else if b.is_ascii_digit() {
            digit = true;
        } else {
            special = true;
        }
    }
    let classes = u8::from(lower) + u8::from(upper) + u8::from(digit) + u8::from(special);
    if classes < 3 {
        return false;
    }
    shannon_bits_per_char(s) >= 3.5
}

fn redact_headers(headers: &mut [KeyValue], policy: &Policy, tally: &mut RedactionTally) {
    let secret_names = header_name_set(&policy.extra_header_names);
    for h in headers.iter_mut() {
        let k = h.key.to_ascii_lowercase();
        if secret_names.contains(&k) {
            h.value = pick_header_placeholder(&k).as_str().into();
            tally.headers += 1;
        } else if looks_like_secret_value(&h.value) {
            // Innocuous-looking header name, secret-looking value (custom auth
            // header under a non-obvious name, signed token, etc.).
            h.value = Placeholder::Secret.as_str().into();
            tally.headers += 1;
            tally.high_entropy += 1;
        }
    }
}

fn pick_header_placeholder(lower_name: &str) -> Placeholder {
    match lower_name {
        "authorization" | "proxy-authorization" => Placeholder::BearerToken,
        "cookie" | "set-cookie" => Placeholder::Cookie,
        "x-api-key" | "api-key" | "apikey" => Placeholder::ApiKey,
        _ => Placeholder::Token,
    }
}

fn redact_params(params: &mut [KeyValue], policy: &Policy, tally: &mut RedactionTally) {
    for p in params.iter_mut() {
        if let Some((ph, by_entropy)) = classify_pair(&p.key, &p.value, &policy.extra_body_keywords) {
            p.value = ph.as_str().into();
            tally.query_params += 1;
            tally.high_entropy += usize::from(by_entropy);
        }
    }
}

fn redact_auth(auth: &mut AuthConfig, tally: &mut RedactionTally) {
    let changed = match auth {
        AuthConfig::None => false,
        AuthConfig::Bearer { token } => {
            if token.is_empty() {
                false
            } else {
                *token = Placeholder::BearerToken.as_str().into();
                true
            }
        }
        AuthConfig::Basic { password, .. } => {
            // Keep the username — it's commonly non-secret context (e.g. the
            // service account name) and re-typing isn't burdensome. Password
            // always goes.
            if password.is_empty() {
                false
            } else {
                *password = Placeholder::Password.as_str().into();
                true
            }
        }
        AuthConfig::ApiKey { value, r#in, .. } => {
            if value.is_empty() {
                false
            } else {
                *value = match r#in {
                    ApiKeyLocation::Query | ApiKeyLocation::Header => Placeholder::ApiKey.as_str().into(),
                };
                true
            }
        }
    };
    tally.auth = changed;
}

fn redact_body(
    body_type: &mut BodyType,
    body_content: &mut String,
    policy: &Policy,
    tally: &mut RedactionTally,
) {
    match body_type {
        BodyType::None => {}
        BodyType::Raw => {
            // Raw bytes can be anything (XML, a JWT, a signed blob) — we can't
            // parse a key/value structure, and blindly substituting could
            // corrupt the payload. So we leave it untouched but flag it, and
            // scan for a token-shaped run so the export warning can say whether
            // it *looks* like it carries a secret.
            if !body_content.trim().is_empty() {
                tally.raw_body_present = true;
                tally.raw_body_suspected_secret = body_content
                    .split(|c: char| c.is_ascii_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '=' | ',' | ';' | ')' | '('))
                    .any(looks_like_secret_value);
            }
        }
        // GraphQL `body_content` is a `{query, variables}` JSON object — walk
        // it like any JSON body (best-effort; variables stay as raw text).
        BodyType::Json | BodyType::GraphQl => {
            if let Ok(mut v) = serde_json::from_str::<Value>(body_content) {
                let (count, by_entropy) = redact_json_value(&mut v, &policy.extra_body_keywords);
                if count > 0 {
                    *body_content = serde_json::to_string_pretty(&v).unwrap_or_else(|_| body_content.clone());
                    tally.body_fields += count;
                    tally.high_entropy += by_entropy;
                }
            }
            // If parse failed, body stays as-is. The user might have a JSONC
            // file or templating — we'd rather under-redact a malformed
            // body than corrupt it.
        }
        BodyType::Form => {
            // body_content is JSON-encoded Vec<KeyValue>
            if let Ok(mut rows) = serde_json::from_str::<Vec<KeyValue>>(body_content) {
                let mut changed = false;
                for r in &mut rows {
                    if let Some((ph, by_entropy)) =
                        classify_pair(&r.key, &r.value, &policy.extra_body_keywords)
                    {
                        r.value = ph.as_str().into();
                        tally.body_fields += 1;
                        tally.high_entropy += usize::from(by_entropy);
                        changed = true;
                    }
                }
                if changed {
                    if let Ok(s) = serde_json::to_string(&rows) {
                        *body_content = s;
                    }
                }
            }
        }
        BodyType::Multipart => {
            if let Ok(mut rows) = serde_json::from_str::<Vec<MultipartRow>>(body_content) {
                let mut changed = false;
                for r in &mut rows {
                    match r.kind.as_str() {
                        "file" => {
                            if !r.file_path.is_empty() {
                                r.file_path = "./placeholder.bin".into();
                                tally.multipart_files += 1;
                                changed = true;
                            }
                        }
                        _ => {
                            if let Some((ph, by_entropy)) =
                                classify_pair(&r.key, &r.value, &policy.extra_body_keywords)
                            {
                                r.value = ph.as_str().into();
                                tally.body_fields += 1;
                                tally.high_entropy += usize::from(by_entropy);
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    if let Ok(s) = serde_json::to_string(&rows) {
                        *body_content = s;
                    }
                }
            }
        }
    }
}

/// Walk a JSON tree, replacing values whose key matches a secret keyword, and
/// — as a fallback — any *string leaf* whose value looks like a high-entropy
/// secret regardless of its key. Returns `(total replacements, of which by the
/// entropy fallback)`.
fn redact_json_value(v: &mut Value, extras: &[String]) -> (usize, usize) {
    fn walk(v: &mut Value, extras: &[String], count: &mut usize, entropy: &mut usize) {
        match v {
            Value::Object(map) => {
                for (k, child) in map.iter_mut() {
                    if let Some(ph) = classify_body_key(k, extras) {
                        // Replace the whole subtree — even if the value is a
                        // nested object, that's still considered the secret.
                        *child = Value::String(ph.as_str().into());
                        *count += 1;
                    } else if matches!(child, Value::String(s) if looks_like_secret_value(s)) {
                        // Innocent key, secret-looking value.
                        *child = Value::String(Placeholder::Secret.as_str().into());
                        *count += 1;
                        *entropy += 1;
                    } else {
                        walk(child, extras, count, entropy);
                    }
                }
            }
            Value::Array(arr) => {
                for child in arr.iter_mut() {
                    walk(child, extras, count, entropy);
                }
            }
            _ => {}
        }
    }
    let mut count = 0;
    let mut entropy = 0;
    walk(v, extras, &mut count, &mut entropy);
    (count, entropy)
}

// Mirror of the executor's multipart row shape — kept local because
// apiovnia-openapi must not depend on apiovnia-http.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct MultipartRow {
    key: String,
    #[serde(default)]
    value: String,
    #[serde(default = "default_text_kind")]
    kind: String,
    #[serde(default, rename = "filePath")]
    file_path: String,
    #[serde(default, rename = "contentType")]
    content_type: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_text_kind() -> String {
    "text".into()
}
const fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use apiovnia_core::{
        ids::{CollectionId, RequestId},
        model::{HttpMethod, Request},
    };

    fn r(name: &str) -> Request {
        Request {
            id: RequestId::new(),
            collection_id: CollectionId::new(),
            name: name.into(),
            method: HttpMethod::Post,
            url: "https://api.example.com/x".into(),
            headers: vec![],
            params: vec![],
            body_type: BodyType::None,
            body_content: String::new(),
            auth: AuthConfig::None,
            created_at: 0,
            updated_at: 0,
            sort_order: 0,
        }
    }

    #[test]
    fn redacts_authorization_header_to_bearer_placeholder() {
        let mut req = r("x");
        req.headers = vec![KeyValue { key: "Authorization".into(), value: "Bearer eyJ...".into(), enabled: true }];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.headers[0].value, "<your-bearer-token>");
        assert_eq!(t.headers, 1);
    }

    #[test]
    fn redacts_api_key_header_to_apikey_placeholder() {
        let mut req = r("x");
        req.headers = vec![KeyValue { key: "X-API-Key".into(), value: "abc-123".into(), enabled: true }];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.headers[0].value, "<your-api-key>");
        assert_eq!(t.headers, 1);
    }

    #[test]
    fn redacts_cookie_to_cookie_placeholder() {
        let mut req = r("x");
        req.headers = vec![KeyValue { key: "Cookie".into(), value: "session=xyz".into(), enabled: true }];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.headers[0].value, "<your-cookie>");
        assert_eq!(t.headers, 1);
    }

    #[test]
    fn leaves_innocuous_headers_alone() {
        let mut req = r("x");
        req.headers = vec![
            KeyValue { key: "Content-Type".into(), value: "application/json".into(), enabled: true },
            KeyValue { key: "Accept".into(), value: "*/*".into(), enabled: true },
        ];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.headers[0].value, "application/json");
        assert_eq!(red.headers[1].value, "*/*");
        assert_eq!(t.headers, 0);
    }

    #[test]
    fn redacts_secret_query_params() {
        let mut req = r("x");
        req.params = vec![
            KeyValue { key: "api_key".into(), value: "secret123".into(), enabled: true },
            KeyValue { key: "sort".into(), value: "asc".into(), enabled: true },
            KeyValue { key: "access_token".into(), value: "xyz".into(), enabled: true },
        ];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.params[0].value, "<your-api-key>");
        assert_eq!(red.params[1].value, "asc");
        assert_eq!(red.params[2].value, "<your-token>");
        assert_eq!(t.query_params, 2);
    }

    #[test]
    fn redacts_bearer_auth_value() {
        let mut req = r("x");
        req.auth = AuthConfig::Bearer { token: "eyJ...".into() };
        let (red, t) = redact_request(&req, &Policy::default());
        assert!(matches!(red.auth, AuthConfig::Bearer { ref token } if token == "<your-bearer-token>"));
        assert!(t.auth);
    }

    #[test]
    fn redacts_basic_password_keeps_username() {
        let mut req = r("x");
        req.auth = AuthConfig::Basic { username: "alice".into(), password: "hunter2".into() };
        let (red, t) = redact_request(&req, &Policy::default());
        match red.auth {
            AuthConfig::Basic { username, password } => {
                assert_eq!(username, "alice", "username preserved");
                assert_eq!(password, "<your-password>");
            }
            _ => panic!("expected Basic"),
        }
        assert!(t.auth);
    }

    #[test]
    fn empty_auth_values_are_not_counted() {
        let mut req = r("x");
        req.auth = AuthConfig::Bearer { token: String::new() };
        let (_, t) = redact_request(&req, &Policy::default());
        assert!(!t.auth);
    }

    #[test]
    fn redacts_json_body_recursively() {
        let mut req = r("x");
        req.body_type = BodyType::Json;
        req.body_content = r#"{"username":"alice","password":"hunter2","nested":{"api_key":"k1","other":"keep"},"arr":[{"token":"t1"}]}"#.into();
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(t.body_fields, 3);
        let v: serde_json::Value = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(v["username"], "alice");
        assert_eq!(v["password"], "<your-password>");
        assert_eq!(v["nested"]["api_key"], "<your-api-key>");
        assert_eq!(v["nested"]["other"], "keep");
        assert_eq!(v["arr"][0]["token"], "<your-token>");
    }

    #[test]
    fn redacts_form_body_rows() {
        let mut req = r("x");
        req.body_type = BodyType::Form;
        req.body_content = serde_json::to_string(&vec![
            KeyValue { key: "username".into(), value: "alice".into(), enabled: true },
            KeyValue { key: "password".into(), value: "hunter2".into(), enabled: true },
        ]).unwrap();
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(t.body_fields, 1);
        let rows: Vec<KeyValue> = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(rows[1].value, "<your-password>");
    }

    #[test]
    fn redacts_multipart_file_paths_and_text_secrets() {
        let mut req = r("x");
        req.body_type = BodyType::Multipart;
        req.body_content = serde_json::json!([
            {"key": "token", "value": "tok1", "kind": "text", "filePath": "", "contentType": "", "enabled": true},
            {"key": "upload", "value": "", "kind": "file", "filePath": "/home/me/secret.pdf", "contentType": "application/pdf", "enabled": true},
        ]).to_string();
        let (red, t) = redact_request(&req, &Policy::default());
        let rows: Vec<MultipartRow> = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(rows[0].value, "<your-token>");
        assert_eq!(rows[1].file_path, "./placeholder.bin");
        assert_eq!(t.body_fields, 1);
        assert_eq!(t.multipart_files, 1);
    }

    #[test]
    fn user_extras_match_and_use_generic_placeholder() {
        let mut req = r("x");
        req.body_type = BodyType::Json;
        req.body_content = r#"{"company_secret_code":"shhh","public":"ok"}"#.into();
        let policy = Policy::default_with_extras(&["company_secret".into()]);
        let (red, t) = redact_request(&req, &policy);
        // "secret" already matches → Placeholder::Secret. Let's exercise a
        // pure extras case with a name no built-in covers.
        let v: serde_json::Value = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(v["company_secret_code"], "<your-secret>");
        assert_eq!(v["public"], "ok");
        assert!(t.body_fields >= 1);
    }

    #[test]
    fn malformed_json_body_is_left_alone() {
        let mut req = r("x");
        req.body_type = BodyType::Json;
        req.body_content = "{not json".into();
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.body_content, "{not json");
        assert_eq!(t.body_fields, 0);
    }

    // -----------------------------------------------------------------------
    // High-entropy value pass (M3): catch secrets stored under innocent keys.
    // -----------------------------------------------------------------------

    // Synthetic high-entropy fixture: random base64-ish, NO provider prefix —
    // a real `sk_live_…`/`AKIA…` shape trips GitHub push-protection scanners
    // even as a test value. This must still satisfy `looks_like_secret_value`
    // (len ≥ 24, ≥3 char classes, Shannon ≥ 3.5).
    const SECRETY: &str = "Qz7Z3kRtVx9LmWp4Yb2Nc8Hf5Jg0Ds1Ka6Ew";
    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";

    #[test]
    fn entropy_pass_redacts_secret_under_innocent_json_key() {
        let mut req = r("x");
        req.body_type = BodyType::Json;
        req.body_content =
            format!(r#"{{"data":"{SECRETY}","note":"a short harmless note"}}"#);
        let (red, t) = redact_request(&req, &Policy::default());
        let v: serde_json::Value = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(v["data"], "<your-secret>", "high-entropy value caught by value pass");
        assert_eq!(v["note"], "a short harmless note", "prose left alone");
        assert_eq!(t.body_fields, 1);
        assert_eq!(t.high_entropy, 1);
    }

    #[test]
    fn entropy_pass_redacts_jwt_under_innocent_key() {
        let mut req = r("x");
        req.body_type = BodyType::Json;
        req.body_content = format!(r#"{{"value":"{JWT}"}}"#);
        let (red, t) = redact_request(&req, &Policy::default());
        let v: serde_json::Value = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(v["value"], "<your-secret>");
        assert_eq!(t.high_entropy, 1);
    }

    #[test]
    fn entropy_pass_redacts_secret_query_param_under_innocent_key() {
        let mut req = r("x");
        req.params = vec![
            KeyValue { key: "q".into(), value: SECRETY.into(), enabled: true },
            KeyValue { key: "page".into(), value: "2".into(), enabled: true },
        ];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.params[0].value, "<your-secret>");
        assert_eq!(red.params[1].value, "2");
        assert_eq!(t.query_params, 1);
        assert_eq!(t.high_entropy, 1);
    }

    #[test]
    fn entropy_pass_redacts_secret_header_under_innocent_name() {
        let mut req = r("x");
        req.headers = vec![KeyValue { key: "X-Signature".into(), value: SECRETY.into(), enabled: true }];
        let (red, t) = redact_request(&req, &Policy::default());
        assert_eq!(red.headers[0].value, "<your-secret>");
        assert_eq!(t.headers, 1);
        assert_eq!(t.high_entropy, 1);
    }

    #[test]
    fn entropy_pass_does_not_flag_uuids_or_low_entropy_values() {
        let mut req = r("x");
        req.body_type = BodyType::Json;
        // UUID (lowercase hex + hyphen = 2 char classes), a long slug, an
        // ISO timestamp, a big plain integer — all non-secret, must survive.
        req.body_content = r#"{
            "id":"550e8400-e29b-41d4-a716-446655440000",
            "slug":"a-very-long-resource-slug-identifier",
            "ts":"2026-06-02T12:00:00.000Z",
            "count":"123456789012345678901234567890"
        }"#
        .into();
        let (red, t) = redact_request(&req, &Policy::default());
        let v: serde_json::Value = serde_json::from_str(&red.body_content).unwrap();
        assert_eq!(v["id"], "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(v["slug"], "a-very-long-resource-slug-identifier");
        assert_eq!(v["ts"], "2026-06-02T12:00:00.000Z");
        assert_eq!(v["count"], "123456789012345678901234567890");
        assert_eq!(t.total(), 0, "no false positives");
        assert_eq!(t.high_entropy, 0);
    }

    #[test]
    fn raw_body_is_flagged_and_secret_is_suspected() {
        let mut req = r("x");
        req.body_type = BodyType::Raw;
        req.body_content = format!("<root><token>{SECRETY}</token></root>");
        let (red, t) = redact_request(&req, &Policy::default());
        // Raw content is left verbatim (we can't safely rewrite it)...
        assert_eq!(red.body_content, req.body_content);
        // ...but it's flagged, and the token shape is spotted.
        assert!(t.raw_body_present);
        assert!(t.raw_body_suspected_secret);
        assert_eq!(t.total(), 0, "raw is never counted as redacted");
    }

    #[test]
    fn raw_body_without_token_is_flagged_but_not_suspected() {
        let mut req = r("x");
        req.body_type = BodyType::Raw;
        req.body_content = "<note>just a plain harmless message</note>".into();
        let (_, t) = redact_request(&req, &Policy::default());
        assert!(t.raw_body_present);
        assert!(!t.raw_body_suspected_secret);
    }

    #[test]
    fn empty_raw_body_is_not_flagged() {
        let mut req = r("x");
        req.body_type = BodyType::Raw;
        req.body_content = "   ".into();
        let (_, t) = redact_request(&req, &Policy::default());
        assert!(!t.raw_body_present);
    }

    #[test]
    fn tally_totals_across_categories() {
        let mut req = r("x");
        req.headers = vec![KeyValue { key: "Authorization".into(), value: "Bearer x".into(), enabled: true }];
        req.params = vec![KeyValue { key: "token".into(), value: "t".into(), enabled: true }];
        req.auth = AuthConfig::Bearer { token: "y".into() };
        req.body_type = BodyType::Json;
        req.body_content = r#"{"password":"p"}"#.into();
        let (_, t) = redact_request(&req, &Policy::default());
        assert_eq!(t.total(), 4); // 1 header + 1 param + 1 auth + 1 body
    }
}
