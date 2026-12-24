//! The low-resolution screen of an ST, as a PNG that keeps each pixel's colour number.

use std::io::Write;

use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};

const WIDTH: usize = 320;
const HEIGHT: usize = 200;
/// A line in video memory, and in the PNG: four bits a pixel in both.
const LINE: usize = WIDTH / 2;
/// The bytes of a whole screen.
pub const FRAME: usize = LINE * HEIGHT;

/// The PNG of a screen, from its video memory and the sixteen words of its palette.
pub fn png(frame: &[u8], palette: &[u8]) -> Vec<u8> {
    let mut lines = Vec::with_capacity(FRAME + HEIGHT);
    for line in frame.chunks(LINE) {
        lines.push(0); // No filter.
        // Sixteen pixels are four words, one for each bit of their colour numbers, the lowest
        // first. The leftmost pixel is the highest bit.
        for group in line.chunks(8) {
            let plane = |n: usize| u16::from_be_bytes([group[2 * n], group[2 * n + 1]]);
            let pixel = |x: usize| (0..4).fold(0, |c, n| c | (plane(n) >> (15 - x) & 1) << n) as u8;
            lines.extend((0..8).map(|pair| pixel(2 * pair) << 4 | pixel(2 * pair + 1)));
        }
    }
    let mut packed = ZlibEncoder::new(Vec::new(), Compression::default());
    packed.write_all(&lines).expect("a Vec takes all");
    let packed = packed.finish().expect("a Vec takes all");

    // Red, green and blue have eight levels each: three bits, in a nibble each.
    let colours = palette
        .chunks(2)
        .flat_map(|word| [word[0], word[1] >> 4, word[1]]);
    let colours: Vec<u8> = colours
        .map(|c| (u32::from(c & 7) * 255 / 7) as u8)
        .collect();

    let mut header = Vec::new();
    header.extend((WIDTH as u32).to_be_bytes());
    header.extend((HEIGHT as u32).to_be_bytes());
    header.extend([4, 3, 0, 0, 0]); // Four bits a pixel, which are a number in the palette.
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let chunks: [(&[u8], &[u8]); 4] = [
        (b"IHDR", &header),
        (b"PLTE", &colours),
        (b"IDAT", &packed),
        (b"IEND", b""),
    ];
    for (name, held) in chunks {
        let mut sum = Crc::new();
        sum.update(name);
        sum.update(held);
        png.extend((held.len() as u32).to_be_bytes());
        png.extend([name, held].concat());
        png.extend(sum.sum().to_be_bytes());
    }
    png
}
