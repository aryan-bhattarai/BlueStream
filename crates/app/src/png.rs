//! Minimal PNG encoder (RGBA8, uncompressed deflate) — enough to save panel
//! screenshots without pulling in an image library. Pure.

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(0xFFFF_FFFFu32, |crc, b| {
        (0..8).fold(crc ^ u32::from(*b), |c, _| {
            if c & 1 == 1 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            }
        })
    })
}

fn adler32(bytes: &[u8]) -> u32 {
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), x| {
        let a = (a + u32::from(*x)) % 65_521;
        (a, (b + a) % 65_521)
    });
    (b << 16) | a
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let body: Vec<u8> = kind.iter().chain(data).copied().collect();
    let len = (data.len() as u32).to_be_bytes();
    len.iter()
        .chain(&body)
        .chain(&crc32(&body).to_be_bytes())
        .copied()
        .collect()
}

/// Encode `rgba` (width*height*4 bytes, row by row) as a PNG file.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    // Each scanline is prefixed with filter type 0 (none).
    let row = width as usize * 4;
    let raw: Vec<u8> = rgba
        .chunks(row)
        .flat_map(|line| std::iter::once(0u8).chain(line.iter().copied()))
        .collect();
    // zlib stream of "stored" deflate blocks (max 65535 bytes each).
    let blocks = raw.chunks(65_535).collect::<Vec<_>>();
    let last = blocks.len().saturating_sub(1);
    let deflate: Vec<u8> = blocks
        .iter()
        .enumerate()
        .flat_map(|(i, b)| {
            let len = b.len() as u16;
            [u8::from(i == last)]
                .into_iter()
                .chain(len.to_le_bytes())
                .chain((!len).to_le_bytes())
                .chain(b.iter().copied())
        })
        .collect();
    let zlib: Vec<u8> = [0x78u8, 0x01]
        .into_iter()
        .chain(deflate)
        .chain(adler32(&raw).to_be_bytes())
        .collect();
    let ihdr: Vec<u8> = width
        .to_be_bytes()
        .into_iter()
        .chain(height.to_be_bytes())
        .chain([8, 6, 0, 0, 0])
        .collect();
    [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        chunk(b"IHDR", &ihdr),
        chunk(b"IDAT", &zlib),
        chunk(b"IEND", &[]),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn png_structure() {
        let px = vec![255u8; 3 * 2 * 4];
        let png = encode_rgba(3, 2, &px);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.ends_with(&[0xAE, 0x42, 0x60, 0x82]));
        assert_eq!(&png[12..16], b"IHDR");
    }
}
