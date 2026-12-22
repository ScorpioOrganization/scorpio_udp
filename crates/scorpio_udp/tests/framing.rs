//! The frames on the radio link, also against bytes made by the C++ code of scorpio_utils.

use proptest::prelude::*;
use scorpio_udp::radio::framing::{encode_frame, max_datagram_in, max_frame_size, FrameDecoder};

fn hex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}

fn decode(decoder: &mut FrameDecoder, bytes: &[u8]) -> Vec<Vec<u8>> {
    bytes.iter().filter_map(|&byte| decoder.push(byte).map(<[u8]>::to_vec)).collect()
}

#[test]
fn makes_the_bytes_of_the_cpp_code() {
    for (datagram, frame) in [
        ("42", "06424ad0cf3100"),
        ("000000", "01010105ff41d91200"),
        ("01020003", "030102060303753dad00"),
        ("ffffffffff", "0affffffffffd2fd107200"),
    ] {
        assert_eq!(encode_frame(&hex(datagram)), hex(frame), "{datagram}");
        assert_eq!(decode(&mut FrameDecoder::new(100), &hex(frame)), [hex(datagram)]);
    }
}

#[test]
fn a_full_packet_of_the_radio_fills_one_air_frame() {
    assert_eq!(max_frame_size(114), 120);
    assert_eq!(max_datagram_in(120), 114);
    assert_eq!(max_datagram_in(7), 1);
    assert_eq!(max_datagram_in(6), 0);
    assert_eq!(encode_frame(&[1; 114]).len(), 120);
    // A block of COBS holds 254 bytes
    assert_eq!(max_frame_size(250), 256);
    assert_eq!(max_frame_size(251), 258);
    assert_eq!(encode_frame(&[1; 250]).len(), 256);
}

#[test]
fn a_damaged_frame_is_dropped_and_the_next_one_is_found() {
    let mut decoder = FrameDecoder::new(100);
    let good = encode_frame(b"datagram");
    for position in 0..good.len() - 1 {
        let mut bad = good.clone();
        bad[position] ^= 0x10;
        let mut stream = bad;
        stream.extend_from_slice(&good);
        assert_eq!(decode(&mut decoder, &stream), [b"datagram".to_vec()], "byte {position}");
    }
    assert!(decoder.corrupted() >= good.len() as u64 - 1);
}

#[test]
fn what_is_too_long_is_skipped_up_to_its_end() {
    let mut decoder = FrameDecoder::new(8);
    let mut stream = vec![7; 1000];
    stream.push(0);
    stream.extend(encode_frame(&[1; 9]));
    stream.extend(encode_frame(&[2; 8]));
    assert_eq!(decode(&mut decoder, &stream), [vec![2; 8]]);
    assert_eq!(decoder.corrupted(), 2);
}

#[test]
fn zeros_alone_and_empty_datagrams_give_nothing() {
    let mut decoder = FrameDecoder::new(8);
    assert_eq!(decode(&mut decoder, &[0, 0, 0]), Vec::<Vec<u8>>::new());
    assert_eq!(decoder.corrupted(), 0);
    assert_eq!(decode(&mut decoder, &encode_frame(&[])), Vec::<Vec<u8>>::new());
    assert_eq!(decoder.corrupted(), 1);
}

proptest! {
    #[test]
    fn every_datagram_survives(datagrams in prop::collection::vec(prop::collection::vec(any::<u8>(), 1..700), 1..5)) {
        let mut stream = Vec::new();
        for datagram in &datagrams {
            let frame = encode_frame(datagram);
            prop_assert!(frame.len() <= max_frame_size(datagram.len()));
            prop_assert_eq!(frame.iter().position(|&byte| byte == 0), Some(frame.len() - 1));
            stream.extend(frame);
        }
        prop_assert_eq!(decode(&mut FrameDecoder::new(700), &stream), datagrams);
    }

    #[test]
    fn any_bytes_are_safe(bytes in prop::collection::vec(any::<u8>(), 0..2000), size in 0usize..600) {
        for datagram in decode(&mut FrameDecoder::new(size), &bytes) {
            prop_assert!(!datagram.is_empty() && datagram.len() <= size);
        }
    }

    #[test]
    fn a_long_run_without_zeros_survives(length in 240usize..800) {
        let datagram = vec![1; length];
        prop_assert_eq!(decode(&mut FrameDecoder::new(800), &encode_frame(&datagram)), [datagram]);
    }
}

/// Zeros make a frame shorter than the longest one of its size, so the size of the frame does not tell.
#[test]
fn a_datagram_that_is_too_large_is_dropped_also_when_its_frame_is_not() {
    let largest = max_datagram_in(max_frame_size(300));
    let frame = encode_frame(&vec![0; largest + 1]);
    assert!(frame.len() <= max_frame_size(largest));
    let mut decoder = FrameDecoder::new(largest);
    assert_eq!(decode(&mut decoder, &frame), Vec::<Vec<u8>>::new());
    assert_eq!(decoder.corrupted(), 1);
    assert_eq!(decode(&mut decoder, &encode_frame(&vec![0; largest])), [vec![0; largest]]);
}
