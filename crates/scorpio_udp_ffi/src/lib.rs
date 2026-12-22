//! C and C++ interface of ScorpioUdp. The header is `include/scorpio_udp_ffi/scorpio_udp_ffi.h`.
//!
//! So far it only reports its version, to prove that C++ packages can build and link it.

use std::ffi::{c_char, CStr};

// Not called yet. Depending on it already makes every ROS build compile the core and `vstd` from `vendor/`.
use scorpio_udp_core as _;

const VERSION: &CStr = match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
    Ok(version) => version,
    Err(_) => panic!("the version contains a NUL byte"),
};

/// The version of the library as a static, NUL terminated string. The caller must not free it.
#[no_mangle]
pub extern "C" fn scorpio_udp_ffi_version() -> *const c_char {
    VERSION.as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_the_one_of_the_crate() {
        assert_eq!(scorpio_udp_ffi_version(), VERSION.as_ptr());
        assert_eq!(VERSION.to_str(), Ok(env!("CARGO_PKG_VERSION")));
    }
}
