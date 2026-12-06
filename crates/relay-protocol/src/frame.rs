//! The public wire frame is one TLS record, including its original header.
//! Framing is not authentication. Only the endpoints process record contents.

use std::io::{self, Read};

/// RFC 8446 §5.2: five header bytes and the largest permitted TLSCiphertext.
pub const MAX_WIRE_FRAME: usize = 5 + (1 << 14) + 256;

/// Read one complete wire frame into a reusable buffer for verbatim forwarding.
/// `false` means EOF between frames, not proof of authenticated shutdown.
/// Any error is terminal for this stream; do not forward a partial buffer.
pub fn read_wire_frame(input: &mut impl Read, frame: &mut Vec<u8>) -> io::Result<bool> {
    frame.clear();
    let mut header = [0; 5];
    loop {
        match input.read(&mut header[..1]) {
            Ok(0) => return Ok(false),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    input.read_exact(&mut header[1..])?;
    let length = u16::from_be_bytes([header[3], header[4]]) as usize;
    // Legacy record versions are not the authenticated application version.
    let valid = match header[..3] {
        [22, 3, 1 | 3] => (1..=1 << 14).contains(&length), // plaintext handshake
        [20, 3, 3] => length == 1,                         // compatibility CCS
        [21, 3, 3] => length == 2,                         // plaintext alert
        [23, 3, 3] => (1..=MAX_WIRE_FRAME - 5).contains(&length),
        _ => false,
    };
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid TLS frame header",
        ));
    }
    frame.extend_from_slice(&header);
    frame.resize(5 + length, 0);
    input.read_exact(&mut frame[5..])?;
    Ok(true)
}
