//! Tunable size/count caps for the whole app, in one place.
//!
//! Every limit that bounds memory, IPC payload size, or import blast-radius
//! lives here instead of as a scattered `const` inside the crate that happens
//! to enforce it. The point is twofold:
//!
//!   1. **Audit-ability** — one struct to read to know every guard the app
//!      relies on, and one place to change a baseline.
//!   2. **Settings-readiness** — the eventual Settings panel (Phase 12) only
//!      has to mutate this struct and rebuild the executor; the enforcement
//!      sites already read from it. There is deliberately **no UI and no
//!      persistence yet** — `Default` is the single source of truth and the
//!      values match what the code hardcoded before this struct existed.
//!
//! `Limits` is `Copy` and dependency-free so any crate (`http`, `openapi`,
//! the Tauri bin) can take it by value without reaching for `Arc`.

/// All app-wide size/count caps. See module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Max response-body bytes buffered into RAM + shipped to the frontend by
    /// `execute`. Past this the body is truncated (`body_truncated`); the
    /// socket read stops so a gzip bomb can't OOM us. `download_request`
    /// streams to disk and ignores this.
    pub response_body_bytes: usize,

    /// Max bytes of an **outgoing** body echoed back in the `SentRequest`
    /// preview (Request tab). We don't want to ship a multi-megabyte upload
    /// twice across IPC just to show it.
    pub sent_body_preview_bytes: usize,

    /// Max bytes of the synthesized **multipart** snapshot preview. Multipart
    /// bodies are assembled by hand (reqwest streams them, so they can't be
    /// `try_clone`d) — without a cap the hand-built preview string crossed IPC
    /// uncapped, unlike every other body kind.
    pub multipart_preview_bytes: usize,

    /// Max response-body bytes persisted into a `request_history` row. The
    /// live in-session viewer still sees the full body; this only bounds what
    /// lands in the at-rest DB so it stays lean.
    pub history_body_bytes: usize,

    /// Max size (bytes) of an `OpenAPI` spec file accepted by `import_openapi`.
    /// Checked before the file is read, so a hostile/auto-generated multi-GB
    /// spec — or a YAML alias bomb — can't be slurped into RAM or handed to
    /// the parser at all.
    pub import_file_bytes: u64,

    /// Max number of requests (operations) materialized from a single `OpenAPI`
    /// import. Defense-in-depth behind `import_file_bytes`: caps the per-op
    /// `Request` allocation even if a small file expands into a huge path map.
    /// Past this the import stops and warns rather than allocating unbounded.
    pub import_max_operations: usize,
}

impl Limits {
    /// The frozen baseline — every value here is what the corresponding site
    /// hardcoded before `Limits` existed, except the two genuinely-new import
    /// caps (`import_file_bytes`, `import_max_operations`).
    pub const DEFAULT: Self = Self {
        response_body_bytes: 2 * 1024 * 1024, // 2 MiB
        sent_body_preview_bytes: 16 * 1024,   // 16 KiB
        multipart_preview_bytes: 64 * 1024,   // 64 KiB
        history_body_bytes: 64 * 1024,        // 64 KiB
        import_file_bytes: 10 * 1024 * 1024,  // 10 MiB
        import_max_operations: 10_000,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
