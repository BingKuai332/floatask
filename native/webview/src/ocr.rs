use anyhow::{Context, Result, bail};
use image::{
    GrayImage, RgbaImage,
    imageops::{self, FilterType},
};
use serde::{Deserialize, Serialize};
use windows::{
    Graphics::Imaging::{BitmapBufferAccessMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Win32::System::Com::CoIncrementMTAUsage,
    Win32::System::WinRT::{
        IMemoryBufferByteAccess, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
    },
    core::Interface,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Treatment {
    Original,
    Grayscale,
    #[default]
    Contrast,
    Binary,
}

struct Apartment;
impl Apartment {
    fn new() -> Result<Self> {
        // windows-rs caches WinRT activation factories. Keep the MTA available
        // across transient OCR jobs so those factories stay valid.
        static MTA: std::sync::OnceLock<windows::core::Result<()>> = std::sync::OnceLock::new();
        MTA.get_or_init(|| unsafe { CoIncrementMTAUsage().map(|_| ()) })
            .clone()?;
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

pub fn languages() -> Result<Vec<(String, String)>> {
    let _apartment = Apartment::new()?;
    let mut languages = Vec::new();
    for language in OcrEngine::AvailableRecognizerLanguages()? {
        languages.push((
            language.LanguageTag()?.to_string_lossy(),
            language.NativeName()?.to_string_lossy(),
        ));
    }
    languages.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(languages)
}

pub fn fit(image: &RgbaImage, limit: u32, upscale: bool) -> Option<RgbaImage> {
    dimensions(image.dimensions(), limit, upscale)
        .map(|(w, h)| imageops::resize(image, w, h, FilterType::Triangle))
}

fn dimensions((w, h): (u32, u32), limit: u32, upscale: bool) -> Option<(u32, u32)> {
    let longest = w.max(h);
    let scale = (f64::from(limit) / f64::from(longest)).min(if upscale { 2.0 } else { 1.0 });
    let dims = (
        (f64::from(w) * scale).round().max(1.0) as u32,
        (f64::from(h) * scale).round().max(1.0) as u32,
    );
    (dims != (w, h)).then_some(dims)
}

fn grayscale(image: &RgbaImage) -> GrayImage {
    let pixels = image
        .pixels()
        .map(|p| ((77 * u16::from(p[0]) + 150 * u16::from(p[1]) + 29 * u16::from(p[2])) >> 8) as u8)
        .collect();
    GrayImage::from_raw(image.width(), image.height(), pixels).unwrap()
}

fn contrast_lut(image: &GrayImage, treatment: Treatment) -> Option<[u8; 256]> {
    if treatment == Treatment::Grayscale {
        return None;
    }
    let mut histogram = [0u64; 256];
    let count = u64::from(image.width()) * u64::from(image.height());
    for &pixel in &image.as_raw()[..count as usize] {
        histogram[usize::from(pixel)] += 1;
    }
    let cutoff = count / 100;
    let reaches_cutoff = || {
        let mut sum = 0;
        move |&n: &u64| {
            sum += n;
            sum > cutoff
        }
    };
    let low = histogram.iter().position(reaches_cutoff()).unwrap_or(0);
    let high = histogram.iter().rposition(reaches_cutoff()).unwrap_or(0);
    if high <= low {
        return None;
    }
    let threshold = if treatment == Treatment::Binary {
        otsu(&histogram, count)
    } else {
        0
    };
    let invert = treatment == Treatment::Binary
        && histogram[threshold + 1..].iter().sum::<u64>() < count / 2;
    Some(std::array::from_fn(|value| {
        if treatment == Treatment::Binary {
            if (value > threshold) ^ invert { 255 } else { 0 }
        } else {
            ((value.clamp(low, high) - low) * 255 / (high - low)) as u8
        }
    }))
}

fn otsu(histogram: &[u64; 256], count: u64) -> usize {
    let total: u64 = histogram
        .iter()
        .enumerate()
        .map(|(i, n)| i as u64 * n)
        .sum();
    let (mut left_count, mut left_sum, mut best, mut threshold) = (0, 0, 0.0, 0);
    for (i, n) in histogram.iter().enumerate() {
        left_count += n;
        left_sum += i as u64 * n;
        let right_count = count - left_count;
        if left_count == 0 || right_count == 0 {
            continue;
        }
        let difference =
            left_sum as f64 / left_count as f64 - (total - left_sum) as f64 / right_count as f64;
        let variance = left_count as f64 * right_count as f64 * difference * difference;
        if variance > best {
            best = variance;
            threshold = i;
        }
    }
    threshold
}

pub fn recognize(
    image: &RgbaImage,
    tag: &str,
    treatment: Treatment,
    upscale: bool,
) -> Result<String> {
    let _apartment = Apartment::new()?;
    let engine = if tag.is_empty() {
        OcrEngine::TryCreateFromUserProfileLanguages().or_else(|_| {
            let available = OcrEngine::AvailableRecognizerLanguages()?;
            let preferred = available
                .into_iter()
                .next()
                .ok_or_else(windows::core::Error::empty)?;
            OcrEngine::TryCreateFromLanguage(&preferred)
        })
    } else {
        let available = OcrEngine::AvailableRecognizerLanguages()?;
        let mut language = None;
        for candidate in available {
            if candidate
                .LanguageTag()?
                .to_string_lossy()
                .eq_ignore_ascii_case(tag)
            {
                language = Some(candidate);
                break;
            }
        }
        let Some(language) = language else {
            bail!("OCR 语言 {tag} 未安装");
        };
        OcrEngine::TryCreateFromLanguage(&language)
    }
    .context("无法启动 Windows OCR，请在系统语言设置中安装 OCR 语言包")?;
    let limit = OcrEngine::MaxImageDimension()?;
    let bitmap = if treatment == Treatment::Original {
        let resized = fit(image, limit, upscale);
        let pixels = resized.as_ref().unwrap_or(image);
        make_bitmap(
            pixels.as_raw(),
            pixels.dimensions(),
            BitmapPixelFormat::Rgba8,
            None,
        )?
    } else {
        let mut pixels = grayscale(image);
        if let Some((w, h)) = dimensions(pixels.dimensions(), limit, upscale) {
            pixels = imageops::resize(&pixels, w, h, FilterType::Triangle);
        }
        let lut = contrast_lut(&pixels, treatment);
        make_bitmap(
            pixels.as_raw(),
            pixels.dimensions(),
            BitmapPixelFormat::Gray8,
            lut.as_ref(),
        )?
    };
    let operation = engine.RecognizeAsync(&bitmap)?;
    let result = operation.join()?;
    let mut lines = Vec::new();
    for line in result.Lines()? {
        lines.push(line.Text()?.to_string_lossy());
    }
    Ok(lines.join("\n"))
}

fn make_bitmap(
    bytes: &[u8],
    (w, h): (u32, u32),
    format: BitmapPixelFormat,
    lut: Option<&[u8; 256]>,
) -> Result<SoftwareBitmap> {
    let bitmap = SoftwareBitmap::Create(format, w as i32, h as i32)?;
    {
        let buffer = bitmap.LockBuffer(BitmapBufferAccessMode::Write)?;
        let plane = buffer.GetPlaneDescription(0)?;
        let reference = buffer.CreateReference()?;
        let access: IMemoryBufferByteAccess = reference.cast()?;
        let (mut destination, mut capacity) = (std::ptr::null_mut(), 0u32);
        unsafe { access.GetBuffer(&mut destination, &mut capacity)? };
        let width = w as usize
            * if format == BitmapPixelFormat::Rgba8 {
                4
            } else {
                1
            };
        let rows = h as usize;
        let start = usize::try_from(plane.StartIndex)?;
        let stride = usize::try_from(plane.Stride)?;
        let end = start + rows.saturating_sub(1) * stride + width;
        anyhow::ensure!(
            !destination.is_null()
                && width <= stride
                && end <= capacity as usize
                && bytes.len() == rows * width,
            "Windows OCR 位图缓冲区尺寸不匹配"
        );
        // The bitmap remains locked until both the reference and its buffer go out of scope.
        unsafe {
            let destination = destination.add(start);
            let copy = |output: *mut u8, pixels: &[u8]| {
                if let Some(lut) = lut {
                    // Write mapped pixels directly, without reading uninitialized storage.
                    let output = std::slice::from_raw_parts_mut(
                        output.cast::<std::mem::MaybeUninit<u8>>(),
                        pixels.len(),
                    );
                    for (output, &pixel) in output.iter_mut().zip(pixels) {
                        output.write(lut[usize::from(pixel)]);
                    }
                } else {
                    output.copy_from_nonoverlapping(pixels.as_ptr(), pixels.len());
                }
            };
            if stride == width {
                copy(destination, bytes);
            } else {
                for (row, pixels) in bytes.chunks_exact(width).enumerate() {
                    copy(destination.add(row * stride), pixels);
                }
            }
        }
    }
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binary_inverts_light_text_and_preserves_original() -> Result<()> {
        let original = RgbaImage::from_fn(19, 10, |x, _| {
            if x < 3 {
                image::Rgba([230, 230, 230, 255])
            } else {
                image::Rgba([15, 15, 15, 255])
            }
        });
        let gray = grayscale(&original);
        let lut = contrast_lut(&gray, Treatment::Binary).unwrap();
        let _apartment = Apartment::new()?;
        let bitmap = make_bitmap(
            gray.as_raw(),
            gray.dimensions(),
            BitmapPixelFormat::Gray8,
            Some(&lut),
        )?;
        let buffer = bitmap.LockBuffer(BitmapBufferAccessMode::Read)?;
        let plane = buffer.GetPlaneDescription(0)?;
        let reference = buffer.CreateReference()?;
        let access: IMemoryBufferByteAccess = reference.cast()?;
        let (mut pixels, mut capacity) = (std::ptr::null_mut(), 0);
        unsafe { access.GetBuffer(&mut pixels, &mut capacity)? };
        let (start, stride) = (
            usize::try_from(plane.StartIndex)?,
            usize::try_from(plane.Stride)?,
        );
        assert!(!pixels.is_null() && start + stride + 18 < capacity as usize);
        for row in [0, 1] {
            let offset = start + row * stride;
            unsafe {
                assert_eq!(*pixels.add(offset), 0);
                assert_eq!(*pixels.add(offset + 18), 255);
            }
        }
        assert_eq!(original[(0, 0)][0], 230);
        assert_eq!(fit(&original, 30, true).unwrap().dimensions(), (30, 16));
        Ok(())
    }
}
