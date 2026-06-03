// Couchbase Lite URLEndpointListener API (Enterprise only)
//
// Licensed under the Apache License, Version 2.0 (the "License");

#![cfg(feature = "enterprise")]
#![allow(non_upper_case_globals)]

use std::{
    ffi::c_void,
    ptr,
};

use crate::{
    CblRef, Result, check_error,
    collection::Collection,
    release,
    slice::from_str,
    c_api::{
        CBLCollection, CBLConnectionStatus, CBLError, CBLListenerAuthenticator,
        CBLListenerAuth_CreatePassword, CBLListenerAuth_Free,
        CBLURLEndpointListener, CBLURLEndpointListenerConfiguration,
        CBLURLEndpointListener_Create, CBLURLEndpointListener_Port,
        CBLURLEndpointListener_Start, CBLURLEndpointListener_Status,
        CBLURLEndpointListener_Stop, FLString,
    },
};

//======== AUTHENTICATOR

/// Closure invoked by the listener for each incoming Basic-Auth attempt.
/// Return `true` to accept the credentials, `false` to reject.
pub type PasswordAuthCallback = Box<dyn Fn(&str, &str) -> bool + Send + Sync + 'static>;

/// An authenticator that validates incoming connections via HTTP Basic.
///
/// Owns the underlying `CBLListenerAuthenticator` (released on drop) and the
/// trampoline context that bridges the C callback to the Rust closure.
pub struct ListenerAuthenticator {
    cbl_ref: *mut CBLListenerAuthenticator,
    // Boxed once and never moved — the C side holds a raw pointer to it.
    _context: Box<PasswordAuthContext>,
}

struct PasswordAuthContext {
    callback: PasswordAuthCallback,
}

impl CblRef for ListenerAuthenticator {
    type Output = *mut CBLListenerAuthenticator;
    fn get_ref(&self) -> Self::Output {
        self.cbl_ref
    }
}

impl ListenerAuthenticator {
    /// Build a password authenticator that delegates to a Rust closure.
    pub fn create_password<F>(callback: F) -> Self
    where
        F: Fn(&str, &str) -> bool + Send + Sync + 'static,
    {
        let mut context = Box::new(PasswordAuthContext {
            callback: Box::new(callback),
        });
        let context_ptr: *mut PasswordAuthContext = &mut *context;
        unsafe {
            let cbl_ref = CBLListenerAuth_CreatePassword(
                Some(password_auth_trampoline),
                context_ptr.cast::<c_void>(),
            );
            Self {
                cbl_ref,
                _context: context,
            }
        }
    }
}

unsafe extern "C" fn password_auth_trampoline(
    context: *mut c_void,
    username: FLString,
    password: FLString,
) -> bool {
    if context.is_null() {
        return false;
    }
    unsafe {
        let ctx = &*context.cast::<PasswordAuthContext>();
        let username = username.as_str().unwrap_or("");
        let password = password.as_str().unwrap_or("");
        (ctx.callback)(username, password)
    }
}

impl Drop for ListenerAuthenticator {
    fn drop(&mut self) {
        unsafe {
            if !self.cbl_ref.is_null() {
                CBLListenerAuth_Free(self.cbl_ref);
            }
        }
    }
}

// SAFETY: the underlying C object is internally thread-safe and the trampoline
// only reads the boxed context. The Box pinned alongside is `Send + Sync`
// because we require the user-supplied closure to be.
unsafe impl Send for ListenerAuthenticator {}
unsafe impl Sync for ListenerAuthenticator {}

//======== CONFIGURATION

/// Connection status reported by the listener.
#[derive(Debug, Clone, Copy)]
pub struct ConnectionStatus {
    pub connection_count: u64,
    pub active_connection_count: u64,
}

impl From<CBLConnectionStatus> for ConnectionStatus {
    fn from(s: CBLConnectionStatus) -> Self {
        Self {
            connection_count: s.connectionCount,
            active_connection_count: s.activeConnectionCount,
        }
    }
}

/// Idiomatic Rust mirror of `CBLURLEndpointListenerConfiguration`.
///
/// `tls_identity` is intentionally omitted from the public surface for now —
/// callers running with `disable_tls = true` (the common LAN-trust path) do
/// not need it; adding TLS-identity support is a follow-up wrapper.
pub struct ListenerConfiguration {
    pub collections: Vec<Collection>,
    pub port: u16,
    pub network_interface: Option<String>,
    pub disable_tls: bool,
    pub authenticator: Option<ListenerAuthenticator>,
    pub enable_delta_sync: bool,
    pub read_only: bool,
}

//======== LISTENER

/// A peer-to-peer URL endpoint listener.
///
/// Accepts incoming replicator connections from other Couchbase Lite peers on
/// the network. The CBL ref is owned (released on drop). Stop the listener
/// before dropping it to avoid leaking active connections.
pub struct UrlEndpointListener {
    cbl_ref: *mut CBLURLEndpointListener,
    // Keep the authenticator alive for the listener's lifetime — the C config
    // is copied into the listener but the C SDK does not retain our Rust-side
    // context box on its own.
    _authenticator: Option<ListenerAuthenticator>,
}

impl CblRef for UrlEndpointListener {
    type Output = *mut CBLURLEndpointListener;
    fn get_ref(&self) -> Self::Output {
        self.cbl_ref
    }
}

impl UrlEndpointListener {
    pub fn new(config: ListenerConfiguration) -> Result<Self> {
        // Stage raw collection pointers in a Vec we control for the duration
        // of `_Create`. The C SDK retains each collection internally.
        let mut collection_ptrs: Vec<*mut CBLCollection> =
            config.collections.iter().map(CblRef::get_ref).collect();

        let interface_slice = config
            .network_interface
            .as_ref()
            .map(|s| from_str(s))
            ;
        let interface_flstring: FLString = interface_slice
            .as_ref()
            .map_or(crate::slice::NULL_SLICE, |s| s.get_ref());

        let cbl_config = CBLURLEndpointListenerConfiguration {
            collections: if collection_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                collection_ptrs.as_mut_ptr()
            },
            collectionCount: collection_ptrs.len(),
            port: config.port,
            networkInterface: interface_flstring,
            disableTLS: config.disable_tls,
            tlsIdentity: ptr::null_mut(),
            authenticator: config
                .authenticator
                .as_ref()
                .map_or(ptr::null_mut(), CblRef::get_ref),
            enableDeltaSync: config.enable_delta_sync,
            readOnly: config.read_only,
        };

        let mut error = CBLError::default();
        let listener_ref =
            unsafe { CBLURLEndpointListener_Create(&cbl_config, &mut error) };
        check_error(&error)?;

        Ok(Self {
            cbl_ref: listener_ref,
            _authenticator: config.authenticator,
        })
    }

    /// Start accepting connections. Idempotent on the C side — calling on an
    /// already-running listener returns the existing port without error.
    pub fn start(&self) -> Result<()> {
        let mut error = CBLError::default();
        unsafe {
            CBLURLEndpointListener_Start(self.cbl_ref, &mut error);
        }
        check_error(&error)
    }

    /// Stop accepting new connections. Already-active replicators continue
    /// until their own clients drop them.
    pub fn stop(&self) {
        unsafe { CBLURLEndpointListener_Stop(self.cbl_ref) };
    }

    /// The port the listener is bound to. Returns 0 before `start()`.
    pub fn port(&self) -> u16 {
        unsafe { CBLURLEndpointListener_Port(self.cbl_ref) }
    }

    /// Current connection-count snapshot.
    pub fn status(&self) -> ConnectionStatus {
        unsafe { CBLURLEndpointListener_Status(self.cbl_ref) }.into()
    }
}

impl Drop for UrlEndpointListener {
    fn drop(&mut self) {
        unsafe {
            // Always stop before releasing — the C SDK does not implicitly
            // tear down listening sockets on release.
            if !self.cbl_ref.is_null() {
                CBLURLEndpointListener_Stop(self.cbl_ref);
                release(self.cbl_ref);
            }
        }
    }
}

unsafe impl Send for UrlEndpointListener {}
unsafe impl Sync for UrlEndpointListener {}
