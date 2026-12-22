//! An endpoint against peers that send anything, see `crates/scorpio_udp_core/tests/hostile`.
#![no_main]

#[path = "../../crates/scorpio_udp_core/tests/hostile/mod.rs"]
mod game;

libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    game::play(bytes);
});
