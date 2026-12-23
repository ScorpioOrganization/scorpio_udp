//! C and C++ interface of ScorpioUdp. The header `include/scorpio_udp_ffi/scorpio_udp_ffi.h` explains every function, and
//! `docs/bindings.md` the choices behind it.
//!
//! This is the only crate with `unsafe`. What it relies on is said in the header: pointers are valid for the call or
//! NULL, and an endpoint is not used after `sudp_free`.

#![allow(clippy::missing_safety_doc)] // See above.

mod endpoint;
mod guard;
mod inbox;
mod signal;
mod sync;
#[cfg(test)]
mod tests;
mod types;
mod watched;

use std::ffi::{c_char, c_int, CStr};
use std::io;
use std::mem::ManuallyDrop;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use scorpio_udp::endpoint::{Config, ConnectionId, Reason, StreamConfig};
use scorpio_udp::udp::UdpConfig;

use guard::guard;
use inbox::Answer;

pub use endpoint::sudp_endpoint;
pub use types::*;

const VERSION: &CStr = match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
    Ok(version) => version,
    Err(_) => panic!("the version contains a NUL byte"),
};

/// The version of the library as a static, NUL terminated string. The caller must not free it.
#[no_mangle]
pub extern "C" fn scorpio_udp_ffi_version() -> *const c_char {
    VERSION.as_ptr()
}

// ---- Help for the functions below ----

/// Runs a call on an endpoint.
unsafe fn on(endpoint: *const sudp_endpoint, f: impl FnOnce(&sudp_endpoint) -> sudp_status) -> sudp_status {
    // SAFETY: from `sudp_start_udp` and not freed yet, or NULL.
    let Some(endpoint) = (unsafe { endpoint.as_ref() }) else { return SUDP_INVALID };
    if endpoint.health.is_broken() {
        return SUDP_PANIC;
    }
    guard(None, || Some(f(endpoint))).unwrap_or_else(|| {
        endpoint.health.set_broken();
        SUDP_PANIC
    })
}

/// Runs a call that has no other answer.
unsafe fn tell(endpoint: *const sudp_endpoint, f: impl FnOnce(&sudp_endpoint)) -> sudp_status {
    unsafe {
        on(endpoint, |e| {
            f(e);
            SUDP_OK
        })
    }
}

/// Runs a call that gives a value through a pointer.
unsafe fn ask<T>(
    endpoint: *const sudp_endpoint,
    out: *mut T,
    f: impl FnOnce(&sudp_endpoint) -> Result<T, sudp_status>,
) -> sudp_status {
    if out.is_null() {
        return SUDP_INVALID;
    }
    unsafe {
        on(endpoint, |e| match f(e) {
            Ok(value) => {
                // SAFETY: valid for the call. What was there is not dropped, it can be uninitialised.
                out.write(value);
                SUDP_OK
            }
            Err(status) => status,
        })
    }
}

/// Writes a text that is cut to `size` with its end. Nothing if `size` is 0.
pub(crate) unsafe fn write_text(target: *mut c_char, size: usize, text: &str) {
    let Some(room) = size.checked_sub(1) else { return };
    let mut length = text.len().min(room);
    while !text.is_char_boundary(length) {
        length -= 1;
    }
    // SAFETY: `target` has `size` bytes, more than `length`.
    unsafe {
        target.cast::<u8>().copy_from_nonoverlapping(text.as_ptr(), length);
        target.add(length).write(0);
    }
}

unsafe fn read_address(address: *const sudp_address) -> Option<SocketAddr> {
    // SAFETY: valid for the call or NULL.
    unsafe { address.as_ref() }.and_then(address_from_c)
}

unsafe fn read_stream_config(config: *const sudp_stream_config) -> Option<StreamConfig> {
    // SAFETY: valid for the call or NULL.
    match unsafe { config.as_ref() } {
        Some(config) => stream_config_from_c(config),
        None => Some(StreamConfig::default()),
    }
}

// ---- Addresses and settings ----

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_address_parse(text: *const c_char, address: *mut sudp_address) -> sudp_status {
    if text.is_null() || address.is_null() {
        return SUDP_INVALID;
    }
    guard(SUDP_PANIC, || {
        // SAFETY: a string that ends with 0.
        let text = unsafe { CStr::from_ptr(text) };
        match text.to_str().ok().and_then(|t| t.parse().ok()) {
            Some(parsed) => {
                // SAFETY: valid for the call.
                unsafe { address.write(address_to_c(parsed)) };
                SUDP_OK
            }
            None => SUDP_INVALID,
        }
    })
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_address_format(
    address: *const sudp_address,
    text: *mut c_char,
    size: usize,
) -> sudp_status {
    if text.is_null() {
        return SUDP_INVALID;
    }
    guard(SUDP_PANIC, || match unsafe { read_address(address) }.map(|a| a.to_string()) {
        Some(formatted) if formatted.len() < size => {
            // SAFETY: valid for the call.
            unsafe { write_text(text, size, &formatted) };
            SUDP_OK
        }
        _ => SUDP_INVALID,
    })
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_config_init(config: *mut sudp_config) {
    if !config.is_null() {
        // SAFETY: valid for the call.
        guard((), || unsafe { config.write(config_to_c(&Config::default(), &UdpConfig::default())) });
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_stream_config_init(config: *mut sudp_stream_config) {
    if !config.is_null() {
        // SAFETY: valid for the call.
        guard((), || unsafe { config.write(stream_config_to_c(&StreamConfig::default())) });
    }
}

// ---- Endpoint ----

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_start_udp(
    address: *const sudp_address,
    config: *const sudp_config,
    endpoint: *mut *mut sudp_endpoint,
    error: *mut c_char,
    error_size: usize,
) -> sudp_status {
    let fail = |status, text: &str| {
        if !error.is_null() {
            // SAFETY: valid for the call.
            unsafe { write_text(error, error_size, text) };
        }
        status
    };
    let panicked = "a bug in the library, see the output of the program";
    guard(None, || {
        let Some(address) = (unsafe { read_address(address) }) else {
            return Some(fail(SUDP_INVALID, "the address is missing or its version is not 4 or 6"));
        };
        if endpoint.is_null() {
            return Some(fail(SUDP_INVALID, "there is no place for the endpoint"));
        }
        // SAFETY: valid for the call or NULL.
        let config = match unsafe { config.as_ref() } {
            Some(config) => config_from_c(config),
            None => Some((Config::default(), UdpConfig::default())),
        };
        let Some((config, udp)) = config else {
            return Some(fail(SUDP_INVALID, "accept_connections is not 0 or 1"));
        };
        Some(match sudp_endpoint::start(address, &config, udp) {
            Ok(started) => {
                // SAFETY: valid for the call.
                unsafe { endpoint.write(Box::into_raw(Box::new(started))) };
                SUDP_OK
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidInput && e.raw_os_error().is_none() => {
                fail(SUDP_INVALID, "max_datagram, max_ack_delay_ms or idle_timeout_ms is outside its range")
            }
            Err(e) => fail(SUDP_SYSTEM, &e.to_string()),
        })
    })
    .unwrap_or_else(|| fail(SUDP_PANIC, panicked))
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_local_address(endpoint: *const sudp_endpoint, address: *mut sudp_address) -> sudp_status {
    unsafe { ask(endpoint, address, |e| Ok(address_to_c(e.address))) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_shutdown(endpoint: *mut sudp_endpoint) -> sudp_status {
    // SAFETY: from `sudp_start_udp` and not freed yet, or NULL.
    let Some(endpoint) = (unsafe { endpoint.as_ref() }) else { return SUDP_INVALID };
    // Not through `on`, because a broken endpoint has a thread and a socket too.
    if !guard(false, || {
        endpoint.shutdown();
        true
    }) {
        endpoint.health.set_broken();
    }
    if endpoint.health.is_broken() {
        SUDP_PANIC
    } else {
        SUDP_OK
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_free(endpoint: *mut sudp_endpoint) {
    if !endpoint.is_null() {
        // SAFETY: from `sudp_start_udp`, and nobody uses it any more. It is dropped even if `guard` sees a panic first.
        let endpoint = unsafe { Box::from_raw(endpoint) };
        guard((), move || drop(endpoint));
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_error(endpoint: *const sudp_endpoint, text: *mut c_char, size: usize) -> sudp_status {
    if text.is_null() {
        return SUDP_INVALID;
    }
    unsafe {
        on(endpoint, |e| match e.endpoint.error() {
            Some(error) => {
                write_text(text, size, &error.to_string());
                SUDP_OK
            }
            None => SUDP_EMPTY,
        })
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_connection_count(endpoint: *const sudp_endpoint, count: *mut usize) -> sudp_status {
    unsafe { ask(endpoint, count, |e| Ok(e.endpoint.connections())) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_dropped_datagrams(endpoint: *const sudp_endpoint, count: *mut u64) -> sudp_status {
    unsafe { ask(endpoint, count, |e| Ok(e.endpoint.dropped())) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_connection_statistics(
    endpoint: *const sudp_endpoint,
    connection: u64,
    statistics: *mut sudp_statistics,
) -> sudp_status {
    unsafe {
        ask(endpoint, statistics, |e| {
            let found = e.endpoint.statistics(ConnectionId(connection));
            found.map(|s| statistics_to_c(&s)).ok_or(SUDP_NOT_CONNECTED)
        })
    }
}

// ---- Events ----

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_next_event(
    endpoint: *mut sudp_endpoint,
    timeout_ms: i32,
    event: *mut sudp_event,
) -> sudp_status {
    let deadline = u64::try_from(timeout_ms).ok().map(|ms| Instant::now() + Duration::from_millis(ms));
    unsafe {
        ask(endpoint, event, |e| match e.next(deadline) {
            Answer::Event(event) => Ok(event_to_c(event)),
            Answer::Empty => Err(SUDP_EMPTY),
            Answer::Ended => Err(SUDP_ENDED),
            Answer::Broken => Err(SUDP_PANIC),
        })
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_event_fd(endpoint: *const sudp_endpoint) -> c_int {
    // SAFETY: from `sudp_start_udp` and not freed yet, or NULL.
    guard(-1, || unsafe { endpoint.as_ref() }.map_or(-1, sudp_endpoint::fd))
}

// ---- Connections ----

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_connect(endpoint: *mut sudp_endpoint, address: *const sudp_address) -> sudp_status {
    let Some(address) = (unsafe { read_address(address) }) else { return SUDP_INVALID };
    unsafe { tell(endpoint, |e| e.endpoint.connect(address)) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_cancel(endpoint: *mut sudp_endpoint, address: *const sudp_address) -> sudp_status {
    let Some(address) = (unsafe { read_address(address) }) else { return SUDP_INVALID };
    unsafe { tell(endpoint, |e| e.endpoint.cancel(address)) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_close(endpoint: *mut sudp_endpoint, connection: u64) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.close(ConnectionId(connection))) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_abort(endpoint: *mut sudp_endpoint, connection: u64) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.abort(ConnectionId(connection))) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_release(endpoint: *mut sudp_endpoint, connection: u64) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.release(ConnectionId(connection))) }
}

// ---- Streams ----

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_open(
    endpoint: *mut sudp_endpoint,
    connection: u64,
    stream: u16,
    qos: sudp_qos,
    config: *const sudp_stream_config,
) -> sudp_status {
    let (Some(qos), Some(config)) = (qos_from_c(qos), unsafe { read_stream_config(config) }) else {
        return SUDP_INVALID;
    };
    unsafe {
        on(endpoint, |e| {
            e.endpoint.open(ConnectionId(connection), stream, qos, &config).map_or_else(stream_error_to_c, |()| SUDP_OK)
        })
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_accept(
    endpoint: *mut sudp_endpoint,
    connection: u64,
    stream: u16,
    config: *const sudp_stream_config,
) -> sudp_status {
    let Some(config) = (unsafe { read_stream_config(config) }) else { return SUDP_INVALID };
    unsafe {
        on(endpoint, |e| {
            e.endpoint.accept(ConnectionId(connection), stream, &config).map_or_else(stream_error_to_c, |()| SUDP_OK)
        })
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_refuse(endpoint: *mut sudp_endpoint, connection: u64, stream: u16) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.refuse(ConnectionId(connection), stream, Reason::Refused)) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_send(
    endpoint: *mut sudp_endpoint,
    connection: u64,
    stream: u16,
    data: *const u8,
    size: usize,
) -> sudp_status {
    // No object of C is larger, and a slice must not be.
    if (data.is_null() && size > 0) || size > isize::MAX as usize {
        return SUDP_INVALID;
    }
    unsafe {
        on(endpoint, |e| {
            // SAFETY: `size` bytes that are valid for the call.
            let message = if size == 0 { Vec::new() } else { std::slice::from_raw_parts(data, size).to_vec() };
            match e.endpoint.send(ConnectionId(connection), stream, message) {
                Ok(()) => SUDP_OK,
                Err((error, _)) => send_error_to_c(error),
            }
        })
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_recv(
    endpoint: *mut sudp_endpoint,
    connection: u64,
    stream: u16,
    message: *mut sudp_message,
) -> sudp_status {
    unsafe {
        ask(endpoint, message, |e| {
            let bytes = e.endpoint.recv(ConnectionId(connection), stream).ok_or(SUDP_EMPTY)?;
            // `sudp_message_free` puts it together again.
            let mut bytes = ManuallyDrop::new(bytes);
            Ok(sudp_message { data: bytes.as_mut_ptr(), size: bytes.len(), capacity: bytes.capacity() })
        })
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_message_free(message: *mut sudp_message) {
    // SAFETY: valid for the call or NULL.
    let Some(message) = (unsafe { message.as_mut() }) else { return };
    let empty = sudp_message { data: std::ptr::null_mut(), size: 0, capacity: 0 };
    let sudp_message { data, capacity, .. } = std::mem::replace(message, empty);
    if !data.is_null() {
        // SAFETY: both come from a `Vec<u8>` in `sudp_recv`. Its length does not matter for bytes.
        guard((), || drop(unsafe { Vec::from_raw_parts(data, 0, capacity) }));
    }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_close_stream(endpoint: *mut sudp_endpoint, connection: u64, stream: u16) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.close_stream(ConnectionId(connection), stream)) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_reset_stream(endpoint: *mut sudp_endpoint, connection: u64, stream: u16) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.reset_stream(ConnectionId(connection), stream)) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_set_level(
    endpoint: *mut sudp_endpoint,
    connection: u64,
    stream: u16,
    level: sudp_level,
) -> sudp_status {
    let Some(level) = level_from_c(level) else { return SUDP_INVALID };
    unsafe { tell(endpoint, |e| e.endpoint.set_level(ConnectionId(connection), stream, level)) }
}

/// See the header.
#[no_mangle]
pub unsafe extern "C" fn sudp_set_rate(
    endpoint: *mut sudp_endpoint,
    connection: u64,
    stream: u16,
    rate: u64,
) -> sudp_status {
    unsafe { tell(endpoint, |e| e.endpoint.set_rate(ConnectionId(connection), stream, NonZeroU64::new(rate))) }
}
