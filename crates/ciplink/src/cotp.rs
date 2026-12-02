//! The TPKT (RFC 1006) and COTP class 0 (ISO 8073) pieces both Siemens drivers share: the TPDU size a connection
//! confirm names, and DT framing. Each driver keeps its own connection request (its TSAPs differ) and its own
//! error type.

/// TPKT header (4) plus the DT TPDU header (length indicator, code, EOT / number).
pub const DT_OVERHEAD: usize = 7;

/// The TPDU size a CC (whole TPKT frame) confirms with parameter C0 (2^n bytes), at most `asked`; `asked` when it
/// names none.
pub fn confirmed_tpdu(frame: &[u8], asked: usize) -> usize {
    let li = usize::from(frame.get(4).copied().unwrap_or(0));
    let params = frame.get(11..(5 + li).min(frame.len())).unwrap_or_default();
    let mut i = 0;
    while let (Some(&code), Some(&len)) = (params.get(i), params.get(i + 1)) {
        if code == 0xC0
            && len == 1
            && let Some(&n) = params.get(i + 2)
        {
            // ISO 8073 sizes are 2^7 .. 2^13; never above what was asked
            return (1usize << n.clamp(7, 13)).min(asked);
        }
        i += 2 + usize::from(len);
    }
    asked
}

/// DT frames carrying `data`: at most `payload` bytes each, EOT on the last only; one empty DT for no data.
pub fn dt_frames(data: &[u8], payload: usize) -> Vec<u8> {
    let payload = payload.max(1);
    let parts = data.len().div_ceil(payload).max(1);
    let mut out = Vec::with_capacity(data.len() + DT_OVERHEAD * parts);
    let mut chunks = data.chunks(payload).peekable();
    if chunks.peek().is_none() {
        out.extend_from_slice(&[0x03, 0x00, 0x00, 0x07, 0x02, 0xF0, 0x80]);
    }
    while let Some(chunk) = chunks.next() {
        let len = (chunk.len() + DT_OVERHEAD) as u16;
        out.extend_from_slice(&[0x03, 0x00]);
        out.extend_from_slice(&len.to_be_bytes());
        let eot = if chunks.peek().is_none() { 0x80 } else { 0x00 };
        out.extend_from_slice(&[0x02, 0xF0, eot]);
        out.extend_from_slice(chunk);
    }
    out
}
