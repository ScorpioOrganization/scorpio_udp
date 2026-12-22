//! What the radio brings: any bytes do no harm, and a frame after them arrives.
#![no_main]

use scorpio_udp::radio::framing::{encode_frame, max_frame_size, FrameDecoder};

libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    let mut decoder = FrameDecoder::new(300);
    for &byte in bytes {
        if let Some(datagram) = decoder.push(byte) {
            assert!(!datagram.is_empty() && datagram.len() <= 300);
        }
    }
    // The end of whatever was left.
    decoder.push(0);
    let datagram = &bytes[..bytes.len().min(300)];
    if datagram.is_empty() {
        return;
    }
    let frame = encode_frame(datagram);
    assert!(frame.len() <= max_frame_size(datagram.len()));
    let (end, rest) = frame.split_last().unwrap();
    for &byte in rest {
        assert!(byte != 0 && decoder.push(byte).is_none());
    }
    assert_eq!(decoder.push(*end), Some(datagram));
});
