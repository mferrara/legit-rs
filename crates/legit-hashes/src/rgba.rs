//! 8-bit RGBA images: the input of the colour image hashes, `pdq-v1` and `blockhash-v1`.

use std::fmt;

use crate::luma::{check_buffer, check_buffer_on, check_size};
use crate::{Luma, Result};

/// A borrowed 8-bit RGBA image: four bytes a pixel, red, green, blue and alpha, row by row from
/// the top left. Alpha 0 is fully transparent and 255 opaque; the colour isn't premultiplied.
///
/// Making one checks its size, so every image hash of an `Rgba` succeeds. Its sides are limited to
/// [`MAX_DIMENSION`](crate::MAX_DIMENSION), as a [`Luma`] image's are.
///
/// ```
/// use legit_hashes::Rgba;
///
/// let pixels = vec![255; 640 * 480 * 4];
/// let image = Rgba::new(640, 480, &pixels)?;
/// assert_eq!(image.width(), 640);
/// # Ok::<(), legit_hashes::Error>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgba<'a> {
    width: u32,
    height: u32,
    pixels: &'a [u8],
}

impl<'a> Rgba<'a> {
    /// View `pixels` as a `width` × `height` RGBA image.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroDimension`](crate::Error::ZeroDimension) or
    /// [`Error::DimensionTooLarge`](crate::Error::DimensionTooLarge) when a side isn't from 1 to
    /// [`MAX_DIMENSION`](crate::MAX_DIMENSION), and [`Error::BufferLength`](crate::Error::BufferLength)
    /// when `pixels` isn't `width * height * 4` long.
    pub fn new(width: u32, height: u32, pixels: &'a [u8]) -> Result<Self> {
        check_size(width, height, 4, pixels.len())?;
        Ok(Self { width, height, pixels })
    }

    /// The width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// The height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, four bytes each, row by row from the top left.
    #[must_use]
    pub const fn pixels(&self) -> &'a [u8] {
        self.pixels
    }
}

impl fmt::Debug for Rgba<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rgba")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// An owned 8-bit RGBA image, such as one made from RGB or greyscale pixels.
/// [`view`](Self::view) borrows it for hashing.
///
/// ```
/// use legit_hashes::{RgbaBuf, blockhash_v1};
///
/// let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
/// let image = RgbaBuf::from_rgb8(2, 2, &rgb)?;
/// assert_eq!(image.pixels()[..8], [255, 0, 0, 255, 0, 255, 0, 255]);
///
/// let hash = blockhash_v1(image.view());
/// # Ok::<(), legit_hashes::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct RgbaBuf {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl RgbaBuf {
    /// Take `pixels` as a `width` × `height` RGBA image, four bytes a pixel.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroDimension`](crate::Error::ZeroDimension) or
    /// [`Error::DimensionTooLarge`](crate::Error::DimensionTooLarge) when a side isn't from 1 to
    /// [`MAX_DIMENSION`](crate::MAX_DIMENSION), and [`Error::BufferLength`](crate::Error::BufferLength)
    /// when `pixels` isn't `width * height * 4` long.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        check_size(width, height, 4, pixels.len())?;
        Ok(Self { width, height, pixels })
    }

    /// Make an opaque image from a `width` × `height` RGB image, three bytes a pixel: each pixel
    /// keeps its colour and gets alpha 255.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroDimension`](crate::Error::ZeroDimension) or
    /// [`Error::DimensionTooLarge`](crate::Error::DimensionTooLarge) when a side isn't from 1 to
    /// [`MAX_DIMENSION`](crate::MAX_DIMENSION), and [`Error::BufferLength`](crate::Error::BufferLength)
    /// when `rgb` isn't `width * height * 3` long. On a 32-bit target, returns
    /// [`Error::DimensionTooLarge`](crate::Error::DimensionTooLarge) too when the RGBA image, four
    /// bytes a pixel, can't be held in one buffer; on a 64-bit target every image fits.
    pub fn from_rgb8(width: u32, height: u32, rgb: &[u8]) -> Result<Self> {
        check_size(width, height, 3, rgb.len())?;
        check_buffer(width, height, 4)?;
        let (pixels, _) = rgb.as_chunks::<3>();
        let pixels = pixels
            .iter()
            .flat_map(|&[red, green, blue]| [red, green, blue, u8::MAX])
            .collect();
        Ok(Self { width, height, pixels })
    }

    /// Make an opaque image from a luma image: each grey level `v` becomes the colour `(v, v, v)`
    /// with alpha 255.
    ///
    /// ```
    /// use legit_hashes::{Luma, RgbaBuf};
    ///
    /// let grey = RgbaBuf::from_luma(Luma::new(2, 1, &[7, 200])?);
    /// assert_eq!(grey.pixels(), [7, 7, 7, 255, 200, 200, 200, 255]);
    /// # Ok::<(), legit_hashes::Error>(())
    /// ```
    ///
    /// # Panics
    ///
    /// Only on a target whose pointers can't address the RGBA copy, four bytes a pixel: on a
    /// 32-bit target, an image of more than `isize::MAX / 4` pixels, 536,870,911. On a 64-bit
    /// target every image fits and this never panics. [`RgbaBuf::try_from_luma`] returns
    /// [`Error::DimensionTooLarge`](crate::Error::DimensionTooLarge) for such an image instead.
    #[must_use]
    pub fn from_luma(image: Luma<'_>) -> Self {
        match Self::try_from_luma(image) {
            Ok(copy) => copy,
            Err(_) => panic!(
                "a `{}x{}` RGBA image can't be held in one buffer on this target",
                image.width(),
                image.height()
            ),
        }
    }

    /// [`RgbaBuf::from_luma`], returning an error where it would panic.
    ///
    /// ```
    /// use legit_hashes::{Luma, RgbaBuf};
    ///
    /// let grey = Luma::new(2, 1, &[7, 200])?;
    /// assert_eq!(RgbaBuf::try_from_luma(grey)?, RgbaBuf::from_luma(grey));
    /// # Ok::<(), legit_hashes::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::DimensionTooLarge`](crate::Error::DimensionTooLarge) when the RGBA copy,
    /// four bytes a pixel, can't be held in one buffer on this target: only on a 32-bit target,
    /// for an image of more than `isize::MAX / 4` pixels, 536,870,911. On a 64-bit target every
    /// image fits.
    pub fn try_from_luma(image: Luma<'_>) -> Result<Self> {
        Self::try_from_luma_on(image, usize::BITS)
    }

    /// [`RgbaBuf::try_from_luma`] on a target whose pointers are `pointer_bits` wide.
    fn try_from_luma_on(image: Luma<'_>, pointer_bits: u32) -> Result<Self> {
        check_buffer_on(image.width(), image.height(), 4, pointer_bits)?;
        Ok(Self {
            width: image.width(),
            height: image.height(),
            pixels: image.pixels().iter().flat_map(|&v| [v, v, v, u8::MAX]).collect(),
        })
    }

    /// Borrow the image for hashing.
    #[must_use]
    pub fn view(&self) -> Rgba<'_> {
        Rgba {
            width: self.width,
            height: self.height,
            pixels: &self.pixels,
        }
    }

    /// The width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// The height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, four bytes each, row by row from the top left.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Take the pixels out.
    #[must_use]
    pub fn into_pixels(self) -> Vec<u8> {
        self.pixels
    }
}

impl fmt::Debug for RgbaBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RgbaBuf")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_from_luma_refuses_an_image_whose_rgba_copy_the_target_cant_address() {
        // A 16-bit target addresses 32,767 bytes: 8,191 RGBA pixels fit, 8,192 don't...
        let levels: Vec<u8> = (0..128 * 64).map(|i| (i * 37 % 256) as u8).collect();
        let fits = Luma::new(1, 8_191, &levels[..8_191]).unwrap();
        assert_eq!(RgbaBuf::try_from_luma_on(fits, 16), Ok(RgbaBuf::from_luma(fits)));
        let over = Luma::new(128, 64, &levels).unwrap();
        assert_eq!(
            RgbaBuf::try_from_luma_on(over, 16),
            Err(crate::Error::DimensionTooLarge { width: 128, height: 64 })
        );
        // ...and on 32 and 64 bits both fit, with the infallible form's pixels.
        for pointer_bits in [32, 64] {
            assert_eq!(
                RgbaBuf::try_from_luma_on(over, pointer_bits),
                Ok(RgbaBuf::from_luma(over))
            );
        }
        assert_eq!(RgbaBuf::try_from_luma(over), Ok(RgbaBuf::from_luma(over)));
    }
}
