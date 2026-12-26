//! Turns what Windows programs put on the clipboard into the formats Hoardling
//! stores. The clipboard code and the Ditto import share it, so that a clip that
//! is imported and later copied again is recognised as the same one.

use std::fmt::Write as _;
use std::io::{self, Write};

pub const MAX_PIXELS: u64 = 32 << 20;
/// The largest bitmap that is worth loading: that many pixels with 32 bits each, and
/// room for what comes before them.
pub const MAX_DIB_BYTES: usize = MAX_PIXELS as usize * 4 + (64 << 10);
pub use crate::is_png;

pub fn trim_nul(data: &[u8]) -> &[u8] {
    let end = data.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    &data[..end]
}

/// The PNG up to its last chunk. A program can hand it over in more memory than it
/// needs, and the rest holds anything.
pub fn trim_png(data: &[u8]) -> &[u8] {
    let mut at = 8;
    while let Some(chunk) = data.get(at..).and_then(|rest| rest.first_chunk::<8>()) {
        let [length @ .., _, _, _, _] = chunk;
        // The length leaves out itself, the name and the checksum, four bytes each.
        at += u32::from_be_bytes(*length) as usize + 12;
        if chunk.ends_with(b"IEND") {
            return data.get(..at).unwrap_or(data);
        }
    }
    data
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*d.get(at..)?.first_chunk()?))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*d.get(at..)?.first_chunk()?))
}

fn i32_at(d: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(*d.get(at..)?.first_chunk()?))
}

pub fn utf16_text(data: &[u8]) -> String {
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn header_number(data: &[u8], key: &str) -> Option<usize> {
    let head = &data[..data.len().min(1024)];
    let at = head.windows(key.len()).position(|w| w == key.as_bytes())? + key.len();
    let digits: Vec<u8> = head[at..]
        .iter()
        .copied()
        .skip_while(|b| *b == b' ')
        .take_while(u8::is_ascii_digit)
        .collect();
    std::str::from_utf8(&digits).ok()?.parse().ok()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn html_fragment(data: &[u8]) -> Option<Vec<u8>> {
    let data = trim_nul(data);
    let by_offsets = header_number(data, "StartFragment:")
        .zip(header_number(data, "EndFragment:"))
        .filter(|(s, e)| s <= e && *e <= data.len())
        .map(|(s, e)| &data[s..e]);
    let fragment = by_offsets.or_else(|| {
        const START: &[u8] = b"<!--StartFragment-->";
        let from = find(data, START)? + START.len();
        let len = find(&data[from..], b"<!--EndFragment-->")?;
        Some(&data[from..from + len])
    })?;
    Some(String::from_utf8_lossy(fragment).into_owned().into_bytes())
}

pub fn hdrop_to_uris(data: &[u8], ansi: &dyn Fn(&[u8]) -> String) -> Option<String> {
    let list_at = u32_at(data, 0)? as usize;
    let wide = u32_at(data, 16)? != 0;
    if list_at < 20 || list_at > data.len() {
        return None;
    }
    let list = &data[list_at..];
    let mut paths = Vec::new();
    if wide {
        let units: Vec<u16> = list
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        for path in units.split(|&u| u == 0).take_while(|p| !p.is_empty()) {
            paths.push(String::from_utf16_lossy(path));
        }
    } else {
        for path in list.split(|&b| b == 0).take_while(|p| !p.is_empty()) {
            paths.push(ansi(path));
        }
    }
    if paths.is_empty() {
        return None;
    }
    let uris: Vec<String> = paths.iter().map(|p| path_to_uri(p)).collect();
    Some(uris.join("\r\n"))
}

fn percent_encode(text: &str, out: &mut String) {
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
}

fn path_to_uri(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let mut uri = String::from("file:");
    if let Some(unc) = slashed.strip_prefix("//") {
        uri.push_str("//");
        percent_encode(unc, &mut uri);
        return uri;
    }
    uri.push_str("///");
    let bytes = slashed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        uri.push_str(&slashed[..2]);
        percent_encode(&slashed[2..], &mut uri);
    } else {
        percent_encode(&slashed, &mut uri);
    }
    uri
}

struct Masks {
    red: u32,
    green: u32,
    blue: u32,
    alpha: u32,
}

fn scale(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    // The usual case, for which a division for every pixel of a screen takes long.
    if mask >> shift == 0xFF {
        return ((value & mask) >> shift) as u8;
    }
    let max = (1u64 << (mask >> shift).count_ones()) - 1;
    let part = u64::from((value & mask) >> shift);
    ((part * 255 + max / 2) / max).min(255) as u8
}

/// Why there is no PNG of a bitmap.
#[derive(Debug, PartialEq, Eq)]
pub enum NoPng {
    Broken,
    /// With its unpacked size if it has more than `MAX_PIXELS`. Otherwise the PNG is over
    /// the limit.
    TooLarge(Option<u64>),
}

/// Goes row by row and stops at `limit`, so beside the PNG it needs room for about four
/// unpacked rows.
// shortcut: pure noise comes out a third larger than its pixels, since the encoder cannot
// start over without packing. Look at that once somebody misses such a picture.
pub fn dib_to_png(d: &[u8], limit: usize) -> Result<Vec<u8>, NoPng> {
    if let Some(bytes) = oversized_dib(d) {
        return Err(NoPng::TooLarge(Some(bytes)));
    }
    let dib = read_dib(d).ok_or(NoPng::Broken)?;
    let mut out = Limited {
        data: Vec::new(),
        limit,
        is_over: false,
    };
    // Memory takes everything up to the limit, so nothing else can go wrong. The encoder
    // drops some errors, so its answer is not enough.
    match encode_png(&dib, &mut out) {
        Ok(()) if !out.is_over => Ok(out.data),
        _ => Err(NoPng::TooLarge(None)),
    }
}

/// A bitmap whose header was checked against its size.
struct Dib<'a> {
    width: usize,
    height: usize,
    top_down: bool,
    bpp: usize,
    masks: Masks,
    palette: &'a [[u8; 4]],
    /// The rows as they are stored, each filled up to four bytes.
    pixels: &'a [u8],
    stride: usize,
}

fn read_dib(d: &[u8]) -> Option<Dib<'_>> {
    let header = u32_at(d, 0)? as usize;
    if !matches!(header, 40 | 52 | 56 | 108 | 124) {
        return None;
    }
    let width = i32_at(d, 4)?;
    let height = i32_at(d, 8)?;
    let bpp = u32::from(u16_at(d, 14)?);
    let compression = u32_at(d, 16)?;
    let colors_used = u64::from(u32_at(d, 32)?);
    if width <= 0 || height == 0 || height == i32::MIN || !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }
    let top_down = height < 0;
    let (w, h) = (width as u32 as u64, u64::from(height.unsigned_abs()));
    if w * h > MAX_PIXELS {
        return None;
    }

    let masks = match compression {
        0 => match bpp {
            16 => Masks {
                red: 0x7C00,
                green: 0x03E0,
                blue: 0x001F,
                alpha: 0,
            },
            32 => Masks {
                red: 0xFF0000,
                green: 0xFF00,
                blue: 0xFF,
                alpha: 0,
            },
            _ => Masks {
                red: 0,
                green: 0,
                blue: 0,
                alpha: 0,
            },
        },
        3 if bpp == 16 || bpp == 32 => {
            let alpha = if header >= 56 { u32_at(d, 52)? } else { 0 };
            let masks = Masks {
                red: u32_at(d, 40)?,
                green: u32_at(d, 44)?,
                blue: u32_at(d, 48)?,
                alpha,
            };
            if masks.red == 0 || masks.green == 0 || masks.blue == 0 {
                return None;
            }
            masks
        }
        _ => return None,
    };

    let mask_bytes = if header == 40 && compression == 3 {
        12
    } else {
        0
    };
    let entries = match colors_used {
        0 if bpp <= 8 => 1u64 << bpp,
        n => n,
    };
    let palette_at = (header + mask_bytes) as u64;
    let pixels_at = palette_at + entries * 4;
    let stride = (w * u64::from(bpp)).div_ceil(32) * 4;
    if pixels_at + stride * h > d.len() as u64 {
        return None;
    }
    let palette = &d[palette_at as usize..pixels_at as usize];
    Some(Dib {
        width: w as usize,
        height: h as usize,
        top_down,
        bpp: bpp as usize,
        masks,
        palette: palette.as_chunks().0,
        pixels: &d[pixels_at as usize..],
        stride: stride as usize,
    })
}

impl Dib<'_> {
    /// From top to bottom.
    fn rows(&self) -> impl Iterator<Item = &[u8]> {
        (0..self.height).map(|y| {
            let at = if self.top_down {
                y
            } else {
                self.height - 1 - y
            };
            &self.pixels[at * self.stride..][..self.stride]
        })
    }

    fn rgba(&self, row: &[u8], x: usize) -> [u8; 4] {
        let bpp = self.bpp;
        let value = match bpp {
            1 | 4 | 8 => {
                let bit = x * bpp;
                let shift = 8 - bpp - bit % 8;
                let index = usize::from(row[bit / 8] >> shift) & ((1 << bpp) - 1);
                let c = self.palette.get(index).copied().unwrap_or_default();
                return [c[2], c[1], c[0], 255];
            }
            24 => return [row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255],
            16 => u32::from(u16::from_le_bytes([row[x * 2], row[x * 2 + 1]])),
            _ => u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]),
        };
        let masks = &self.masks;
        [
            scale(value, masks.red),
            scale(value, masks.green),
            scale(value, masks.blue),
            if masks.alpha == 0 {
                255
            } else {
                scale(value, masks.alpha)
            },
        ]
    }

    /// Many programs leave the alpha byte of a 32-bit bitmap at zero, so that is none.
    fn has_alpha(&self) -> bool {
        let any = |is: fn(u8) -> bool| {
            let mut rows = self.rows();
            rows.any(|row| (0..self.width).any(|x| is(self.rgba(row, x)[3])))
        };
        self.masks.alpha != 0 && any(|alpha| alpha != 0) && any(|alpha| alpha != 255)
    }
}

/// The unpacked size of a bitmap that is refused only for having too many pixels.
fn oversized_dib(d: &[u8]) -> Option<u64> {
    let [width, height] = [i32_at(d, 4)?, i32_at(d, 8)?].map(i32::unsigned_abs);
    let pixels = u64::from(width) * u64::from(height);
    let bytes = pixels.saturating_mul(u16_at(d, 14)?.into()) / 8;
    // A broken header can claim any size.
    (pixels > MAX_PIXELS && bytes <= d.len() as u64).then(|| pixels.saturating_mul(4))
}

/// Takes nothing that would make it longer than the limit.
struct Limited {
    data: Vec<u8>,
    limit: usize,
    is_over: bool,
}

impl Write for Limited {
    fn write(&mut self, more: &[u8]) -> io::Result<usize> {
        if more.len() > self.limit - self.data.len() {
            self.is_over = true;
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.data.extend_from_slice(more);
        Ok(more.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_png(dib: &Dib<'_>, out: impl Write) -> Result<(), png::EncodingError> {
    let (color, channels) = if dib.has_alpha() {
        (png::ColorType::Rgba, 4)
    } else {
        (png::ColorType::Rgb, 3)
    };
    let mut encoder = png::Encoder::new(out, dib.width as u32, dib.height as u32);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    let mut rows = writer.stream_writer_with_size(64 << 10)?;
    let mut line = vec![0; dib.width * channels];
    for row in dib.rows() {
        for (x, pixel) in line.chunks_exact_mut(channels).enumerate() {
            pixel.copy_from_slice(&dib.rgba(row, x)[..channels]);
        }
        rows.write_all(&line)?;
    }
    rows.finish()?;
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With 32 bits and without masks, from the lower row up.
    fn dib(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut dib = vec![0; 40];
        for (at, value) in [(0, 40), (4, width), (8, height), (12, 1 | 32 << 16)] {
            dib[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        dib.extend(pixels);
        dib
    }

    #[test]
    fn a_png_ends_with_its_last_chunk() {
        let png = dib_to_png(&dib(2, 1, &[1, 2, 3, 0, 4, 5, 6, 0]), 1000).unwrap();
        assert_eq!(trim_png(&png), png);
        let mut roomy = png.clone();
        roomy.extend(b"\0\0\0\0IEND and what was there before");
        assert_eq!(trim_png(&roomy), png);
        // One that is cut off stays as it is, and so does one that lies about a length.
        for end in [0, 7, 8, 15, 20, png.len() - 1] {
            assert_eq!(trim_png(&png[..end]), &png[..end]);
        }
        roomy[8..12].fill(0xFF);
        assert_eq!(trim_png(&roomy), roomy);
    }

    fn pixels(png: &[u8]) -> Vec<u8> {
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();
        pixels
    }

    #[test]
    fn bitmaps_with_few_bits_keep_their_colours() {
        const RED: [u8; 3] = [255, 0, 0];
        const GREEN: [u8; 3] = [0, 255, 0];
        const BLUE: [u8; 3] = [0, 0, 255];
        // The lower row comes first, and with a negative height the upper one.
        let drawn = |high: i32| {
            let dib = dib(1, high as u32, &[255, 0, 0, 0, 0, 0, 255, 0]);
            pixels(&dib_to_png(&dib, 1000).unwrap())
        };
        assert_eq!(drawn(2), [RED, BLUE].concat());
        assert_eq!(drawn(-2), [BLUE, RED].concat());

        // Red, green, blue and red. The bytes are blue, green, red and an unused one.
        let palette = [0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 0, 255, 0];
        let dib = |wide: u8, bits: u8, packing: u8, colours: u8, rest: &[&[u8]]| {
            let mut dib = vec![0; 40];
            [dib[0], dib[4], dib[8], dib[12]] = [40, wide, 2, 1];
            [dib[14], dib[16], dib[32]] = [bits, packing, colours];
            dib.extend(rest.concat());
            pixels(&dib_to_png(&dib, 1000).unwrap())
        };
        // The lower row comes first, and every row is filled up to four bytes. With one
        // bit the ninth pixel is in the second byte.
        let one = dib(
            9,
            1,
            0,
            2,
            &[&palette[..8], &[0, 0x80, 9, 9, 0x40, 0, 9, 9]],
        );
        let mut expected = [RED; 18];
        expected[1] = GREEN;
        expected[17] = GREEN;
        assert_eq!(one, expected.concat());
        let four = dib(
            3,
            4,
            0,
            4,
            &[&palette, &[0x21, 0x0F, 9, 9, 0x01, 0x2F, 9, 9]],
        );
        assert_eq!(four, [RED, GREEN, BLUE, BLUE, GREEN, RED].concat());

        // Five bits for each colour, and six for green if the masks say so.
        let lower = [0x00, 0x7C, 0xE0, 0x03];
        let upper = [0x1F, 0x00, 0xFF, 0x7F];
        let plain = dib(2, 16, 0, 0, &[&lower, &upper]);
        assert_eq!(plain, [BLUE, [255; 3], RED, GREEN].concat());
        let masks = [0, 0xF8, 0, 0, 0xE0, 0x07, 0, 0, 0x1F, 0, 0, 0];
        let lower = [0x00, 0xF8, 0xE0, 0x07];
        let upper = [0x1F, 0x00, 0xFF, 0xFF];
        let masked = dib(2, 16, 3, 0, &[&masks, &lower, &upper]);
        assert_eq!(masked, plain);
        // Ten bits for each colour, of which only the highest is set.
        let masks = [0, 0, 0xF0, 0x3F, 0, 0xFC, 0x0F, 0, 0xFF, 0x03, 0, 0];
        let ten = dib(1, 32, 3, 0, &[&masks, &[0, 0, 0, 0x20], &[0, 0, 0x08, 0]]);
        assert_eq!(ten, [[0, 128, 0], [128, 0, 0]].concat());
    }

    #[test]
    fn a_bitmap_with_too_many_pixels_is_told_from_a_broken_one() {
        let dib = |width: i32, height: i32| {
            let mut dib = vec![0; 48 + (8192 / 8 * 4097)];
            dib[0] = 40;
            dib[4..8].copy_from_slice(&width.to_le_bytes());
            dib[8..12].copy_from_slice(&height.to_le_bytes());
            [dib[12], dib[14]] = [1, 1];
            dib
        };
        let big = dib(8192, -4097);
        let too_large = Err(NoPng::TooLarge(Some(8192 * 4097 * 4)));
        assert_eq!(dib_to_png(&big, MAX_DIB_BYTES), too_large);
        assert!(dib_to_png(&dib(8192, 4096), MAX_DIB_BYTES).is_ok());
        let broken = Err(NoPng::Broken);
        for claim in [(8192, 1 << 20), (i32::MIN, i32::MIN)] {
            let dib = dib(claim.0, claim.1);
            assert_eq!(dib_to_png(&dib, MAX_DIB_BYTES), broken);
        }
        assert_eq!(dib_to_png(&big[..14], MAX_DIB_BYTES), broken);
    }

    #[test]
    fn the_limit_counts_for_the_png_and_not_for_the_bitmap() {
        // Black, so that it packs well.
        let dib = dib(500, 400, &[0; 500 * 400 * 4]);
        let png = dib_to_png(&dib, dib.len() / 10).unwrap();
        assert!(pixels(&png) == [0; 500 * 400 * 3]);
        assert_eq!(dib_to_png(&dib, png.len()).as_ref(), Ok(&png));
        for limit in [0, png.len() / 2, png.len() - 1] {
            assert_eq!(dib_to_png(&dib, limit), Err(NoPng::TooLarge(None)));
        }
    }

    #[test]
    fn an_alpha_counts_only_if_there_is_any() {
        let png = |alphas: [u8; 2]| {
            let mut dib = vec![0; 124];
            [dib[0], dib[4], dib[8], dib[12], dib[14], dib[16]] = [124, 2, 1, 1, 32, 3];
            // Red, green, blue and alpha.
            [dib[42], dib[45], dib[48], dib[55]] = [0xFF; 4];
            dib.extend([3, 2, 1, alphas[0], 6, 5, 4, alphas[1]]);
            pixels(&dib_to_png(&dib, 1000).unwrap())
        };
        assert_eq!(png([0, 7]), [1, 2, 3, 0, 4, 5, 6, 7]);
        assert_eq!(png([255, 0]), [1, 2, 3, 255, 4, 5, 6, 0]);
        for none in [0, 255] {
            assert_eq!(png([none; 2]), [1, 2, 3, 4, 5, 6]);
        }
    }
}
