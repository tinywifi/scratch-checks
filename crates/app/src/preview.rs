use hoardling_core::transform::hex_colour;
use hoardling_core::{Capture, Format, Kind, Origin, Row, percent_decode};
use png::Transformations;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::borrow::Cow;
use std::io::Cursor;
use std::ops::Range;

// The window lays out all the text it gets, seen or not, and stands still for that long.
const LONGEST_TEXT: usize = 16 * 1024;
const MOST_FILES: usize = 1000;
const MOST_PIXELS: u64 = 100_000_000;
// Between two questions whether to stop, which take a few milliseconds of work on a wide image.
const ROWS_AT_ONCE: usize = 100;

pub type Found = Vec<Range<usize>>;

/// What the window shows of a clip. The worker makes it, so that a large image never holds up the
/// window.
#[derive(Debug, Clone, Default)]
pub struct Preview {
    pub size: Size,
    pub content: Content,
    /// What the search found in the text, in bytes.
    pub matches: Found,
    /// The same for the name and the folder of each file.
    pub file_matches: Vec<(Found, Found)>,
    /// There may be others than these.
    pub more_matches: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Size {
    #[default]
    Unknown,
    Characters(usize),
    Files(usize),
    Pixels(u32, u32),
}

#[derive(Debug, Clone, Default)]
pub enum Content {
    #[default]
    Nothing,
    Text(String),
    /// With its red, green, blue and how solid it is.
    Colour(String, [u8; 4]),
    Image(SharedPixelBuffer<Rgba8Pixel>),
    Files(Vec<File>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub name: String,
    pub folder: String,
}

impl Preview {
    /// Images are scaled down to fit into `room`, in pixels. That can take a second, so `stop` is
    /// asked again and again, and ends it with `None`.
    pub fn of(
        formats: Vec<Format>,
        room: (u32, u32),
        stop: impl FnMut() -> bool,
    ) -> Option<Preview> {
        let clip = Capture {
            formats,
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        Some(match clip.kind() {
            Kind::Text => text(&data(&clip, "text/plain")),
            Kind::Files => files(&data(&clip, "text/uri-list")),
            Kind::Image => return image(&clip, room, stop),
            Kind::Other => Preview::default(),
        })
    }

    /// The same without what is in the clip.
    pub fn hidden(self, row: &Row) -> Preview {
        let has_words = row.title.is_some() || matches!(row.kind, Kind::Text | Kind::Files);
        let content = if has_words {
            Content::Text(hidden_line(row))
        } else {
            Content::Nothing
        };
        Preview { content, ..self }
    }
}

/// What the list shows of a clip while its text is hidden: the title, or else the first few
/// characters.
pub fn hidden_line(row: &Row) -> String {
    match (&row.title, row.kind) {
        (Some(title), _) => title.clone(),
        (None, Kind::Text | Kind::Files) => beginning(&row.preview),
        // It names the kind and nothing of what is in the clip.
        (None, Kind::Image | Kind::Other) => row.preview.clone(),
    }
}

/// Never more than a quarter, since the text can be a password.
pub(crate) fn beginning(text: &str) -> String {
    let shown = (text.chars().count() / 4).min(4);
    let more = (!text.is_empty()).then_some('…');
    text.chars().take(shown).chain(more).collect()
}

fn data<'a>(clip: &'a Capture, name: &str) -> Cow<'a, str> {
    let found = clip.formats.iter().find(|f| f.name == name);
    String::from_utf8_lossy(found.map_or(&[], |f| &f.data))
}

fn text(text: &str) -> Preview {
    let content = if text.len() > LONGEST_TEXT {
        let end = text.floor_char_boundary(LONGEST_TEXT);
        Content::Text(format!("{}\n…", &text[..end]))
    } else {
        match hex_colour(text) {
            Some(rgba) => Content::Colour(text.trim().to_string(), rgba),
            None => Content::Text(text.to_string()),
        }
    };
    Preview {
        size: Size::Characters(text.chars().count()),
        content,
        ..Default::default()
    }
}

fn files(list: &str) -> Preview {
    Preview {
        size: Size::Files(uris(list).count()),
        content: Content::Files(uris(list).take(MOST_FILES).map(file).collect()),
        ..Default::default()
    }
}

/// The files of a `text/uri-list`.
pub(crate) fn uris(list: &str) -> impl Iterator<Item = &str> {
    let lines = list.lines().map(str::trim);
    lines.filter(|line| !line.is_empty() && !line.starts_with('#'))
}

pub(crate) fn file(uri: &str) -> File {
    let Some(path) = uri.strip_prefix("file://") else {
        return File {
            name: uri.to_string(),
            folder: String::new(),
        };
    };
    let path = percent_decode(path.trim_end_matches('/'));
    // Tells the systems apart by the shape, since a clip can come from another machine.
    let (path, separator) = match path.strip_prefix('/') {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => (rest.replace('/', "\\"), '\\'),
        Some(_) => (path, '/'),
        None => (format!("\\\\{}", path.replace('/', "\\")), '\\'),
    };
    match path.rsplit_once(separator) {
        Some(("", name)) => File {
            name: name.to_string(),
            folder: separator.to_string(),
        },
        Some((folder, name)) => File {
            name: name.to_string(),
            folder: folder.to_string(),
        },
        None => File {
            name: path,
            folder: String::new(),
        },
    }
}

fn image(clip: &Capture, room: (u32, u32), mut stop: impl FnMut() -> bool) -> Option<Preview> {
    let found = clip.formats.iter().find(|f| f.name == "image/png");
    let mut stopped = false;
    let shrunk = found.and_then(|png| {
        shrink(&png.data, room, || {
            stopped = stop();
            stopped
        })
    });
    match shrunk {
        Some((pixels, width, height)) => Some(Preview {
            size: Size::Pixels(width, height),
            content: Content::Image(pixels),
            ..Default::default()
        }),
        None => (!stopped).then(Preview::default),
    }
}

/// An image as the rows of the list show it.
#[derive(Debug, Clone)]
pub struct Picture {
    /// Fits into the room of the open row.
    pub large: SharedPixelBuffer<Rgba8Pixel>,
    /// Covers a square of `CLOSED` in the others. The window takes the nearest pixel when it shrinks an
    /// image, and between this size and the large one that leaves nothing to recognise.
    pub small: SharedPixelBuffer<Rgba8Pixel>,
}

/// In logical pixels.
const OPEN: (f32, f32) = (256.0, 160.0);
const CLOSED: f32 = 28.0;

impl Picture {
    /// `scale` is how many pixels a logical one has. `None` for what is no image, and when `stop` has
    /// ended it.
    pub fn of(png: &[u8], scale: f32, stop: impl FnMut() -> bool) -> Option<Picture> {
        let pixels = |length: f32| (length * scale).round() as u32;
        let (large, ..) = shrink(png, (pixels(OPEN.0), pixels(OPEN.1)), stop)?;
        let small = smaller(&large, pixels(CLOSED));
        Some(Picture { large, small })
    }
}

/// So that the shorter side is `side` long, if it is longer. Each pixel is the average of the area it
/// stands for.
fn smaller(image: &SharedPixelBuffer<Rgba8Pixel>, side: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let (width, height) = (image.width(), image.height());
    let shorter = width.min(height);
    if shorter <= side || side == 0 {
        return image.clone();
    }
    let part = |length: u32| (length * side / shorter).max(1);
    let mut small = SharedPixelBuffer::new(part(width), part(height));
    let (wide, high) = (small.width(), small.height());
    let from = |at: u32, whole: u32, parts: u32| at * whole / parts;
    let pixels = image.as_slice();
    for (at, pixel) in small.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (at as u32 % wide, at as u32 / wide);
        let mut sums = [0u32; 4];
        let mut count = 0;
        for y in from(y, height, high)..from(y + 1, height, high) {
            for x in from(x, width, wide)..from(x + 1, width, wide) {
                let p = pixels[(y * width + x) as usize];
                let alpha = u32::from(p.a);
                for (sum, value) in sums.iter_mut().zip([p.r, p.g, p.b]) {
                    *sum += u32::from(value) * alpha;
                }
                sums[3] += alpha;
                count += 1;
            }
        }
        let [r, g, b, alpha] = sums;
        let colour = |sum: u32| sum.checked_div(alpha).unwrap_or(0) as u8;
        *pixel = Rgba8Pixel::new(colour(r), colour(g), colour(b), (alpha / count) as u8);
    }
    small
}

// Goes row by row, so that a large screenshot is never in memory as a whole. Each pixel is the
// average of the area it stands for.
fn shrink(
    png: &[u8],
    room: (u32, u32),
    mut stop: impl FnMut() -> bool,
) -> Option<(SharedPixelBuffer<Rgba8Pixel>, u32, u32)> {
    let mut decoder = png::Decoder::new(Cursor::new(png));
    decoder.set_transformations(Transformations::normalize_to_color8() | Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = reader.info().size();
    if u64::from(width) * u64::from(height) > MOST_PIXELS {
        return None;
    }
    let samples = reader.output_color_type().0.samples();
    let (wide, high) = fit((width, height), room);
    let mut image = SharedPixelBuffer::new(wide, high);
    let column = |x: usize| (x as u64 * u64::from(wide) / u64::from(width)) as usize;
    let line = |y: usize| y as u64 * u64::from(high) / u64::from(height);
    let mut sums = vec![[0u64; 5]; image.width() as usize];
    let mut lines = image.make_mut_slice().chunks_exact_mut(sums.len());
    let mut add = |y: usize, row: &[u8]| {
        for (x, pixel) in row.chunks_exact(samples).enumerate() {
            let (r, g, b, a) = match *pixel {
                [r, g, b, a] => (r, g, b, a),
                [grey, a] => (grey, grey, grey, a),
                _ => return,
            };
            let alpha = u64::from(a);
            let sum = &mut sums[column(x)];
            for (sum, value) in sum.iter_mut().zip([r, g, b]) {
                *sum += u64::from(value) * alpha;
            }
            sum[3] += alpha;
            sum[4] += 1;
        }
        if line(y) != line(y + 1) {
            for (pixel, sum) in lines.next().into_iter().flatten().zip(&mut sums) {
                let [r, g, b, alpha, count] = std::mem::take(sum);
                let part = |colour: u64| colour.checked_div(alpha).unwrap_or(0) as u8;
                let alpha = alpha.checked_div(count).unwrap_or(0) as u8;
                *pixel = Rgba8Pixel::new(part(r), part(g), part(b), alpha);
            }
        }
    };

    if reader.info().interlaced {
        // Its rows come in seven passes, so this kind has to be decoded in one go.
        // shortcut: it cannot be stopped. Read it pass by pass if such images turn out to be common.
        let mut whole = vec![0; reader.output_buffer_size()?];
        let length = reader.next_frame(&mut whole).ok()?.line_size;
        for (y, row) in whole.chunks_exact(length).enumerate() {
            add(y, row);
        }
    } else {
        for y in 0..height as usize {
            if y % ROWS_AT_ONCE == 0 && stop() {
                return None;
            }
            add(y, reader.next_row().ok()??.data());
        }
    }
    Some((image, width, height))
}

pub(crate) fn fit((width, height): (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let share = f64::from(room.0) / f64::from(width);
    let share = share.min(f64::from(room.1) / f64::from(height)).min(1.0);
    let part = |side: u32| ((f64::from(side) * share).round() as u32).max(1);
    (part(width), part(height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::ClipId;

    #[test]
    fn a_hidden_clip_shows_its_title_or_a_few_characters() {
        let row = |kind, preview: &str, title: Option<&str>| Row {
            id: ClipId(1),
            seq: 1,
            kind,
            preview: preview.into(),
            source_app: None,
            used_at: 0,
            size: 1,
            keep: false,
            group: None,
            pin: None,
            title: title.map(String::from),
            hotkey: None,
            template: false,
        };
        let text = |text: &str| hidden_line(&row(Kind::Text, text, None));
        assert_eq!(text("correct horse battery"), "corr…");
        assert_eq!(text("hunter12"), "hu…");
        assert_eq!(text("äöüß"), "ä…");
        assert_eq!(text("123"), "…");
        assert_eq!(text(""), "");
        assert_eq!(hidden_line(&row(Kind::Files, "plan.txt", None)), "pl…");
        let titled = row(Kind::Text, "correct horse", Some("Bank"));
        assert_eq!(hidden_line(&titled), "Bank");
        let image = row(Kind::Image, "Image 8 × 6", None);
        assert_eq!(hidden_line(&image), "Image 8 × 6");

        let shown = |content, row: &Row| {
            let size = Size::Characters(13);
            let hidden = Preview {
                size,
                content,
                ..Preview::default()
            }
            .hidden(row);
            assert_eq!(hidden.size, size);
            hidden.content
        };
        let picture = || Content::Image(SharedPixelBuffer::new(1, 1));
        assert!(matches!(shown(picture(), &image), Content::Nothing));
        let of_text = |content, row: &Row| match shown(content, row) {
            Content::Text(text) => text,
            _ => panic!("something else is shown"),
        };
        let named = row(Kind::Image, "Image 8 × 6", Some("Map"));
        assert_eq!(of_text(picture(), &named), "Map");
        let colour = Content::Colour("#ff0000ff".into(), [255, 0, 0, 255]);
        assert_eq!(of_text(colour, &row(Kind::Text, "#ff0000ff", None)), "#f…");
        let whole = Content::Text("correct horse".into());
        assert_eq!(of_text(whole, &titled), "Bank");
    }

    fn clip(name: &str, data: &[u8]) -> Preview {
        let format = Format {
            name: name.into(),
            data: data.to_vec(),
        };
        Preview::of(vec![format], (1000, 500), || false).unwrap()
    }

    fn png(width: u32, height: u32, colour: png::ColorType, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(colour);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        out
    }

    #[test]
    fn long_text_is_cut_on_a_character() {
        let text = format!("a{}", "é".repeat(LONGEST_TEXT / 2));
        let preview = clip("text/plain", text.as_bytes());
        assert_eq!(preview.size, Size::Characters(8193));
        let Content::Text(shown) = preview.content else {
            panic!("{:?}", preview.content);
        };
        assert_eq!(shown, format!("{}\n…", &text[..LONGEST_TEXT - 1]));
    }

    #[test]
    fn colours_are_recognised() {
        for (text, want) in [
            ("#2F6F62", [0x2f, 0x6f, 0x62, 0xff]),
            (" #fff\n", [0xff; 4]),
            ("#2f6f6280", [0x2f, 0x6f, 0x62, 0x80]),
        ] {
            match clip("text/plain", text.as_bytes()).content {
                Content::Colour(shown, rgba) => {
                    assert_eq!((shown.as_str(), rgba), (text.trim(), want))
                }
                other => panic!("{text}: {other:?}"),
            }
        }
        for text in ["#12345", "fff", "#ggg", "#fff and more", "#é1"] {
            assert!(matches!(
                clip("text/plain", text.as_bytes()).content,
                Content::Text(_)
            ));
        }
    }

    #[test]
    fn files_show_their_folder() {
        let list = "file:///C:/My%20files/a.txt\r\nfile://server/share/b.txt\r\nfile:///Users/me/dir/\r\nfile:///top\r\nhttps://example.org/x\r\n";
        let preview = clip("text/uri-list", list.as_bytes());
        assert_eq!(preview.size, Size::Files(5));
        let Content::Files(files) = preview.content else {
            panic!("{:?}", preview.content);
        };
        let shown: Vec<_> = files
            .iter()
            .map(|f| (f.name.as_str(), f.folder.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("a.txt", "C:\\My files"),
                ("b.txt", "\\\\server\\share"),
                ("dir", "/Users/me"),
                ("top", "/"),
                ("https://example.org/x", ""),
            ]
        );
    }

    #[test]
    fn images_fit_and_keep_their_shape() {
        for (size, want) in [
            ((1000, 500), (1000, 500)),
            ((20, 30), (20, 30)),
            ((1500, 300), (1000, 200)),
            ((1500, 3000), (250, 500)),
            ((90_000, 1), (1000, 1)),
        ] {
            assert_eq!(fit(size, (1000, 500)), want, "{size:?}");
        }
        // The window has no room before it is shown.
        assert_eq!(fit((20, 30), (0, 0)), (1, 1));
    }

    #[test]
    fn large_images_are_shrunk() {
        let (width, height) = (2000, 4);
        let row: Vec<u8> = (0..width)
            .flat_map(|x| if x % 2 == 0 { [255; 3] } else { [1; 3] })
            .collect();
        let preview = clip(
            "image/png",
            &png(width, height, png::ColorType::Rgb, &row.repeat(4)),
        );
        assert_eq!(preview.size, Size::Pixels(2000, 4));
        let Content::Image(image) = preview.content else {
            panic!("{:?}", preview.content);
        };
        assert_eq!((image.width(), image.height()), (1000, 2));
        let grey = Rgba8Pixel::new(128, 128, 128, 255);
        assert!(image.as_slice().iter().all(|pixel| *pixel == grey));
    }

    #[test]
    fn rows_get_a_picture_for_each_size() {
        let row: Vec<u8> = (0..800)
            .flat_map(|x| if x < 400 { [200; 3] } else { [0; 3] })
            .collect();
        let data = png(800, 200, png::ColorType::Rgb, &row.repeat(200));
        let picture = Picture::of(&data, 2.0, || false).unwrap();
        let size = |image: &SharedPixelBuffer<Rgba8Pixel>| (image.width(), image.height());
        assert_eq!(size(&picture.large), (512, 128));
        assert_eq!(size(&picture.small), (224, 56));
        let small = picture.small.as_slice();
        assert_eq!((small[0].r, small[223].r, small[223].a), (200, 0, 255));

        // One that is small already is not made larger.
        let data = png(20, 10, png::ColorType::Rgb, &[7; 600]);
        let picture = Picture::of(&data, 1.0, || false).unwrap();
        assert_eq!(
            (size(&picture.large), size(&picture.small)),
            ((20, 10), (20, 10))
        );
        assert!(Picture::of(b"no image", 1.0, || false).is_none());
    }

    #[test]
    fn grey_and_clear_pixels_keep_their_look() {
        let pixels = [10, 255, 200, 0];
        let preview = clip(
            "image/png",
            &png(2, 1, png::ColorType::GrayscaleAlpha, &pixels),
        );
        let Content::Image(image) = preview.content else {
            panic!("{:?}", preview.content);
        };
        assert_eq!(image.as_slice()[0], Rgba8Pixel::new(10, 10, 10, 255));
        assert_eq!(image.as_slice()[1].a, 0);
    }

    #[test]
    fn damaged_images_show_nothing() {
        let whole = png(40, 40, png::ColorType::Rgb, &[7; 4800]);
        let mut huge = whole.clone();
        huge[16..24].fill(0x7f);
        for data in [&whole[..30], &huge[..], b"no image"] {
            assert!(matches!(clip("image/png", data).content, Content::Nothing));
        }
    }

    #[test]
    fn a_large_image_can_be_stopped() {
        let data = png(1, 1000, png::ColorType::Grayscale, &[7; 1000]);
        let format = Format {
            name: "image/png".into(),
            data,
        };
        let mut asked = 0;
        let preview = Preview::of(vec![format], (1000, 500), || {
            asked += 1;
            asked == 3
        });
        assert!(preview.is_none());
        assert_eq!(asked, 3);
    }

    #[test]
    fn unknown_formats_show_nothing() {
        assert!(matches!(clip("win:Odd", b"abc").content, Content::Nothing));
        assert!(matches!(
            Preview::of(Vec::new(), (1, 1), || true).unwrap().content,
            Content::Nothing
        ));
    }
}
