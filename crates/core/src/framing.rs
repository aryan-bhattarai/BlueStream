//! Length-prefixed framing: `u32 big-endian length` followed by `length` bytes.
//!
//! Transports deliver arbitrary chunks; `feed` turns a stream of chunks into
//! whole frames. The decoder is a value threaded through calls; nothing is
//! shared or mutated behind the caller's back.

use thiserror::Error;

pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const HEADER: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FramingError {
    #[error("frame of {0} bytes exceeds the {MAX_FRAME_BYTES} byte limit")]
    TooLarge(usize),
}

pub fn encode(payload: &[u8]) -> Result<Vec<u8>, FramingError> {
    match payload.len() {
        n if n > MAX_FRAME_BYTES => Err(FramingError::TooLarge(n)),
        n => Ok((n as u32)
            .to_be_bytes()
            .iter()
            .chain(payload)
            .copied()
            .collect()),
    }
}

/// Splits as many complete frames as possible off the front of `buf`.
/// Returns the frames and how many bytes were consumed.
pub fn split_frames(buf: &[u8]) -> Result<(Vec<Vec<u8>>, usize), FramingError> {
    // Local accumulation only; the function as a whole is pure.
    let mut frames = Vec::new();
    let mut offset = 0;
    while let Some(header) = buf.get(offset..offset + HEADER) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(FramingError::TooLarge(len));
        }
        let Some(body) = buf.get(offset + HEADER..offset + HEADER + len) else {
            break;
        };
        frames.push(body.to_vec());
        offset += HEADER + len;
    }
    Ok((frames, offset))
}

/// Incremental decoder state: bytes received but not yet forming a full frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

/// Feed a chunk; get back the new decoder and any complete frames.
pub fn feed(decoder: Decoder, chunk: &[u8]) -> Result<(Decoder, Vec<Vec<u8>>), FramingError> {
    let buf: Vec<u8> = decoder
        .pending
        .into_iter()
        .chain(chunk.iter().copied())
        .collect();
    let (frames, consumed) = split_frames(&buf)?;
    Ok((
        Decoder {
            pending: buf[consumed..].to_vec(),
        },
        frames,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn rejects_oversized_header() {
        let header = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
        assert!(feed(Decoder::default(), &header).is_err());
    }

    #[test]
    fn empty_frame_is_valid() {
        let (d, frames) = feed(Decoder::default(), &encode(b"").unwrap()).unwrap();
        assert_eq!(frames, vec![Vec::<u8>::new()]);
        assert_eq!(d.pending_len(), 0);
    }

    proptest! {
        /// Any sequence of payloads, encoded and then delivered in arbitrary
        /// chunk sizes, decodes to exactly the original payloads.
        #[test]
        fn roundtrip_any_chunking(
            payloads in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..300), 0..12),
            cuts in prop::collection::vec(1usize..64, 1..40),
        ) {
            let stream: Vec<u8> = payloads.iter().flat_map(|p| encode(p).unwrap()).collect();
            let chunks = cuts.iter().cycle().scan(0usize, |pos, &n| {
                (*pos < stream.len()).then(|| {
                    let end = (*pos + n).min(stream.len());
                    let c = stream[*pos..end].to_vec();
                    *pos = end;
                    c
                })
            });
            let (dec, out) = chunks.fold((Decoder::default(), Vec::new()), |(d, mut acc), c| {
                let (d, mut frames) = feed(d, &c).unwrap();
                acc.append(&mut frames);
                (d, acc)
            });
            prop_assert_eq!(out, payloads);
            prop_assert_eq!(dec.pending_len(), 0);
        }
    }
}
