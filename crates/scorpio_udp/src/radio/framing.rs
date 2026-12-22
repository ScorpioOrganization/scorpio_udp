//! Datagrams on a link that carries a stream of bytes, like a radio modem on a serial port. Such a link has no packet
//! boundaries, and it can lose or damage any of the bytes.
//!
//! A frame is `COBS(datagram + CRC-32) + 0x00`, the format of `serial_framing` in scorpio_utils. COBS (Consistent
//! Overhead Byte Stuffing) replaces every zero, so the one at the end is the only one and a receiver finds the next
//! frame after any damage. The CRC is the one of Ethernet and zip, most significant byte first.

const CRC_SIZE: usize = 4;
/// The most bytes of content in one block of COBS.
const BLOCK_SIZE: usize = 254;
/// The length byte of a block that is full. The only one that does not stand for a zero at its end.
const FULL_BLOCK: u8 = 0xff;

/// The most bytes a frame with a datagram of `size` bytes takes: 6 more than the datagram up to 250 bytes, and one
/// more for every 254 bytes after that.
pub const fn max_frame_size(size: usize) -> usize {
    let content = size + CRC_SIZE;
    content + content.div_ceil(BLOCK_SIZE) + 1
}

/// The largest datagram whose frame has at most `frame_size` bytes, 0 when there is none.
pub const fn max_datagram_in(frame_size: usize) -> usize {
    // No link has larger frames, and the sum in `max_frame_size` must not overflow
    let frame_size = if frame_size > 1 << 17 { 1 << 17 } else { frame_size };
    let mut size = frame_size.saturating_sub(CRC_SIZE + 2);
    while size > 0 && max_frame_size(size) > frame_size {
        size -= 1;
    }
    size
}

/// The frame of a datagram, with its end.
pub fn encode_frame(datagram: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(max_frame_size(datagram.len()));
    // Every block starts with its length (this byte included) and stands for its bytes and a zero, unless it is full
    let mut block_start = 0;
    frame.push(1);
    for &byte in datagram.iter().chain(crc32fast::hash(datagram).to_be_bytes().iter()) {
        // Closed only when more follows, so a full block at the very end costs nothing
        if frame[block_start] == FULL_BLOCK {
            block_start = frame.len();
            frame.push(1);
        }
        if byte == 0 {
            block_start = frame.len();
            frame.push(1);
        } else {
            frame.push(byte);
            frame[block_start] += 1;
        }
    }
    frame.push(0);
    frame
}

/// Finds the datagrams in a stream of bytes. What is damaged is dropped. It never gives a datagram that nobody sent,
/// apart from the 1 in 4 billion that a CRC-32 misses.
#[derive(Debug)]
pub struct FrameDecoder {
    max_datagram_size: usize,
    // Of the current frame, without its end. Never longer than the largest frame.
    frame: Vec<u8>,
    content: Vec<u8>,
    // The current frame is too long, skip the rest of it
    skipping: bool,
    corrupted: u64,
}

impl FrameDecoder {
    /// Larger datagrams than `max_datagram_size` count as damaged.
    pub fn new(max_datagram_size: usize) -> Self {
        let longest = max_frame_size(max_datagram_size);
        let (frame, content) = (Vec::with_capacity(longest), Vec::with_capacity(longest));
        Self { max_datagram_size, frame, content, skipping: false, corrupted: 0 }
    }

    /// Takes the next byte of the stream. Returns the datagram that ends with it, if there is one.
    pub fn push(&mut self, byte: u8) -> Option<&[u8]> {
        if byte != 0 {
            if !self.skipping {
                if self.frame.len() + 1 >= max_frame_size(self.max_datagram_size) {
                    self.skipping = true;
                    self.corrupted += 1;
                    self.frame.clear();
                } else {
                    self.frame.push(byte);
                }
            }
            return None;
        }
        if std::mem::take(&mut self.skipping) || self.frame.is_empty() {
            return None;
        }
        let size = self.decode();
        self.frame.clear();
        match size {
            Some(size) if size <= self.max_datagram_size => Some(&self.content[..size]),
            _ => {
                self.corrupted += 1;
                None
            }
        }
    }

    /// Puts the content of the frame into `content` and returns the size of its datagram, nothing when it is damaged.
    fn decode(&mut self) -> Option<usize> {
        self.content.clear();
        let mut position = 0;
        while position < self.frame.len() {
            let length = self.frame[position];
            let end = position + usize::from(length);
            self.content.extend_from_slice(self.frame.get(position + 1..end)?);
            position = end;
            if length != FULL_BLOCK && position != self.frame.len() {
                self.content.push(0);
            }
        }
        let size = self.content.len().checked_sub(CRC_SIZE).filter(|&size| size > 0)?;
        let (datagram, crc) = self.content.split_at(size);
        (crc32fast::hash(datagram).to_be_bytes() == crc).then_some(size)
    }

    /// Frames dropped so far, also what is not a frame at all.
    pub fn corrupted(&self) -> u64 {
        self.corrupted
    }
}
