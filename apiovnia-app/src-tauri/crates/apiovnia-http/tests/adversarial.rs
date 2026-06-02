//! Adversarial inputs that reach the executor through `{{var}}` interpolation
//! (L2 regression guard). The resolver splices env values verbatim, so a
//! hostile value can carry a CRLF (header-injection) or swap the URL scheme
//! (`file://` SSRF). The executor must refuse both *before* anything goes on
//! the wire — these tests pin that, and never open a socket: every rejection
//! case fails during request build.
//!
//! Note: a connect failure is also `ExecutionError::InvalidRequest` (reqwest
//! classifies it as `is_request()`), so the *variant* alone can't distinguish
//! "input rejected" from "host unreachable". We assert on the error *message*
//! instead — the validation messages are specific.

use apiovnia_core::ids::{CollectionId, RequestId};
use apiovnia_core::model::{HttpMethod, KeyValue, Request};
use apiovnia_core::resolve_request;
use apiovnia_http::{Executor, ExecutorConfig};
use std::collections::HashMap;

fn blank() -> Request {
    Request::new_blank(
        RequestId::from_trusted("r"),
        CollectionId::from_trusted("c"),
        "t".into(),
        0,
        0,
    )
}

fn exec() -> Executor {
    Executor::new(&ExecutorConfig::default()).unwrap()
}

#[tokio::test]
async fn crlf_in_header_value_is_rejected() {
    let mut req = blank();
    // A reachable-looking URL so we'd notice if it ever actually dialed out —
    // but build_headers fails first, before any connection attempt.
    req.url = "http://127.0.0.1:9/".into();
    req.method = HttpMethod::Get;
    req.headers = vec![KeyValue {
        key: "X-Trace".into(),
        value: "ok\r\nX-Injected: pwned".into(),
        enabled: true,
    }];

    let msg = exec().execute(&req).await.unwrap_err().to_string();
    assert!(
        msg.contains("invalid header value"),
        "CRLF header value must be rejected with a header-validation error, got {msg:?}"
    );
}

#[tokio::test]
async fn file_scheme_initial_url_is_rejected() {
    let mut req = blank();
    req.url = "file:///etc/passwd".into();

    let msg = exec().execute(&req).await.unwrap_err().to_string();
    assert!(
        msg.contains("unsupported URL scheme"),
        "file: scheme must be rejected by the scheme guard, got {msg:?}"
    );
}

#[tokio::test]
async fn scheme_swap_via_env_var_is_rejected_end_to_end() {
    // The real L2 threat: an env var expands {{base}} into a file: URL. Prove
    // the full resolve → execute path refuses it, not just a hand-built URL.
    let mut base = blank();
    base.url = "{{base}}/data".into();
    let mut vars = HashMap::new();
    vars.insert("base".to_string(), "file:///etc/passwd".to_string());
    let resolved = resolve_request(&base, None, &vars);

    let msg = exec().execute(&resolved).await.unwrap_err().to_string();
    assert!(
        msg.contains("unsupported URL scheme"),
        "scheme-swapped URL must hit the scheme guard, got {msg:?}"
    );
}

#[tokio::test]
async fn clean_request_passes_input_validation() {
    // Counter-case: a well-formed https request with clean headers gets past
    // the guards. It then fails to *connect* to the dead port — a different
    // failure than input rejection — so the message carries neither the scheme
    // nor the header-validation text. Proves the rejections above are about the
    // input, not a blanket refusal.
    let mut req = blank();
    req.url = "https://127.0.0.1:9/".into();
    req.headers = vec![KeyValue {
        key: "X-Trace".into(),
        value: "clean".into(),
        enabled: true,
    }];

    let err = exec().execute(&req).await;
    if let Err(e) = err {
        let msg = e.to_string();
        assert!(
            !msg.contains("unsupported URL scheme") && !msg.contains("invalid header value"),
            "a clean request must not be rejected as invalid input, got {msg:?}"
        );
    }
    // Ok(...) would mean port 9 happened to answer — also fine, the input passed.
}
