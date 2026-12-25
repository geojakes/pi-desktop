//! Pictures that the user gives to Pi.

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gpui_kit::{Img, Styled, img, px};
use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use pi_session::Picture;

/// Models scale larger ones down themselves, or refuse them.
const MAX_SIDE: u32 = 2000;
/// Some providers refuse pictures over 5 MB, counted in base64.
const MAX_BYTES: usize = 3_500_000;

/// What every model that takes pictures can read.
const KNOWN: [ImageFormat; 4] = [
    ImageFormat::Png,
    ImageFormat::Jpeg,
    ImageFormat::Gif,
    ImageFormat::WebP,
];

/// Whether a file is a picture that [`prepare`] can read, going by its name.
pub fn is_picture(path: &Path) -> bool {
    let format = ImageFormat::from_path(path).ok();
    format.is_some_and(|f| KNOWN.contains(&f) || matches!(f, ImageFormat::Bmp | ImageFormat::Tiff))
}

/// Makes a picture small enough and gives it a format that models know.
pub fn prepare(bytes: Vec<u8>) -> Result<Picture, String> {
    let reader = || ImageReader::new(Cursor::new(&bytes)).with_guessed_format();
    let first = reader().map_err(|e| e.to_string())?;
    let format = first.format().ok_or("this is no picture")?;
    let (width, height) = first.into_dimensions().map_err(|e| e.to_string())?;
    let decoder = reader().map_err(|e| e.to_string())?.into_decoder();
    let mut decoder = decoder.map_err(|e| e.to_string())?;
    // A photo can lie on its side, with a note that says so. Not every model
    // reads the note.
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    let fits = width.max(height) <= MAX_SIDE && bytes.len() <= MAX_BYTES;
    if fits && KNOWN.contains(&format) && orientation == Orientation::NoTransforms {
        return Ok(picture(format, &bytes));
    }
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    image.apply_orientation(orientation);
    if width.max(height) > MAX_SIDE {
        image = image.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    if png.len() <= MAX_BYTES {
        return Ok(picture(ImageFormat::Png, &png));
    }
    loop {
        let mut jpeg = Vec::new();
        image
            .to_rgb8()
            .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, 85))
            .map_err(|e| e.to_string())?;
        if jpeg.len() <= MAX_BYTES {
            return Ok(picture(ImageFormat::Jpeg, &jpeg));
        }
        image = image.thumbnail(image.width() * 3 / 4, image.height() * 3 / 4);
    }
}

fn picture(format: ImageFormat, bytes: &[u8]) -> Picture {
    Picture {
        mime: format.to_mime_type().into(),
        data: STANDARD.encode(bytes).into(),
    }
}

/// A picture that the window can draw, small.
#[derive(Clone)]
pub struct Thumbnail {
    image: Arc<gpui_kit::Image>,
    width: f32,
    height: f32,
}

impl Thumbnail {
    pub fn new(picture: &Picture) -> Option<Self> {
        let format = gpui_kit::ImageFormat::from_mime_type(&picture.mime)?;
        let bytes = STANDARD.decode(&*picture.data).ok()?;
        let reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format();
        let (width, height) = reader.ok()?.into_dimensions().ok()?;
        let (width, height) = (width.max(1) as f32, height.max(1) as f32);
        let scale = (160. / width).min(120. / height).min(1.);
        Some(Self {
            image: Arc::new(gpui_kit::Image::from_bytes(format, bytes)),
            width: width * scale,
            height: height * scale,
        })
    }

    pub fn render(&self) -> Img {
        img(self.image.clone())
            .flex_none()
            .w(px(self.width))
            .h(px(self.height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), format)
            .unwrap();
        bytes
    }

    fn size(picture: &Picture) -> (u32, u32) {
        let bytes = STANDARD.decode(&*picture.data).unwrap();
        let image = image::load_from_memory(&bytes).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn a_picture_that_fits_stays_as_it_is() {
        for format in KNOWN {
            let bytes = encode(&DynamicImage::new_rgb8(30, 20), format);
            let picture = prepare(bytes.clone()).unwrap();
            assert_eq!(STANDARD.decode(&*picture.data).unwrap(), bytes);
            assert_eq!(picture.mime, format.to_mime_type());
            let small = Thumbnail::new(&picture).unwrap();
            assert_eq!((small.width, small.height), (30., 20.));
        }
    }

    #[test]
    fn others_are_made_to_fit() {
        let wide = DynamicImage::new_rgb8(5000, 1000);
        let picture = prepare(encode(&wide, ImageFormat::Jpeg)).unwrap();
        assert_eq!(size(&picture), (2000, 400));
        let small = Thumbnail::new(&picture).unwrap();
        assert_eq!((small.width, small.height), (160., 32.));
        let tiff = prepare(encode(&DynamicImage::new_rgb8(30, 20), ImageFormat::Tiff)).unwrap();
        assert_eq!((&*tiff.mime, size(&tiff)), ("image/png", (30, 20)));
        // Noise, which PNG cannot make small.
        let mut seed = 1u32;
        let noise = image::RgbImage::from_fn(1900, 1900, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            image::Rgb(seed.to_le_bytes()[1..].try_into().unwrap())
        });
        let picture = prepare(encode(&noise.into(), ImageFormat::Png)).unwrap();
        assert_eq!(picture.mime, "image/jpeg");
        assert!(picture.data.len() < 5_000_000, "{}", picture.data.len());
        assert!(prepare(b"no picture".to_vec()).is_err());
    }

    #[test]
    fn a_photo_that_lies_on_its_side_is_put_upright() {
        for (width, upright) in [(30, (20, 30)), (5000, (8, 2000))] {
            let photo = encode(&DynamicImage::new_rgb8(width, 20), ImageFormat::Jpeg);
            // Exif with one entry: orientation 6, a quarter turn clockwise.
            let exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\
                \x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
            let photo = [&photo[..2], exif, &photo[2..]].concat();
            assert_eq!(size(&prepare(photo).unwrap()), upright);
        }
    }

    #[test]
    fn names_tell_what_is_a_picture() {
        for (name, is) in [
            ("a.PNG", true),
            ("a.jpeg", true),
            ("a.rs", false),
            ("a", false),
        ] {
            assert_eq!(is_picture(Path::new(name)), is, "{name}");
        }
    }
}
