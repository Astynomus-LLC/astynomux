use astynomux_relay_protocol::{MAX_WIRE_FRAME, read_wire_frame};
use std::io::{self, ErrorKind, Read};

struct Fragmented<'a>(&'a [u8]);
impl Read for Fragmented<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(3);
        self.0.read(&mut buf[..n])
    }
}

#[test]
fn fragmented_and_concatenated_frames_are_forwarded_verbatim() {
    let mut largest = vec![23, 3, 3, 0x41, 0];
    largest.resize(MAX_WIRE_FRAME, 0x98);
    let ccs = [20, 3, 3, 0, 1, 1];
    let stream = [ccs.as_slice(), largest.as_slice()].concat();
    let mut input = Fragmented(&stream);
    let mut frame = Vec::new();
    for expected in [ccs.as_slice(), &largest] {
        assert!(read_wire_frame(&mut input, &mut frame).unwrap());
        assert_eq!(frame, expected);
    }
    assert!(!read_wire_frame(&mut input, &mut frame).unwrap());
}

#[test]
fn invalid_or_truncated_frame_never_returns_success() {
    let mut buf = Vec::new();
    for (mut input, kind) in [
        (&[23, 3][..], ErrorKind::UnexpectedEof),
        (&[23, 3, 3, 0, 2, 0], ErrorKind::UnexpectedEof),
        (&[23, 3, 3, 0x41, 1], ErrorKind::InvalidData),
        (&[22, 3, 1, 0x40, 1], ErrorKind::InvalidData),
        (&[23, 3, 3, 0, 0], ErrorKind::InvalidData),
        (&[23, 3, 4, 0, 1], ErrorKind::InvalidData),
        (&[99, 3, 3, 0, 1], ErrorKind::InvalidData),
    ] {
        assert_eq!(
            read_wire_frame(&mut input, &mut buf).unwrap_err().kind(),
            kind
        );
    }
}
