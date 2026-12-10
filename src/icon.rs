use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeAlternate, FontFamilyNotFound, FontStyleRegular, GdipAddPathString,
    GdipCreateBitmapFromScan0, GdipCreateFontFamilyFromName, GdipCreateHICONFromBitmap,
    GdipCreatePath, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteFontFamily,
    GdipDeleteGraphics, GdipDeletePath, GdipDeleteStringFormat, GdipDisposeImage, GdipFillPath,
    GdipFillRectangleI, GdipGetImageGraphicsContext, GdipGetPathWorldBounds,
    GdipResetWorldTransform, GdipSetPixelOffsetMode, GdipSetSmoothingMode,
    GdipStringFormatGetGenericTypographic, GdipTranslateWorldTransform, GdiplusShutdown,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpFontFamily, GpGraphics, GpPath, GpSolidFill,
    GpStringFormat, MatrixOrderPrepend, Ok as GDIP_OK, PixelFormatAlpha, PixelFormatCanonical,
    PixelFormatGDI, PixelOffsetModeHalf, RectF, SmoothingModeAntiAlias, SmoothingModeNone,
};
use windows_sys::Win32::UI::WindowsAndMessaging::HICON;

use crate::state::BarColor;
use crate::win32::to_wide;

const PIXEL_FORMAT_32BPP_ARGB: i32 =
    (10 | (32 << 8) | PixelFormatAlpha | PixelFormatGDI | PixelFormatCanonical) as i32;

static USE_FLUENT_ICONS: OnceLock<bool> = OnceLock::new();

pub struct GdiplusGuard {
    token: usize,
}

impl GdiplusGuard {
    pub fn init() -> Option<Self> {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let mut token: usize = 0;
        let status = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
        if status == GDIP_OK {
            Some(Self { token })
        } else {
            None
        }
    }
}

impl Drop for GdiplusGuard {
    fn drop(&mut self) {
        unsafe {
            GdiplusShutdown(self.token);
        }
    }
}

struct FontFamilyGuard(*mut GpFontFamily);

impl Drop for FontFamilyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GdipDeleteFontFamily(self.0);
            }
        }
    }
}

struct StringFormatGuard(*mut GpStringFormat);

impl Drop for StringFormatGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GdipDeleteStringFormat(self.0);
            }
        }
    }
}

struct PathGuard(*mut GpPath);

impl Drop for PathGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GdipDeletePath(self.0);
            }
        }
    }
}

struct BitmapGuard(*mut GpBitmap);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GdipDisposeImage(self.0.cast());
            }
        }
    }
}

struct GraphicsGuard(*mut GpGraphics);

impl Drop for GraphicsGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GdipDeleteGraphics(self.0);
            }
        }
    }
}

struct SolidBrushGuard(*mut GpSolidFill);

impl Drop for SolidBrushGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GdipDeleteBrush(self.0.cast());
            }
        }
    }
}

fn create_font_family(name: &str) -> Result<FontFamilyGuard, i32> {
    let wide = to_wide(name);
    let mut ptr: *mut GpFontFamily = ptr::null_mut();
    let status = unsafe { GdipCreateFontFamilyFromName(wide.as_ptr(), ptr::null_mut(), &mut ptr) };
    if status == GDIP_OK && !ptr.is_null() {
        Ok(FontFamilyGuard(ptr))
    } else {
        Err(status)
    }
}

fn create_icon_font_family() -> Option<FontFamilyGuard> {
    if let Some(&use_fluent) = USE_FLUENT_ICONS.get() {
        let name = if use_fluent {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        };
        return create_font_family(name).ok();
    }

    match create_font_family("Segoe Fluent Icons") {
        Ok(fam) => {
            let _ = USE_FLUENT_ICONS.set(true);
            Some(fam)
        }
        Err(code) if code == FontFamilyNotFound => {
            let _ = USE_FLUENT_ICONS.set(false);
            create_font_family("Segoe MDL2 Assets").ok()
        }
        Err(_) => None,
    }
}

fn create_generic_typographic() -> Option<StringFormatGuard> {
    let mut ptr: *mut GpStringFormat = ptr::null_mut();
    let status = unsafe { GdipStringFormatGetGenericTypographic(&mut ptr) };
    if status == GDIP_OK && !ptr.is_null() {
        Some(StringFormatGuard(ptr))
    } else {
        None
    }
}

fn create_path() -> Option<PathGuard> {
    let mut ptr: *mut GpPath = ptr::null_mut();
    let status = unsafe { GdipCreatePath(FillModeAlternate, &mut ptr) };
    if status == GDIP_OK && !ptr.is_null() {
        Some(PathGuard(ptr))
    } else {
        None
    }
}

fn create_bitmap(size: i32) -> Option<BitmapGuard> {
    let mut ptr: *mut GpBitmap = ptr::null_mut();
    let status = unsafe {
        GdipCreateBitmapFromScan0(
            size,
            size,
            0,
            PIXEL_FORMAT_32BPP_ARGB,
            ptr::null(),
            &mut ptr,
        )
    };
    if status == GDIP_OK && !ptr.is_null() {
        Some(BitmapGuard(ptr))
    } else {
        None
    }
}

fn create_graphics(bmp: *mut GpBitmap) -> Option<GraphicsGuard> {
    let mut ptr: *mut GpGraphics = ptr::null_mut();
    let status = unsafe { GdipGetImageGraphicsContext(bmp.cast(), &mut ptr) };
    if status == GDIP_OK && !ptr.is_null() {
        Some(GraphicsGuard(ptr))
    } else {
        None
    }
}

fn create_solid_brush(argb: u32) -> Option<SolidBrushGuard> {
    let mut ptr: *mut GpSolidFill = ptr::null_mut();
    let status = unsafe { GdipCreateSolidFill(argb, &mut ptr) };
    if status == GDIP_OK && !ptr.is_null() {
        Some(SolidBrushGuard(ptr))
    } else {
        None
    }
}

pub fn fit(right: f32, bottom: f32, height: f32, s: i32, h: i32) -> (bool, i32, i32) {
    let limit = (s - 2 * h) as f32;
    if height <= limit {
        (true, 0, ((limit - bottom).floor() as i32).min(0))
    } else {
        (false, ((limit - right).floor() as i32).min(0), 0)
    }
}

fn render_tray_bitmap(
    size: i32,
    glyph: char,
    percent: i32,
    bar: BarColor,
    light: bool,
) -> Option<BitmapGuard> {
    if size <= 0 {
        return None;
    }

    let h = 2.max(size / 8);
    let family = create_icon_font_family()?;
    let fmt = create_generic_typographic()?;
    let path = create_path()?;

    let mut utf16 = [0u16; 2];
    let units = glyph.encode_utf16(&mut utf16);
    let layout = RectF {
        X: 0.0,
        Y: 0.0,
        Width: 0.0,
        Height: 0.0,
    };
    if unsafe {
        GdipAddPathString(
            path.0,
            units.as_ptr(),
            units.len() as i32,
            family.0,
            FontStyleRegular,
            size as f32,
            &layout,
            fmt.0,
        )
    } != GDIP_OK
    {
        return None;
    }

    let (under, dx, dy) = if percent >= 0 {
        let mut bounds = RectF {
            X: 0.0,
            Y: 0.0,
            Width: 0.0,
            Height: 0.0,
        };
        if unsafe { GdipGetPathWorldBounds(path.0, &mut bounds, ptr::null(), ptr::null()) } != GDIP_OK {
            return None;
        }
        fit(
            bounds.X + bounds.Width,
            bounds.Y + bounds.Height,
            bounds.Height,
            size,
            h,
        )
    } else {
        (false, 0, 0)
    };

    let bmp = create_bitmap(size)?;
    {
        let g = create_graphics(bmp.0)?;
        let ink_argb = if bar == BarColor::Gray {
            0xFF80_8080
        } else if light {
            0xFF00_0000
        } else {
            0xFFFF_FFFF
        };
        let ink = create_solid_brush(ink_argb)?;
        let track = create_solid_brush(0x7880_8080)?;
        let fill = create_solid_brush(bar.argb())?;

        if unsafe { GdipSetPixelOffsetMode(g.0, PixelOffsetModeHalf) } != GDIP_OK {
            return None;
        }
        if unsafe { GdipSetSmoothingMode(g.0, SmoothingModeAntiAlias) } != GDIP_OK {
            return None;
        }
        if unsafe { GdipTranslateWorldTransform(g.0, dx as f32, dy as f32, MatrixOrderPrepend) }
            != GDIP_OK
        {
            return None;
        }
        if unsafe { GdipFillPath(g.0, ink.0.cast(), path.0) } != GDIP_OK {
            return None;
        }
        if unsafe { GdipResetWorldTransform(g.0) } != GDIP_OK {
            return None;
        }
        if unsafe { GdipSetSmoothingMode(g.0, SmoothingModeNone) } != GDIP_OK {
            return None;
        }

        if percent >= 0 {
            let level = 1.max(size * percent.min(100) / 100);
            let (tx, ty, tw, th, fx, fy, fw, fh) = if under {
                (0, size - h, size, h, 0, size - h, level, h)
            } else {
                (size - h, 0, h, size, size - h, size - level, h, level)
            };
            if unsafe { GdipFillRectangleI(g.0, track.0.cast(), tx, ty, tw, th) } != GDIP_OK {
                return None;
            }
            if unsafe { GdipFillRectangleI(g.0, fill.0.cast(), fx, fy, fw, fh) } != GDIP_OK {
                return None;
            }
        }
    }

    Some(bmp)
}

pub fn render_tray_icon(
    size: i32,
    glyph: char,
    percent: i32,
    bar: BarColor,
    light: bool,
) -> Option<HICON> {
    let bmp = render_tray_bitmap(size, glyph, percent, bar, light)?;
    let mut hicon: HICON = ptr::null_mut();
    let status = unsafe { GdipCreateHICONFromBitmap(bmp.0, &mut hicon) };
    if status == GDIP_OK && !hicon.is_null() {
        Some(hicon)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{BarColor, DeviceKind};
    use windows_sys::Win32::Graphics::GdiPlus::GdipBitmapGetPixel;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[test]
    fn fit_matches_csharp_pixel_grid_cases() {
        // Mouse glyph bounds (x=2, y=0, w=11, h=16 -> right=13, bottom=16) at 16 px, h=2
        assert_eq!(fit(13.0, 16.0, 16.0, 16, 2), (false, -1, 0));
        // Keyboard glyph bounds (x=0, y=2, w=16, h=11 -> right=16, bottom=13) at 16 px, h=2
        assert_eq!(fit(16.0, 13.0, 11.0, 16, 2), (true, 0, -1));
    }

    #[test]
    fn render_tray_icon_produces_valid_hicon() {
        let _gdip = GdiplusGuard::init().expect("GDI+ init");
        let hicon = render_tray_icon(16, DeviceKind::Mouse.glyph(), 78, BarColor::Green, false)
            .expect("render icon");
        assert!(!hicon.is_null());
        unsafe {
            assert_ne!(DestroyIcon(hicon), 0);
        }

        // Also cover keyboard (under bar), fallback (-1 percent, no bar), light theme, HiDPI, and invalid size.
        for (size, kind, pct, bar, light) in [
            (16, DeviceKind::Keyboard, 20, BarColor::Red, true),
            (24, DeviceKind::Headset, 100, BarColor::Blue, false),
            (32, DeviceKind::Bluetooth, -1, BarColor::Gray, true),
            (16, DeviceKind::Device, 0, BarColor::Gray, false),
        ] {
            let icon = render_tray_icon(size, kind.glyph(), pct, bar, light).expect("render variant");
            assert!(!icon.is_null());
            unsafe {
                assert_ne!(DestroyIcon(icon), 0);
            }
        }
        assert!(render_tray_icon(0, DeviceKind::Mouse.glyph(), 50, BarColor::Green, false).is_none());

        // Verify rendered pixel layout for side bar (mouse) and bottom bar (keyboard), and no bar (-1).
        let pixel = |bmp: &BitmapGuard, x: i32, y: i32| -> u32 {
            let mut c = 0u32;
            assert_eq!(unsafe { GdipBitmapGetPixel(bmp.0, x, y, &mut c) }, GDIP_OK);
            c
        };

        let mouse_bmp = render_tray_bitmap(16, DeviceKind::Mouse.glyph(), 50, BarColor::Green, false)
            .expect("mouse bitmap");
        // Right side bar at x=14..16, bottom half y=8..16 is green, top pixel y=0 is track (non-zero alpha)
        assert_eq!(pixel(&mouse_bmp, 15, 15), BarColor::Green.argb());
        assert_ne!(pixel(&mouse_bmp, 15, 0), BarColor::Green.argb());
        assert_ne!(pixel(&mouse_bmp, 15, 0), 0);

        let kbd_bmp = render_tray_bitmap(16, DeviceKind::Keyboard.glyph(), 25, BarColor::Red, true)
            .expect("kbd bitmap");
        // Bottom bar at y=14..16, left quarter x=0..4 is red, far right x=15 is track (non-red, non-zero)
        assert_eq!(pixel(&kbd_bmp, 0, 15), BarColor::Red.argb());
        assert_ne!(pixel(&kbd_bmp, 15, 15), BarColor::Red.argb());
        assert_ne!(pixel(&kbd_bmp, 15, 15), 0);

        let none_bmp = render_tray_bitmap(16, DeviceKind::Bluetooth.glyph(), -1, BarColor::Gray, false)
            .expect("none bitmap");
        // Bottom-right corner pixel has no battery bar drawn when percent < 0
        assert_eq!(pixel(&none_bmp, 15, 15), 0);
    }
}
