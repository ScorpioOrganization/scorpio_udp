//! Every datagram is refused or means the same after it was written again.
#![no_main]

use scorpio_udp_core::wire::{DataWriter, Packet};

libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    match Packet::decode(bytes) {
        Err(_) => {}
        Ok(Packet::Control(control)) => {
            let mut again = Vec::new();
            control.encode(&mut again).unwrap();
            assert_eq!(Packet::decode(&again), Ok(Packet::Control(control)));
        }
        Ok(Packet::Data { dst_tag, pn, body }) => {
            let Ok(mut frames) = body.check() else { return };
            let mut writer = DataWriter::new(Vec::new(), 65_000, dst_tag, pn).unwrap();
            let mut count = 0;
            while let Some(frame) = frames.next_frame() {
                writer.push(&frame).unwrap();
                count += 1;
            }
            assert!(count > 0);
            let again = writer.finish().unwrap();
            let Ok(Packet::Data { body: other, .. }) = Packet::decode(&again) else { panic!() };
            let (mut a, mut b) = (body.check().unwrap(), other.check().unwrap());
            for _ in 0..=count {
                assert_eq!(a.next_frame(), b.next_frame());
            }
        }
    }
});
