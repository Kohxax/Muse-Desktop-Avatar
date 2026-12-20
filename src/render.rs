use anyhow::{Result, ensure};
use image::RgbaImage;
use std::ptr::null_mut;
use windows_sys::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    core::w,
};

pub const EDGE: i32 = 208;
pub const WIDTH: i32 = 320;
pub const TOP: i32 = 142;
pub const HEIGHT: i32 = TOP + EDGE;

pub struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    font: HFONT,
}

impl Surface {
    pub fn new() -> Result<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            ensure!(!dc.is_null(), "描画領域の作成に失敗しました");
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as _,
                biWidth: WIDTH,
                biHeight: -HEIGHT,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                anyhow::bail!("ビットマップを作成できません")
            }
            let old = SelectObject(dc, bitmap);
            let font = CreateFontW(
                -16,
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                1,
                0,
                0,
                4,
                0,
                w!("Yu Gothic UI"),
            );
            Ok(Self {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                font,
            })
        }
    }
    pub fn paint(
        &self,
        window: HWND,
        position: POINT,
        frame: &RgbaImage,
        unread: usize,
        rise: i32,
    ) -> Result<()> {
        unsafe {
            let pixels = std::slice::from_raw_parts_mut(self.bits, (WIDTH * HEIGHT) as usize);
            pixels.fill(0);
            if unread > 0 {
                let dc = self.dc;
                let x = WIDTH / 2;
                let y = TOP - 36 - rise;
                let old_font = SelectObject(dc, self.font);
                let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
                let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
                SetDCBrushColor(dc, 0x0096a2ff);
                RoundRect(dc, x - 37, y - 19, x + 37, y + 19, 38, 38);
                let points = [
                    POINT { x: x - 7, y: y + 16 },
                    POINT { x: x + 7, y: y + 16 },
                    POINT { x, y: y + 25 },
                ];
                Polygon(dc, points.as_ptr(), 3);
                SetDCBrushColor(dc, 0x00ebf8ff);
                RoundRect(dc, x - 35, y - 17, x + 35, y + 17, 34, 34);
                SetDCBrushColor(dc, 0x007e75ed);
                RoundRect(dc, x - 23, y - 8, x, y + 9, 5, 5);
                SelectObject(dc, GetStockObject(DC_PEN));
                SetDCPenColor(dc, 0x00ffffff);
                MoveToEx(dc, x - 22, y - 6, null_mut());
                LineTo(dc, x - 12, y + 1);
                LineTo(dc, x - 1, y - 6);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0x00324058);
                let count = if unread > 99 { "99+".into() } else { unread.to_string() };
                let label: Vec<u16> = count.encode_utf16().collect();
                let mut rect = RECT { left: x + 1, right: x + 31, top: y - 16, bottom: y + 16 };
                DrawTextW(dc, label.as_ptr(), label.len() as _, &mut rect,
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER);
                SelectObject(dc, old_font);
                SelectObject(dc, old_pen);
                SelectObject(dc, old_brush);
                GdiFlush();
                for px in &mut pixels[..(TOP * WIDTH) as usize] {
                    if *px != 0 {
                        *px |= 0xff000000;
                    }
                }
            }
            let offset = (((TOP - rise) * WIDTH) + (WIDTH - EDGE) / 2) as usize;
            for (row, src) in frame.rows().enumerate() {
                let start = offset + row * WIDTH as usize;
                for (out, p) in pixels[start..start + EDGE as usize].iter_mut().zip(src) {
                    let [r, g, b, a] = p.0.map(u32::from);
                    *out = (a << 24) | ((r * a / 255) << 16) | ((g * a / 255) << 8) | (b * a / 255);
                }
            }
            let blend = BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
            };
            let size = SIZE {
                cx: WIDTH,
                cy: HEIGHT,
            };
            ensure!(
                UpdateLayeredWindow(
                    window,
                    null_mut(),
                    &position,
                    &size,
                    self.dc,
                    &POINT::default(),
                    0,
                    &blend,
                    ULW_ALPHA
                ) != 0,
                "レイヤー描画に失敗しました"
            );
            Ok(())
        }
    }
    pub fn icon(&self, frame: &RgbaImage) -> HICON {
        let small = image::imageops::resize(frame, 32, 32, image::imageops::FilterType::Lanczos3);
        let mut data = Vec::new();
        for p in small.pixels() {
            let [r, g, b, a] = p.0.map(u32::from);
            data.push((a << 24) | ((r * a / 255) << 16) | ((g * a / 255) << 8) | (b * a / 255));
        }
        unsafe {
            let color = CreateBitmap(32, 32, 1, 32, data.as_ptr().cast());
            let mask = CreateBitmap(32, 32, 1, 1, [0u8; 128].as_ptr().cast());
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: 1,
                hbmMask: mask,
                hbmColor: color,
                ..Default::default()
            });
            DeleteObject(color);
            DeleteObject(mask);
            icon
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.font);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
