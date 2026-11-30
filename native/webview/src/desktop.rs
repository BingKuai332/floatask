#![allow(unsafe_op_in_unsafe_fn)]
use anyhow::{Result, bail};
use image::RgbaImage;
use std::{mem::size_of, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bounds {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Bounds {
    fn selection(self, a: POINT, b: POINT) -> Self {
        let left = a.x.min(b.x).clamp(self.x, self.x + self.w);
        let right = a.x.max(b.x).clamp(self.x, self.x + self.w);
        let top = a.y.min(b.y).clamp(self.y, self.y + self.h);
        let bottom = a.y.max(b.y).clamp(self.y, self.y + self.h);
        Self {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        }
    }
}

pub fn virtual_bounds() -> [i32; 4] {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    }
}

pub fn capture_region([x, y, w, h]: [i32; 4]) -> Result<RgbaImage> {
    let [left, top, width, height] = virtual_bounds();
    let end = POINT {
        x: x.checked_add(w)
            .ok_or_else(|| anyhow::anyhow!("无效选区"))?,
        y: y.checked_add(h)
            .ok_or_else(|| anyhow::anyhow!("无效选区"))?,
    };
    if w < 1 || h < 1 {
        bail!("无效选区");
    }
    let rect = Bounds {
        x: left,
        y: top,
        w: width,
        h: height,
    }
    .selection(POINT { x, y }, end);
    if rect.w < 1 || rect.h < 1 {
        bail!("选区位于桌面外");
    }
    let capture = unsafe { Desktop::capture_bounds(rect)? };
    Ok(capture.crop(rect))
}

struct Desktop {
    bounds: Bounds,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u8,
}

impl Desktop {
    #[cfg(test)]
    unsafe fn capture() -> Result<Self> {
        let bounds = Bounds {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        Self::capture_bounds(bounds)
    }

    unsafe fn capture_bounds(bounds: Bounds) -> Result<Self> {
        if bounds.w <= 0 || bounds.h <= 0 || i64::from(bounds.w) * i64::from(bounds.h) > 120_000_000
        {
            bail!("虚拟桌面尺寸超出截图范围");
        }
        let screen = GetDC(null_mut());
        if screen.is_null() {
            bail!("无法读取桌面");
        }
        let mut result = Self {
            bounds,
            dc: CreateCompatibleDC(screen),
            bitmap: null_mut(),
            old: null_mut(),
            pixels: null_mut(),
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bounds.w,
                biHeight: -bounds.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        result.bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        result.pixels = bits.cast();
        let ok = !result.dc.is_null() && !result.bitmap.is_null() && !bits.is_null() && {
            result.old = SelectObject(result.dc, result.bitmap);
            // Initialize gaps between displays to black before copying the virtual desktop.
            PatBlt(result.dc, 0, 0, bounds.w, bounds.h, BLACKNESS);
            !result.old.is_null()
                && BitBlt(
                    result.dc,
                    0,
                    0,
                    bounds.w,
                    bounds.h,
                    screen,
                    bounds.x,
                    bounds.y,
                    SRCCOPY | CAPTUREBLT,
                ) != 0
        };
        ReleaseDC(null_mut(), screen);
        if !ok {
            bail!("桌面截图失败");
        }
        GdiFlush();
        Ok(result)
    }

    fn crop(&self, rect: Bounds) -> RgbaImage {
        let stride = self.bounds.w as usize * 4;
        let y = (rect.y - self.bounds.y) as usize;
        let x = (rect.x - self.bounds.x) as usize * 4;
        let row_bytes = rect.w as usize * 4;
        let mut rgba = vec![0; row_bytes * rect.h as usize];
        for (row, output) in (y..).zip(rgba.chunks_exact_mut(row_bytes)) {
            let start = row * stride + x;
            let bgra = unsafe { std::slice::from_raw_parts(self.pixels.add(start), row_bytes) };
            for (input, output) in bgra
                .as_chunks::<4>()
                .0
                .iter()
                .zip(output.as_chunks_mut::<4>().0)
            {
                *output = [input[2], input[1], input[0], 255];
            }
        }
        RgbaImage::from_raw(rect.w as u32, rect.h as u32, rgba).unwrap()
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_null() {
                SelectObject(self.dc, self.old);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn drag_across_negative_origin_and_clamp() {
        let desktop = Bounds {
            x: -1920,
            y: -200,
            w: 4480,
            h: 1640,
        };
        let a = POINT { x: 900, y: 700 };
        let b = POINT { x: -300, y: -220 };
        let rect = Bounds {
            x: -300,
            y: -200,
            w: 1200,
            h: 900,
        };
        assert_eq!(desktop.selection(a, b), rect);
        assert_eq!(desktop.selection(b, a), rect);
    }

    #[test]
    fn crop_converts_bgra_across_rows() {
        let mut bgra = [0u8, 0, 0, 0, 1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8];
        let screen = Desktop {
            bounds: Bounds {
                x: -2,
                y: -2,
                w: 2,
                h: 2,
            },
            dc: null_mut(),
            bitmap: null_mut(),
            old: null_mut(),
            pixels: bgra.as_mut_ptr(),
        };
        let crop = screen.crop(Bounds {
            x: -1,
            w: 1,
            ..screen.bounds
        });
        assert_eq!(crop.dimensions(), (1, 2));
        assert_eq!(crop.as_raw().as_slice(), &[3, 2, 1, 255, 7, 6, 5, 255]);
    }

    #[test]
    fn region_capture_allocates_the_clamped_rectangle() -> Result<()> {
        let [x, y, _, _] = virtual_bounds();
        let image = capture_region([x - 6, y - 4, 32, 24])?;
        assert_eq!(image.dimensions(), (26, 20));
        assert!(image.pixels().all(|pixel| pixel[3] == 255));
        assert!(capture_region([x - 40, y - 40, 12, 12]).is_err());
        Ok(())
    }

    #[test]
    fn windows_ocr_reads_rendered_text() -> Result<()> {
        let languages = crate::ocr::languages()?;
        let Some((tag, _)) = languages.iter().find(|(tag, _)| tag.starts_with("en")) else {
            eprintln!("English OCR language pack unavailable");
            return Ok(());
        };
        let image = unsafe {
            let screen = Desktop::capture()?;
            let w = screen.bounds.w.min(639);
            let h = screen.bounds.h.min(140);
            PatBlt(screen.dc, 0, 0, w, h, WHITENESS);
            SetBkMode(screen.dc, TRANSPARENT as i32);
            SetTextColor(screen.dc, 0);
            let font = CreateFontW(
                -52,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                wide("Arial").as_ptr(),
            );
            let old = SelectObject(screen.dc, font);
            let label = wide("FloatAsk OCR Test");
            TextOutW(screen.dc, 22, 24, label.as_ptr(), label.len() as i32 - 1);
            SelectObject(screen.dc, old);
            DeleteObject(font);
            GdiFlush();
            screen.crop(Bounds {
                w,
                h,
                ..screen.bounds
            })
        };
        for treatment in [
            crate::ocr::Treatment::Original,
            crate::ocr::Treatment::Contrast,
            crate::ocr::Treatment::Binary,
        ] {
            let text = crate::ocr::recognize(&image, tag, treatment, true)?;
            assert!(text.contains("OCR Test"), "{treatment:?}: {text}");
        }
        Ok(())
    }
}
