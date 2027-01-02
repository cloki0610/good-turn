//! Re-saves a seller's photo. A phone can write the place, the time and its own
//! serial number into a photo. Only the picture itself is copied into the new file.

use std::io::Cursor;

use image::{
    DynamicImage, ImageDecoder, ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder,
    imageops::FilterType,
};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

pub const UPLOAD_MAX: usize = 15 * 1024 * 1024;
/// Room for the largest photos that phones commonly take, at 50 megapixels.
const PIXELS_MAX: u64 = 51_000_000;
/// The longest side of the photo we keep.
const SIDE_MAX: u32 = 1600;
const SIDE_MIN: u32 = 300;

const UNREADABLE: &str = "We can't read this file. Use a photo saved as JPEG, PNG or WebP.";

/// `Err` says what the seller can do. This takes up to a few seconds of work.
pub fn resave(upload: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut reader = ImageReader::new(Cursor::new(upload))
        .with_guessed_format()
        .map_err(|_| UNREADABLE)?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(PIXELS_MAX * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| UNREADABLE)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > PIXELS_MAX {
        return Err("This photo is larger than 50 megapixels. Use a smaller one.");
    }
    if width.min(height) < SIDE_MIN {
        return Err("This photo is too small. Each side needs at least 300 pixels.");
    }
    let orientation = decoder.orientation().map_err(|_| UNREADABLE)?;
    let profile = decoder.icc_profile().ok().flatten();
    let mut photo = DynamicImage::from_decoder(decoder).map_err(|_| UNREADABLE)?;
    if width.max(height) > SIDE_MAX {
        photo = photo.resize(SIDE_MAX, SIDE_MAX, FilterType::Triangle);
    }
    photo.apply_orientation(orientation);
    let mut photo = on_white(photo);
    if let Some(profile) = profile {
        to_standard_colours(&mut photo, &profile);
    }
    let mut saved = Vec::new();
    JpegEncoder::new_with_quality(&mut saved, 85)
        .encode_image(&photo)
        .map_err(|_| UNREADABLE)?;
    Ok(saved)
}

/// JPEG has no see-through parts, so they become white.
fn on_white(photo: DynamicImage) -> RgbImage {
    if !photo.color().has_alpha() {
        return photo.into_rgb8();
    }
    let photo = photo.into_rgba8();
    RgbImage::from_fn(photo.width(), photo.height(), |x, y| {
        let [r, g, b, a] = photo.get_pixel(x, y).0.map(u32::from);
        Rgb([r, g, b].map(|c| ((c * a + 255 * (255 - a)) / 255) as u8))
    })
}

/// Many phones save wider colours and say so in a part we drop. Without this
/// step, their photos would look dull. A photo we can't convert stays as it is.
fn to_standard_colours(photo: &mut RgbImage, profile: &[u8]) {
    let Ok(profile) = ColorProfile::new_from_slice(profile) else {
        return;
    };
    if profile.color_space != DataColorSpace::Rgb {
        return;
    }
    let standard = ColorProfile::new_srgb();
    let transform =
        profile.create_transform_8bit(Layout::Rgb, &standard, Layout::Rgb, TransformOptions::default());
    let mut converted = vec![0; photo.as_raw().len()];
    if let Ok(transform) = transform
        && transform.transform(photo.as_raw(), &mut converted).is_ok()
    {
        photo.copy_from_slice(&converted);
    }
}

#[cfg(test)]
mod tests {
    use image::{ImageEncoder, ImageFormat, Rgba, RgbaImage, codecs::png::PngEncoder, metadata::Orientation};

    use super::*;

    /// Red on the left half and blue on the right, with hidden data.
    fn phone_photo(width: u32, height: u32, orientation: Orientation) -> Vec<u8> {
        let photo = RgbImage::from_fn(width, height, |x, _| {
            Rgb(if x < width / 2 {
                [200, 30, 30]
            } else {
                [30, 30, 200]
            })
        });
        // A small Exif block: the orientation, then a camera name.
        let mut exif = b"II*\0\x08\0\0\0\x02\0".to_vec();
        exif.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation.to_exif(), 0, 0, 0]);
        exif.extend([0x10, 0x01, 2, 0, 12, 0, 0, 0, 38, 0, 0, 0]);
        exif.extend([0, 0, 0, 0]);
        exif.extend(b"SECRETPHONE\0");
        let mut file = Vec::new();
        let mut encoder = JpegEncoder::new(&mut file);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.encode_image(&photo).unwrap();
        file
    }

    #[test]
    fn hidden_data_goes_and_the_photo_stays_upright() {
        let file = phone_photo(2400, 1200, Orientation::Rotate90);
        assert!(file.windows(11).any(|w| w == b"SECRETPHONE"));
        let saved = resave(&file).unwrap();
        for mark in [&b"SECRETPHONE"[..], b"Exif", b"ICC_PROFILE", b"http"] {
            assert!(!saved.windows(mark.len()).any(|w| w == mark));
        }
        let photo = image::load_from_memory_with_format(&saved, ImageFormat::Jpeg)
            .unwrap()
            .into_rgb8();
        assert_eq!(photo.dimensions(), (800, 1600));
        // Turned to the right, the left half is now at the top.
        assert!(photo.get_pixel(400, 100)[0] > 150 && photo.get_pixel(400, 1500)[2] > 150);
    }

    #[test]
    fn wide_colours_are_converted() {
        let colour = RgbImage::from_pixel(300, 300, Rgb([220, 60, 60]));
        let mut file = Vec::new();
        let mut encoder = PngEncoder::new(&mut file);
        encoder
            .set_icc_profile(ColorProfile::new_display_p3().encode().unwrap())
            .unwrap();
        encoder
            .write_image(&colour, 300, 300, image::ExtendedColorType::Rgb8)
            .unwrap();
        let photo = image::load_from_memory(&resave(&file).unwrap())
            .unwrap()
            .into_rgb8();
        // The same red needs a higher number in the smaller colour range.
        assert!(
            photo.get_pixel(150, 150)[0] > 230,
            "{:?}",
            photo.get_pixel(150, 150)
        );
    }

    #[test]
    fn see_through_parts_turn_white() {
        let mut file = Cursor::new(Vec::new());
        RgbaImage::from_pixel(300, 300, Rgba([0, 0, 0, 0]))
            .write_to(&mut file, ImageFormat::Png)
            .unwrap();
        let photo = image::load_from_memory(&resave(file.get_ref()).unwrap())
            .unwrap()
            .into_rgb8();
        assert_eq!(photo.get_pixel(9, 9).0, [255, 255, 255]);
    }

    #[test]
    fn bad_files_are_refused() {
        let good = phone_photo(400, 400, Orientation::NoTransforms);
        assert!(resave(&good).is_ok());
        assert!(resave(&phone_photo(400, 200, Orientation::NoTransforms)).is_err());
        for bad in [
            &b""[..],
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            b"GIF89a",
            &good[..40],
        ] {
            assert_eq!(resave(bad), Err(UNREADABLE));
        }
        // A small file that claims to be huge.
        let mut bomb = Vec::new();
        PngEncoder::new(&mut bomb)
            .write_image(&vec![0; 300 * 300], 300, 300, image::ExtendedColorType::L8)
            .unwrap();
        bomb[16..24].copy_from_slice(&[0, 0, 0xff, 0xff, 0, 0, 0xff, 0xff]);
        assert!(resave(&bomb).is_err());
    }
}
