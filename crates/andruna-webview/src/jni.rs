//! The natives of `org.andruna.webkit.HostBridge`, with the guest
//! convention:
//!
//! ```java
//! static native byte[] nativeCall(byte[] json, byte[] data);
//! static native byte[] nativeNext(int timeoutMs);
//! ```
//!
//! `nativeCall` queues a command (the JSON of [`crate::proto::Command`],
//! `data` its payload or null) and returns null, or answers at once
//! (`version`, `resourceData` when WebView2 stopped reading) with JSON,
//! or `pdfRead` with the bytes of a PDF.
//! `nativeNext` returns the next event as JSON, or
//! null after `timeoutMs`. Strings travel as UTF-8 byte arrays, so no
//! modified UTF-8 conversion is involved.
//!
//! They run on the calling guest thread and use the guest's `JNIEnv`
//! function table (guest code, called with the guest convention on that
//! same thread). Nothing unwinds into guest code: every body is guarded.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use serde_json::json;

use crate::host::Host;
use crate::proto::{self, Command};

/// `JNINativeInterface` slots (jni.h).
const GET_ARRAY_LENGTH: usize = 171;
const NEW_BYTE_ARRAY: usize = 176;
const GET_BYTE_ARRAY_REGION: usize = 200;
const SET_BYTE_ARRAY_REGION: usize = 208;
const EXCEPTION_CHECK: usize = 228;

type GetArrayLength = gty!(fn(usize, usize) -> i32);
type NewByteArray = gty!(fn(usize, i32) -> usize);
type ByteArrayRegion = gty!(fn(usize, usize, i32, i32, *mut u8));
type ExceptionCheck = gty!(fn(usize) -> u8);

/// A guest `JNIEnv*`.
struct Env(usize);

impl Env {
    /// The function in slot `i` of the env's table.
    ///
    /// # Safety
    ///
    /// `self.0` is a valid `JNIEnv*` of the calling thread and `F` is the
    /// type of slot `i`.
    unsafe fn slot<F: Copy>(&self, i: usize) -> F {
        // SAFETY: a JNIEnv points to a pointer to the function table,
        // which has more than 228 slots; each slot holds a function of
        // the type jni.h declares (the caller's contract).
        unsafe {
            let table = *(self.0 as *const *const usize);
            let f = *table.add(i);
            std::mem::transmute_copy(&f)
        }
    }

    /// The bytes of a Java `byte[]` (empty for null).
    ///
    /// # Safety
    ///
    /// As [`Env::slot`]; `array` is null or a local reference to a
    /// `byte[]`.
    unsafe fn bytes(&self, array: usize) -> Vec<u8> {
        if array == 0 {
            return Vec::new();
        }
        // SAFETY: jni.h slots with their prototypes; the buffer has the
        // array's length.
        unsafe {
            let len: GetArrayLength = self.slot(GET_ARRAY_LENGTH);
            let n = len(self.0, array).max(0);
            let mut v = vec![0u8; n as usize];
            let get: ByteArrayRegion = self.slot(GET_BYTE_ARRAY_REGION);
            get(self.0, array, 0, n, v.as_mut_ptr());
            v
        }
    }

    /// A new Java `byte[]` with `data` (0 when the allocation failed, with
    /// the exception pending).
    ///
    /// # Safety
    ///
    /// As [`Env::slot`].
    unsafe fn new_bytes(&self, data: &[u8]) -> usize {
        // SAFETY: jni.h slots with their prototypes; the region is within
        // the new array.
        unsafe {
            let new: NewByteArray = self.slot(NEW_BYTE_ARRAY);
            let a = new(self.0, data.len() as i32);
            let check: ExceptionCheck = self.slot(EXCEPTION_CHECK);
            if a == 0 || check(self.0) != 0 {
                return 0;
            }
            let set: ByteArrayRegion = self.slot(SET_BYTE_ARRAY_REGION);
            set(self.0, a, 0, data.len() as i32, data.as_ptr() as *mut u8);
            a
        }
    }
}

/// What `nativeCall` answers for a command: `Some(json)` for a query.
pub fn call(json: &[u8], data: Vec<u8>) -> Option<Vec<u8>> {
    match proto::parse(json) {
        Ok(Command::Version) => {
            let v = crate::browser_version();
            Some(json!({ "version": v }).to_string().into_bytes())
        }
        Ok(Command::Profile { suffix }) => {
            crate::host::set_suffix(&suffix);
            None
        }
        Ok(Command::PdfRead { token, drop }) => crate::pdf::read(token, drop),
        // A body's further parts go straight into its buffer (waiting
        // while it is full), not through the UI thread.
        Ok(Command::ResourceData { token, end, failed }) => {
            if crate::body::data(token, data, end, failed) {
                None
            } else {
                Some(json!({ "closed": true }).to_string().into_bytes())
            }
        }
        Ok(Command::Resource {
            token,
            status,
            mime,
            reason,
            encoding,
            headers,
            cors,
            pass,
            more: true,
            ..
        }) => {
            // The buffer exists before the first further part can come.
            let body = crate::body::start(token, data);
            let c = Command::Resource {
                token,
                status,
                mime,
                reason,
                encoding,
                headers,
                cors,
                pass,
                more: true,
                body: crate::body::BodyRef(Some(body)),
            };
            Host::get().send(c, Vec::new());
            None
        }
        Ok(c) => {
            Host::get().send(c, data);
            None
        }
        Err(e) => Some(json!({ "error": e }).to_string().into_bytes()),
    }
}

/// What `nativeNext` answers: the next event, or `None` after `timeout`.
pub fn next(timeout: Duration) -> Option<Vec<u8>> {
    Host::get()
        .next_event(timeout)
        .map(|e| e.to_string().into_bytes())
}

gfn! {
    /// `HostBridge.nativeCall(byte[] json, byte[] data)`.
    ///
    /// # Safety
    ///
    /// Called by ART with the calling thread's `JNIEnv*`, the class and
    /// two `byte[]` local references (or null).
    pub unsafe fn native_call(env: usize, _class: usize, json: usize, data: usize) -> usize {
        catch_unwind(AssertUnwindSafe(|| {
            let env = Env(env);
            // SAFETY: the contract of this function.
            let (j, d) = unsafe { (env.bytes(json), env.bytes(data)) };
            match call(&j, d) {
                // SAFETY: as above.
                Some(r) => unsafe { env.new_bytes(&r) },
                None => 0,
            }
        }))
        .unwrap_or(0)
    }
}

gfn! {
    /// `HostBridge.nativeNext(int timeoutMs)`.
    ///
    /// # Safety
    ///
    /// Called by ART with the calling thread's `JNIEnv*` and the class.
    pub unsafe fn native_next(env: usize, _class: usize, timeout_ms: i32) -> usize {
        catch_unwind(AssertUnwindSafe(|| {
            let t = Duration::from_millis(timeout_ms.max(0) as u64);
            match next(t) {
                // SAFETY: the contract of this function.
                Some(e) => unsafe { Env(env).new_bytes(&e) },
                None => 0,
            }
        }))
        .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_answered_at_once() {
        let r = call(br#"{"op":"version"}"#, Vec::new()).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&r).unwrap();
        assert!(v["version"].as_str().is_some(), "{v}");
        let e: serde_json::Value =
            serde_json::from_slice(&call(b"{", Vec::new()).unwrap()).unwrap();
        assert!(e["error"].is_string());
    }
}
