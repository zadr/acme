//! Safe wrapper around the Swift bridge to Apple Foundation Models.
//!
//! All `unsafe` code of acme is in this file. The rules:
//! - Strings we pass to Swift are borrowed for the call only.
//! - Strings Swift passes to our callbacks are borrowed for that call only.
//! - Contexts cross the boundary as `u64` values made from an `Arc` with
//!   `Arc::into_raw` + `expose_provenance`. The callback that ends an operation
//!   takes the `Arc` back, so state lives until that last callback returns.
//! - Tool calls run on their own Rust thread. A guard makes sure
//!   `acme_tool_complete` is called exactly once, also if the tool panics.
//! - Schema and tool-list handles are freed by `Drop` unless handed to Swift.

use acme_core::json::{Kind as JKind, Val};
use acme_core::models::{self, ErrorKind, ModelId, Usage};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, Condvar, Mutex};

/// Called on a Rust worker thread with (tool name, JSON arguments).
pub type ToolHandler = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    DeviceNotEligible,
    AppleIntelligenceOff,
    ModelNotReady,
    Unknown,
}

impl Availability {
    pub fn explain(self) -> &'static str {
        match self {
            Availability::Available => "The on-device model is ready.",
            Availability::DeviceNotEligible => "This Mac cannot run Apple Intelligence (Apple silicon is required).",
            Availability::AppleIntelligenceOff => {
                "Apple Intelligence is off. Turn it on in System Settings > Apple Intelligence & Siri."
            }
            Availability::ModelNotReady => "The model is still downloading or getting ready. Try again later.",
            Availability::Unknown => "The model is not available, for an unknown reason.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FmError {
    Cancelled,
    ContextFull,
    Refused(String),
    /// Private Cloud Compute quota is used up. Holds the reset time (Unix seconds) if known.
    Quota(Option<i64>),
    RateLimited(Option<i64>),
    Network(String),
    /// The OS refused the request because this program lacks the
    /// `com.apple.developer.private-cloud-compute` entitlement.
    NotEntitled,
    Other(String),
}

fn iso(secs: i64) -> String {
    crate::text(|s| acme_core::time::put_iso8601(s, secs))
}

impl std::fmt::Display for FmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FmError::Cancelled => write!(f, "cancelled"),
            FmError::ContextFull => write!(f, "the conversation is too long for the model's context"),
            FmError::Refused(m) => write!(f, "the model refused: {m}"),
            FmError::Quota(Some(r)) => write!(f, "the Private Cloud Compute quota is used up; it resets {}", iso(*r)),
            FmError::Quota(None) => write!(f, "the Private Cloud Compute quota is used up"),
            FmError::RateLimited(Some(r)) => write!(f, "rate limited; try again after {}", iso(*r)),
            FmError::RateLimited(None) => write!(f, "rate limited; try again later"),
            FmError::Network(m) => write!(f, "network problem: {m}"),
            FmError::NotEntitled => write!(
                f,
                "Private Cloud Compute refused this program: it needs the \
                 com.apple.developer.private-cloud-compute entitlement (see README)"
            ),
            FmError::Other(m) => write!(f, "{m}"),
        }
    }
}

/// Model Manager error 1046 is what an unentitled program gets back from
/// Private Cloud Compute.
pub fn is_entitlement_error(m: &str) -> bool {
    m.contains("ModelManagerError Code=1046") || m.contains("ModelManagerServices.ModelManagerError(rawValue: 1046)")
}

/// Maps the bridge's `kind|reset|message` error text to an error.
pub fn classify_error(msg: &str, model: Option<ModelId>) -> FmError {
    let e = models::parse_error(msg);
    match e.kind {
        ErrorKind::Cancelled => FmError::Cancelled,
        ErrorKind::ContextFull => FmError::ContextFull,
        ErrorKind::Refusal | ErrorKind::Guardrail => FmError::Refused(e.message.to_string()),
        ErrorKind::Quota => FmError::Quota(e.reset),
        ErrorKind::RateLimited => FmError::RateLimited(e.reset),
        ErrorKind::Network | ErrorKind::Unavailable => FmError::Network(e.message.to_string()),
        ErrorKind::Other if model == Some(ModelId::Pcc) && is_entitlement_error(e.message) => FmError::NotEntitled,
        ErrorKind::Other => FmError::Other(e.message.to_string()),
    }
}

/// Copies text into a C string, dropping NUL bytes.
pub fn c_string(s: &str) -> CString {
    let clean: Vec<u8> = s.bytes().filter(|b| *b != 0).collect();
    // No NUL bytes remain, so this cannot fail.
    CString::new(clean).unwrap_or_default()
}

/// Copies a borrowed C string from Swift.
///
/// # Safety
/// `p` must be NULL or a valid NUL-terminated string for the duration of the call.
unsafe fn borrowed(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller promises `p` is a valid, NUL-terminated string.
    Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn arc_to_u64<T>(a: Arc<T>) -> u64 {
    Arc::into_raw(a).expose_provenance() as u64
}

/// Takes back the `Arc` reference made by [`arc_to_u64`].
///
/// # Safety
/// `v` must come from `arc_to_u64::<T>`, and each value is taken back once.
unsafe fn u64_to_arc<T>(v: u64) -> Arc<T> {
    let p = std::ptr::with_exposed_provenance::<T>(v as usize);
    // SAFETY: the caller promises `p` came from `Arc::into_raw` and is reclaimed once.
    unsafe { Arc::from_raw(p) }
}

/// Borrows the value behind a `u64` made by [`arc_to_u64`], without taking it.
///
/// # Safety
/// `v` must come from `arc_to_u64::<T>`, and that reference must not have been taken back yet.
unsafe fn u64_borrow<'a, T>(v: u64) -> &'a T {
    let p = std::ptr::with_exposed_provenance::<T>(v as usize);
    // SAFETY: the caller promises the reference behind `p` is still held.
    unsafe { &*p }
}

/// Waits for a one-shot text result.
#[derive(Default)]
struct TextWait {
    value: Mutex<Option<String>>,
    ready: Condvar,
}

impl TextWait {
    fn set(&self, v: String) {
        if let Ok(mut g) = self.value.lock() {
            *g = Some(v);
            self.ready.notify_all();
        }
    }

    fn wait(&self) -> String {
        let Ok(mut g) = self.value.lock() else {
            return String::new();
        };
        loop {
            if let Some(v) = g.take() {
                return v;
            }
            match self.ready.wait(g) {
                Ok(next) => g = next,
                Err(_) => return String::new(),
            }
        }
    }
}

/// State of one running response.
struct Respond<'a> {
    on_chunk: Mutex<&'a mut (dyn FnMut(&str) + Send)>,
    done: Mutex<Option<Result<String, String>>>,
    finished: Condvar,
}

/// A tool call token that completes itself on drop if nobody else did.
struct Completer {
    token: u64,
    sent: bool,
}

impl Completer {
    fn finish(mut self, text: &str) {
        self.sent = true;
        let t = c_string(text);
        #[cfg(target_os = "macos")]
        // SAFETY: `token` came from `acme_rs_tool_call` and is completed exactly once (here).
        unsafe {
            sys::acme_tool_complete(self.token, t.as_ptr())
        };
        let _ = t;
    }
}

impl Drop for Completer {
    fn drop(&mut self) {
        if !self.sent {
            let t = c_string("error: the tool crashed");
            #[cfg(target_os = "macos")]
            // SAFETY: as in `finish`; this is the only completion for this token.
            unsafe {
                sys::acme_tool_complete(self.token, t.as_ptr())
            };
            let _ = t;
        }
    }
}

struct ToolCtx {
    handler: ToolHandler,
}

#[cfg(target_os = "macos")]
mod sys {
    use super::*;

    unsafe extern "C" {
        pub fn acme_fm_availability() -> i32;
        pub fn acme_fm_models(context: u64);
        pub fn acme_fm_pcc_request_increase() -> i32;

        pub fn acme_schema_scalar(kind: i32) -> *mut c_void;
        pub fn acme_schema_choices(choices: *const *const c_char, count: usize) -> *mut c_void;
        pub fn acme_schema_array(item: *mut c_void) -> *mut c_void;
        pub fn acme_schema_object() -> *mut c_void;
        pub fn acme_schema_object_add(
            object: *mut c_void,
            name: *const c_char,
            description: *const c_char,
            child: *mut c_void,
            optional: bool,
        );
        pub fn acme_schema_free(p: *mut c_void);
        pub fn acme_tools_new() -> *mut c_void;
        pub fn acme_tools_add(list: *mut c_void, name: *const c_char, description: *const c_char, params: *mut c_void);
        pub fn acme_tools_free(list: *mut c_void);

        pub fn acme_fm_session_create(
            model: *const c_char,
            instructions: *const c_char,
            tools: *mut c_void,
            tool_context: u64,
            error_context: u64,
        ) -> *mut c_void;
        pub fn acme_fm_session_respond(handle: *mut c_void, prompt: *const c_char, context: u64);
        pub fn acme_fm_session_usage(handle: *mut c_void, context: u64);
        pub fn acme_fm_session_cancel(handle: *mut c_void);
        pub fn acme_fm_session_destroy(handle: *mut c_void);
        pub fn acme_tool_complete(token: u64, text: *const c_char);
    }
}

// ---------- callbacks Swift calls (declared in swift/AcmeRust/AcmeRust.h) ----------

/// # Safety
/// Called by Swift with a `context` from [`Session::new`] that is still alive
/// (Swift's gate guarantees no call starts after the session is destroyed), and
/// valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn acme_rs_tool_call(context: u64, name: *const c_char, args: *const c_char, token: u64) {
    let completer = Completer { token, sent: false };
    // SAFETY: Swift passes valid strings for the duration of this call.
    let (Some(name), Some(args)) = (unsafe { borrowed(name) }, unsafe { borrowed(args) }) else {
        completer.finish("error: bad tool call");
        return;
    };
    // SAFETY: the session (which holds the `Arc<ToolCtx>`) is alive while Swift
    // can start a call; clone the handler so the thread does not need it.
    let handler = unsafe { u64_borrow::<ToolCtx>(context) }.handler.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("acme-tool-{name}"))
        .spawn(move || {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(&name, &args)));
            match out {
                Ok(text) => completer.finish(&text),
                Err(_) => drop(completer),
            }
        });
    // If the thread could not start, the closure (and its completer) was dropped,
    // which completes the call with an error.
    drop(spawned);
}

/// # Safety
/// `context` is a live `Respond` reference from [`Session::respond`]; `text` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn acme_rs_chunk(context: u64, text: *const c_char) {
    // SAFETY: `respond` holds a reference until `acme_rs_done` takes it back.
    let r = unsafe { u64_borrow::<Respond<'_>>(context) };
    // SAFETY: Swift passes a valid string for the call.
    if let Some(t) = unsafe { borrowed(text) }
        && let Ok(mut f) = r.on_chunk.lock()
    {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (*f)(&t)));
    }
}

/// # Safety
/// `context` is the `Respond` reference from [`Session::respond`]; called once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn acme_rs_done(context: u64, text: *const c_char, error: *const c_char) {
    // SAFETY: this is the one place that takes the reference back.
    let r = unsafe { u64_to_arc::<Respond<'_>>(context) };
    // SAFETY: Swift passes NULL or valid strings for the call.
    let result = match (unsafe { borrowed(text) }, unsafe { borrowed(error) }) {
        (Some(t), _) => Ok(t),
        (None, Some(e)) => Err(e),
        (None, None) => Err(String::from("other||no response")),
    };
    if let Ok(mut d) = r.done.lock() {
        *d = Some(result);
        r.finished.notify_all();
    }
}

/// # Safety
/// `context` is a `TextWait` reference made for this one result; called once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn acme_rs_text(context: u64, text: *const c_char) {
    // SAFETY: this is the one place that takes the reference back.
    let w = unsafe { u64_to_arc::<TextWait>(context) };
    // SAFETY: Swift passes a valid string for the call.
    w.set(unsafe { borrowed(text) }.unwrap_or_default());
}

/// Runs an operation that ends with one `acme_rs_text` call, and waits for it.
#[cfg(target_os = "macos")]
fn wait_text(start: impl FnOnce(u64)) -> String {
    let w = Arc::new(TextWait::default());
    start(arc_to_u64(w.clone()));
    w.wait()
}

// ---------- queries ----------

/// Availability of the on-device model.
#[cfg(target_os = "macos")]
pub fn availability() -> Availability {
    // SAFETY: no arguments, no memory ownership.
    match unsafe { sys::acme_fm_availability() } {
        0 => Availability::Available,
        1 => Availability::DeviceNotEligible,
        2 => Availability::AppleIntelligenceOff,
        3 => Availability::ModelNotReady,
        _ => Availability::Unknown,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn availability() -> Availability {
    Availability::DeviceNotEligible
}

/// The bridge's JSON report of every model (read it with `acme_core::models`).
#[cfg(target_os = "macos")]
pub fn models_report() -> String {
    // SAFETY: the bridge calls `acme_rs_text` once with this context.
    wait_text(|ctx| unsafe { sys::acme_fm_models(ctx) })
}

#[cfg(not(target_os = "macos"))]
pub fn models_report() -> String {
    String::from("[]")
}

/// Opens Apple's prompt to raise the Private Cloud Compute limit, if Apple offers one.
#[cfg(target_os = "macos")]
pub fn request_quota_increase() -> bool {
    // SAFETY: no arguments, no memory ownership.
    unsafe { sys::acme_fm_pcc_request_increase() == 1 }
}

#[cfg(not(target_os = "macos"))]
pub fn request_quota_increase() -> bool {
    false
}

// ---------- schemas ----------

#[cfg(target_os = "macos")]
struct Handle {
    p: *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
}

#[cfg(target_os = "macos")]
impl Handle {
    fn new(p: *mut c_void, free: unsafe extern "C" fn(*mut c_void)) -> Handle {
        Handle { p, free }
    }

    /// Hands the handle to a function that consumes it.
    fn into_raw(self) -> *mut c_void {
        let p = self.p;
        std::mem::forget(self);
        p
    }
}

#[cfg(target_os = "macos")]
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `p` is an owned handle that was not handed to Swift.
        unsafe { (self.free)(self.p) };
    }
}

/// Builds a Foundation Models schema from a JSON Schema subset: object,
/// array, string (with `enum`), integer, number, boolean.
#[cfg(target_os = "macos")]
fn schema(v: Val<'_>) -> Handle {
    let ty = v.str_at("type");
    let is = |t: &str| ty.is_some_and(|x| x.is(t));
    let h = |p| Handle::new(p, sys::acme_schema_free);
    if is("object") || v.get("properties").is_some() {
        // SAFETY: returns an owned handle.
        let obj = h(unsafe { sys::acme_schema_object() });
        let required: Vec<String> = v
            .get("required")
            .into_iter()
            .flat_map(|r| r.items())
            .filter_map(|i| i.as_str())
            .map(|s| crate::text(|o| s.decode_into(o)))
            .collect();
        for (k, child) in v.get("properties").into_iter().flat_map(|p| p.members()) {
            let name = crate::text(|o| k.decode_into(o));
            let desc = child
                .str_at("description")
                .map(|d| c_string(&crate::text(|o| d.decode_into(o))));
            let c = schema(child);
            let n = c_string(&name);
            let optional = !required.contains(&name);
            // SAFETY: `obj` is a live object handle; `c` is consumed; strings are valid for the call.
            unsafe {
                sys::acme_schema_object_add(
                    obj.p,
                    n.as_ptr(),
                    desc.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                    c.into_raw(),
                    optional,
                )
            };
        }
        return obj;
    }
    if is("array") {
        let item = v.get("items").filter(|i| i.kind() == JKind::Object).map(schema);
        // SAFETY: returns an owned handle.
        let item = item.unwrap_or_else(|| h(unsafe { sys::acme_schema_scalar(0) }));
        // SAFETY: `item` is consumed; returns an owned handle.
        return h(unsafe { sys::acme_schema_array(item.into_raw()) });
    }
    let kind = if is("integer") {
        1
    } else if is("number") {
        2
    } else if is("boolean") {
        3
    } else {
        0
    };
    let choices: Vec<CString> = v
        .get("enum")
        .into_iter()
        .flat_map(|e| e.items())
        .filter_map(|i| i.as_str())
        .map(|s| c_string(&crate::text(|o| s.decode_into(o))))
        .collect();
    if kind == 0 && !choices.is_empty() {
        let ptrs: Vec<*const c_char> = choices.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: `ptrs` holds `ptrs.len()` valid strings for the call; returns an owned handle.
        return h(unsafe { sys::acme_schema_choices(ptrs.as_ptr(), ptrs.len()) });
    }
    // SAFETY: returns an owned handle.
    h(unsafe { sys::acme_schema_scalar(kind) })
}

/// One tool for a session: name, description, and JSON Schema of the arguments.
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters_json: String,
}

// ---------- sessions ----------

struct Inner {
    handle: *mut c_void,
    model: ModelId,
    /// Keeps the tool context alive for Swift. Never read from Rust.
    _tools: Arc<ToolCtx>,
    /// Foundation Models allows one request per session at a time.
    busy: Mutex<()>,
}

// SAFETY: the Swift session is thread-safe for `cancel` and `destroy`;
// `respond` and `usage` are serialized by `busy`; `_tools` is `Send + Sync`.
unsafe impl Send for Inner {}
// SAFETY: see above.
unsafe impl Sync for Inner {}

impl Drop for Inner {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        // SAFETY: `handle` came from `acme_fm_session_create` and is destroyed once.
        // After this returns, Swift starts no new tool call with our context.
        unsafe {
            sys::acme_fm_session_destroy(self.handle)
        };
    }
}

/// One conversation with a model.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

/// Can stop a running `respond` from another thread.
#[derive(Clone)]
pub struct Canceller {
    inner: Arc<Inner>,
}

impl Canceller {
    pub fn cancel(&self) {
        #[cfg(target_os = "macos")]
        // SAFETY: `handle` is valid while `inner` is alive, and cancel is thread-safe.
        unsafe {
            sys::acme_fm_session_cancel(self.inner.handle)
        };
    }
}

impl Session {
    #[cfg(target_os = "macos")]
    pub fn new(
        model: ModelId,
        instructions: &str,
        tools: &[ToolSpec],
        handler: ToolHandler,
    ) -> Result<Session, FmError> {
        // SAFETY: returns an owned list handle.
        let list = Handle::new(unsafe { sys::acme_tools_new() }, sys::acme_tools_free);
        for t in tools {
            let params = match acme_core::json::parse(&t.parameters_json) {
                Ok(v) => schema(v),
                Err(_) => return Err(FmError::Other(format!("tool {} has an invalid schema", t.name))),
            };
            let (n, d) = (c_string(&t.name), c_string(&t.description));
            // SAFETY: `list` is live; `params` is consumed; strings are valid for the call.
            unsafe { sys::acme_tools_add(list.p, n.as_ptr(), d.as_ptr(), params.into_raw()) };
        }
        let ctx = Arc::new(ToolCtx { handler });
        let tool_context = Arc::as_ptr(&ctx).expose_provenance() as u64;
        let model_name = c_string(model.name());
        let instructions = c_string(instructions);
        let err = Arc::new(TextWait::default());
        let err_ctx = arc_to_u64(err.clone());
        // SAFETY: strings are valid for the call; `list` is consumed; the tool
        // context stays alive in `Inner`. On failure Swift calls `acme_rs_text`
        // with `err_ctx` before returning; on success it never uses `err_ctx`.
        let handle = unsafe {
            sys::acme_fm_session_create(
                model_name.as_ptr(),
                instructions.as_ptr(),
                list.into_raw(),
                tool_context,
                err_ctx,
            )
        };
        if handle.is_null() {
            return Err(classify_error(&err.wait(), Some(model)));
        }
        // Success: Swift will not use `err_ctx`, so take that reference back here.
        // SAFETY: `err_ctx` came from `arc_to_u64` and was not taken back by Swift.
        drop(unsafe { u64_to_arc::<TextWait>(err_ctx) });
        Ok(Session {
            inner: Arc::new(Inner {
                handle,
                model,
                _tools: ctx,
                busy: Mutex::new(()),
            }),
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn new(_: ModelId, _: &str, _: &[ToolSpec], _: ToolHandler) -> Result<Session, FmError> {
        Err(FmError::Other(String::from(
            "Foundation Models needs macOS 26 or later",
        )))
    }

    pub fn model(&self) -> ModelId {
        self.inner.model
    }

    pub fn canceller(&self) -> Canceller {
        Canceller {
            inner: self.inner.clone(),
        }
    }

    /// Token usage so far, as far as the OS reports it.
    #[cfg(target_os = "macos")]
    pub fn usage(&self) -> Usage {
        let Ok(_guard) = self.inner.busy.lock() else {
            return Usage::default();
        };
        // SAFETY: `handle` is valid; the bridge calls `acme_rs_text` once with this context.
        let text = wait_text(|ctx| unsafe { sys::acme_fm_session_usage(self.inner.handle, ctx) });
        Usage::parse(&text)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn usage(&self) -> Usage {
        Usage::default()
    }

    /// Sends a prompt and blocks until the answer is done. Text arrives in
    /// pieces through `on_chunk`, on another thread.
    #[cfg(target_os = "macos")]
    pub fn respond(&self, prompt: &str, on_chunk: &mut (dyn FnMut(&str) + Send)) -> Result<String, FmError> {
        let _guard = self
            .inner
            .busy
            .lock()
            .map_err(|_| FmError::Other(String::from("session lock poisoned")))?;
        let state = Arc::new(Respond {
            on_chunk: Mutex::new(on_chunk),
            done: Mutex::new(None),
            finished: Condvar::new(),
        });
        let prompt = c_string(prompt);
        // SAFETY: `handle` is valid; `prompt` is valid for the call; the bridge
        // calls `acme_rs_done` exactly once with this context, which takes the
        // reference back. Until then `on_chunk` stays borrowed by `state`.
        unsafe { sys::acme_fm_session_respond(self.inner.handle, prompt.as_ptr(), arc_to_u64(state.clone())) };
        let mut done = state
            .done
            .lock()
            .map_err(|_| FmError::Other(String::from("lock poisoned")))?;
        loop {
            if let Some(r) = done.take() {
                return r.map_err(|e| classify_error(&e, Some(self.inner.model)));
            }
            done = state
                .finished
                .wait(done)
                .map_err(|_| FmError::Other(String::from("lock poisoned")))?;
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn respond(&self, _: &str, _: &mut (dyn FnMut(&str) + Send)) -> Result<String, FmError> {
        Err(FmError::Other(String::from(
            "Foundation Models needs macOS 26 or later",
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_classified() {
        assert_eq!(classify_error("cancelled||cancelled", None), FmError::Cancelled);
        assert_eq!(classify_error("context||too long", None), FmError::ContextFull);
        assert!(matches!(classify_error("guardrail||no", None), FmError::Refused(_)));
        assert_eq!(
            classify_error("quota|1796083199|x", None),
            FmError::Quota(Some(1_796_083_199))
        );
        assert!(matches!(classify_error("boom", None), FmError::Other(_)));
        assert_eq!(
            classify_error(
                "other||Error Domain=ModelManagerServices.ModelManagerError Code=1046",
                Some(ModelId::Pcc)
            ),
            FmError::NotEntitled
        );
        assert!(FmError::Quota(Some(0)).to_string().contains("1970-01-01T00:00:00Z"));
    }

    #[test]
    fn c_strings_drop_nul() {
        assert_eq!(c_string("a\0b").as_bytes(), b"ab");
    }

    #[test]
    fn text_wait_round_trip() {
        let w = Arc::new(TextWait::default());
        let v = arc_to_u64(w.clone());
        let t = std::thread::spawn(move || {
            let s = c_string("hello");
            // SAFETY: `v` came from `arc_to_u64` and is taken back once, by this call.
            unsafe { acme_rs_text(v, s.as_ptr()) };
        });
        assert_eq!(w.wait(), "hello");
        t.join().unwrap();
        assert_eq!(Arc::strong_count(&w), 1);
    }

    /// Plays Swift's part of a response from another thread: chunks, then done.
    /// Checks the `Respond` state's lifetime and the waiting logic, under Miri too.
    #[test]
    fn respond_callbacks_round_trip() {
        for fail in [false, true] {
            let mut seen = String::new();
            let mut on_chunk = |t: &str| seen.push_str(t);
            let state = Arc::new(Respond {
                on_chunk: Mutex::new(&mut on_chunk),
                done: Mutex::new(None),
                finished: Condvar::new(),
            });
            let ctx = arc_to_u64(state.clone());
            std::thread::scope(|s| {
                s.spawn(move || {
                    for piece in ["Hel", "lo"] {
                        let p = c_string(piece);
                        // SAFETY: `ctx` is live until `acme_rs_done` below takes it back.
                        unsafe { acme_rs_chunk(ctx, p.as_ptr()) };
                    }
                    let (t, e) = (c_string("Hello"), c_string("context||too long"));
                    // SAFETY: called once; takes back the reference made by `arc_to_u64`.
                    unsafe {
                        acme_rs_done(
                            ctx,
                            if fail { std::ptr::null() } else { t.as_ptr() },
                            if fail { e.as_ptr() } else { std::ptr::null() },
                        )
                    };
                });
                let mut done = state.done.lock().unwrap();
                while done.is_none() {
                    done = state.finished.wait(done).unwrap();
                }
                let r = done.take().unwrap();
                if fail {
                    assert_eq!(classify_error(&r.unwrap_err(), None), FmError::ContextFull);
                } else {
                    assert_eq!(r.unwrap(), "Hello");
                }
            });
            assert_eq!(Arc::strong_count(&state), 1);
            drop(state);
            assert_eq!(seen, "Hello");
        }
    }

    fn live() -> bool {
        std::env::var("ACME_LIVE").is_ok() && availability() == Availability::Available
    }

    /// Talks to the real model. Run with `ACME_LIVE=1 cargo test -- --ignored live`.
    #[test]
    #[ignore = "needs Apple Intelligence; set ACME_LIVE=1"]
    #[cfg(target_os = "macos")]
    fn live_tool_call() {
        if !live() {
            return;
        }
        let tools = [ToolSpec {
            name: "get_secret".into(),
            description: "Returns the secret word".into(),
            parameters_json: r#"{"type":"object","properties":{"reason":{"type":"string","description":"Why you need it"}},"required":["reason"]}"#.into(),
        }];
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = calls.clone();
        let s = Session::new(
            ModelId::OnDevice,
            "You are helpful. Use tools when asked.",
            &tools,
            Arc::new(move |_, _| {
                c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                String::from("The secret word is BANANA.")
            }),
        )
        .unwrap();
        let mut seen = String::new();
        let out = s
            .respond("Call get_secret and tell me the secret word.", &mut |t| {
                seen.push_str(t)
            })
            .unwrap();
        eprintln!("model said: {out:?}");
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 1);
        assert!(out.to_ascii_uppercase().contains("BANANA"));
        assert_eq!(seen, out);
        eprintln!("usage: {}", crate::text(|o| s.usage().put_description(o)));
    }

    #[test]
    #[ignore = "needs macOS; set ACME_LIVE=1"]
    #[cfg(target_os = "macos")]
    fn live_models_report() {
        if !live() {
            return;
        }
        let r = models_report();
        assert!(models::find(&r, ModelId::OnDevice).is_some(), "{r}");
        assert!(models::find(&r, ModelId::Pcc).is_some(), "{r}");
        for m in models::parse_models(&r) {
            eprintln!("{}", crate::text(|o| m.put_description(o)));
        }
    }

    #[test]
    #[ignore = "needs Private Cloud Compute; set ACME_LIVE=1"]
    #[cfg(target_os = "macos")]
    fn live_pcc() {
        if !live() || !models::find(&models_report(), ModelId::Pcc).is_some_and(|m| m.usable()) {
            return;
        }
        let s = Session::new(ModelId::Pcc, "Answer in one word.", &[], Arc::new(|_, _| String::new())).unwrap();
        match s.respond("What color is the sky on a clear day?", &mut |_| {}) {
            Ok(out) => assert!(!out.is_empty()),
            // Unsigned builds get this. It is the expected result without a provisioning profile.
            Err(FmError::NotEntitled) => eprintln!("pcc: not entitled (expected for unsigned builds)"),
            Err(e) => panic!("pcc failed: {e}"),
        }
    }
}
