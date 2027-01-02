//! MuMu-style dark compact title bar, HUD, toast, popup menu, and keymapping overlay rendered
//! with GDI into an offscreen BGRA DIB and uploaded as a D3D11 alpha-blended overlay texture.

#![cfg(windows)]
#![allow(unsafe_op_in_unsafe_fn)]

use iscrcpy_core::input_map::{ResolvedBinding, ResolvedKeymap};
use iscrcpy_core::t;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, HDC,
    HGDIOBJ,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, Ellipse, FW_NORMAL, FillRect, GetTextExtentPoint32W,
    LineTo, MoveToEx, OUT_DEFAULT_PRECIS, PS_SOLID, RGBQUAD, RoundRect, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::w;

// ---- palette (MuMu-inspired dark graphite) ----
fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}
const C_BAR: (u8, u8, u8) = (21, 23, 29);
const C_BAR_LINE: (u8, u8, u8) = (40, 45, 58);
const C_PANEL: (u8, u8, u8) = (28, 31, 40);
const C_PANEL_BORDER: (u8, u8, u8) = (56, 63, 80);
const C_HOVER: (u8, u8, u8) = (48, 54, 70);
const C_ACTIVE_TAB: (u8, u8, u8) = (40, 47, 63);
const C_TAB: (u8, u8, u8) = (26, 29, 37);
const C_TEXT: (u8, u8, u8) = (234, 238, 246);
const C_TEXT_DIM: (u8, u8, u8) = (148, 156, 174);
const C_ACCENT: (u8, u8, u8) = (92, 184, 255);
const C_GREEN: (u8, u8, u8) = (74, 222, 128);
const C_RED: (u8, u8, u8) = (248, 113, 113);
const C_AMBER: (u8, u8, u8) = (251, 191, 36);

#[derive(Debug, Clone)]
pub struct TabBadge {
    pub title: String,
    pub online: bool,
    pub recording: bool,
    pub audio_muted: bool,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    OneToOne,
    Borderless,
    Hud,
    KeymapOverlay,
    MacroRecord,
    MacroReplay,
    VolumeUp,
    VolumeDown,
    NotificationCenter,
    LockScreen,
    Rotate,
    Reconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Tab(usize),
    Sync,
    Mute,
    Screenshot,
    Record,
    KeymapToggle,
    More,
    Minimize,
    Maximize,
    Close,
    MenuItem(MenuAction),
}

#[derive(Debug, Clone, Copy)]
pub struct HitRegion {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub action: Action,
}

impl HitRegion {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

pub struct OverlayModel<'a> {
    pub client_w: u32,
    pub client_h: u32,
    pub dpi: f32,
    pub tabs: &'a [TabBadge],
    pub active_tab: usize,
    pub titlebar_visible: bool,
    pub borderless: bool,
    pub maximized: bool,
    pub hud_text: String,
    pub show_hud: bool,
    pub status_banner: Option<String>,
    pub audio_active: bool,
    pub audio_muted: bool,
    pub recorder_active: bool,
    pub recorder_text: String,
    pub sync_control: bool,
    pub keymap_enabled: bool,
    pub keymap_overlay_visible: bool,
    pub has_keymap: bool,
    pub more_menu_open: bool,
    pub hover: Option<Action>,
    pub toast: Option<String>,
    pub macro_recording: bool,
    pub one_to_one: bool,
    pub viewport: (f32, f32, f32, f32),
    pub keymap: Option<&'a ResolvedKeymap>,
    pub keymap_opacity: f32,
}

pub struct OverlayFrame<'a> {
    pub pixels: &'a [u8],
    pub hits: Vec<HitRegion>,
}

struct Fonts {
    ui: windows::Win32::Graphics::Gdi::HFONT,
    small: windows::Win32::Graphics::Gdi::HFONT,
    bold: windows::Win32::Graphics::Gdi::HFONT,
    icon: windows::Win32::Graphics::Gdi::HFONT,
    icon_small: windows::Win32::Graphics::Gdi::HFONT,
}

pub struct OverlayRenderer {
    dc: Option<HDC>,
    bitmap: Option<windows::Win32::Graphics::Gdi::HBITMAP>,
    old_obj: Option<HGDIOBJ>,
    bits: *mut u8,
    width: u32,
    height: u32,
    out: Vec<u8>,
}

impl OverlayRenderer {
    pub fn new() -> Self {
        Self {
            dc: None,
            bitmap: None,
            old_obj: None,
            bits: std::ptr::null_mut(),
            width: 0,
            height: 0,
            out: Vec::new(),
        }
    }

    fn destroy_surface(&mut self) {
        unsafe {
            if let Some(bitmap) = self.bitmap.take() {
                if let Some(dc) = self.dc {
                    if let Some(old) = self.old_obj.take() {
                        SelectObject(dc, old);
                    }
                }
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
            if let Some(dc) = self.dc.take() {
                let _ = DeleteDC(dc);
            }
            self.bits = std::ptr::null_mut();
        }
    }

    fn ensure_surface(&mut self, width: u32, height: u32) -> Result<(), String> {
        if self.dc.is_some() && self.width == width && self.height == height {
            return Ok(());
        }
        self.destroy_surface();
        if width == 0 || height == 0 {
            return Err("overlay size is zero".into());
        }
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.0.is_null() {
                return Err(t!("CreateCompatibleDC 失败"));
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: width * height * 4,
                    ..Default::default()
                },
                bmiColors: [RGBQUAD::default()],
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| t!("CreateDIBSection 失败: {}", e))?;
            if bits.is_null() {
                let _ = DeleteDC(dc);
                return Err(t!("CreateDIBSection 返回空指针"));
            }
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            self.dc = Some(dc);
            self.bitmap = Some(bitmap);
            self.old_obj = Some(old);
            self.bits = bits as *mut u8;
            self.width = width;
            self.height = height;
            self.out.resize((width * height * 4) as usize, 0);
        }
        Ok(())
    }

    pub fn draw(&mut self, model: &OverlayModel) -> Result<OverlayFrame<'_>, String> {
        self.ensure_surface(model.client_w, model.client_h)?;
        let dc = self.dc.ok_or("overlay DC missing")?;
        let w = self.width as i32;
        let h = self.height as i32;
        let s = model.dpi.clamp(0.75, 3.0);
        let mut hits: Vec<HitRegion> = Vec::new();
        let mut used_fonts: Vec<windows::Win32::Graphics::Gdi::HGDIOBJ> = Vec::new();
        let fonts = create_fonts(s, &mut used_fonts);

        // ---------- Layer A: opaque UI chrome (color-key black = transparent) ----------
        unsafe {
            std::ptr::write_bytes(self.bits, 0, (self.width * self.height * 4) as usize);
            SetBkMode(dc, TRANSPARENT);
            let mut old_font = HGDIOBJ::default();
            if let Some(f) = fonts.as_ref() {
                old_font = SelectObject(dc, HGDIOBJ(f.ui.0));
            }

            if model.titlebar_visible {
                let tbh = (36.0 * s).round() as i32;
                fill_rect(dc, 0, 0, w, tbh, C_BAR);
                fill_rect(dc, 0, tbh - 1, w, 1, C_BAR_LINE);
                self.draw_titlebar(
                    dc,
                    model,
                    &fonts,
                    s,
                    tbh,
                    w,
                    &mut hits,
                );
            }

            if let Some(banner) = &model.status_banner {
                if let Some(f) = fonts.as_ref() {
                    SelectObject(dc, HGDIOBJ(f.small.0));
                }
                let tw = text_width(dc, banner, s);
                let pw = (tw as f32 + 28.0 * s).round() as i32;
                let ph = (26.0 * s).round() as i32;
                let px = (w - pw) / 2;
                let py = if model.titlebar_visible {
                    (36.0 * s).round() as i32 + (10.0 * s) as i32
                } else {
                    (12.0 * s) as i32
                };
                rounded_rect(dc, px, py, pw, ph, (13.0 * s) as i32, C_PANEL, C_AMBER);
                draw_text(
                    dc,
                    banner,
                    px + (14.0 * s) as i32,
                    py,
                    pw - (28.0 * s) as i32,
                    ph,
                    C_AMBER,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            if model.show_hud && !model.hud_text.is_empty() {
                if let Some(f) = fonts.as_ref() {
                    SelectObject(dc, HGDIOBJ(f.small.0));
                }
                let tw = text_width(dc, &model.hud_text, s);
                let ph = (24.0 * s).round() as i32;
                let vp_x = model.viewport.0 as i32;
                let vp_w = (model.viewport.2 as i32).max(80);
                let max_pw = (((vp_w as f32) * 0.58) as i32)
                    .min(w - (16.0 * s) as i32)
                    .max((120.0 * s) as i32)
                    .min((w - (16.0 * s) as i32).max((60.0 * s) as i32));
                let pw = ((tw as f32 + 22.0 * s).round() as i32).min(max_pw);
                let px = (vp_x + (vp_w - pw) / 2)
                    .max((8.0 * s) as i32)
                    .min((w - pw - (8.0 * s) as i32).max((8.0 * s) as i32));
                let bar_h = if model.titlebar_visible {
                    (36.0 * s).round() as i32
                } else {
                    0
                };
                let py = bar_h + (6.0 * s).round() as i32;
                rounded_rect(dc, px, py, pw, ph, (12.0 * s) as i32, C_PANEL, C_PANEL_BORDER);
                draw_text(
                    dc,
                    &model.hud_text,
                    px + (11.0 * s) as i32,
                    py,
                    (pw - (22.0 * s) as i32).max(1),
                    ph,
                    C_TEXT,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }

            if let Some(toast) = &model.toast {
                if let Some(f) = fonts.as_ref() {
                    SelectObject(dc, HGDIOBJ(f.ui.0));
                }
                let tw = text_width(dc, toast, s);
                let desired_pw = (tw as f32 + 34.0 * s).round() as i32;
                let max_pw = (w - (24.0 * s) as i32).max((120.0 * s) as i32);
                let pw = desired_pw.min(max_pw);
                let ph = (32.0 * s).round() as i32;
                let px = ((w - pw) / 2).max((4.0 * s) as i32);
                let py = h - ph - (48.0 * s) as i32;
                rounded_rect(dc, px, py, pw, ph, (16.0 * s) as i32, C_PANEL, C_ACCENT);
                if desired_pw <= max_pw {
                    draw_text(
                        dc,
                        toast,
                        px,
                        py,
                        pw,
                        ph,
                        C_TEXT,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                } else {
                    draw_text(
                        dc,
                        toast,
                        px + (16.0 * s) as i32,
                        py,
                        (pw - (32.0 * s) as i32).max(1),
                        ph,
                        C_TEXT,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
            }

            // Hover tooltips for the icon-only quick actions in the title bar.
            if !model.more_menu_open {
                if let Some(action) = model.hover {
                    if let Some(label) = action_tooltip(action) {
                        if let Some(hit) = hits.iter().find(|h| h.action == action).copied() {
                            if let Some(f) = fonts.as_ref() {
                                SelectObject(dc, HGDIOBJ(f.small.0));
                            }
                            let tw = text_width(dc, &label, s);
                            let pw = (tw as f32 + 20.0 * s).round() as i32;
                            let ph = (24.0 * s).round() as i32;
                            let tx = (hit.x + (hit.w - pw) / 2)
                                .clamp((4.0 * s) as i32, (w - pw - (4.0 * s) as i32).max(0));
                            let ty = if model.titlebar_visible {
                                (36.0 * s).round() as i32 + (6.0 * s) as i32
                            } else {
                                (6.0 * s) as i32
                            };
                            rounded_rect(
                                dc,
                                tx,
                                ty,
                                pw,
                                ph,
                                (6.0 * s) as i32,
                                C_PANEL,
                                C_PANEL_BORDER,
                            );
                            draw_text(
                                dc,
                                &label,
                                tx,
                                ty,
                                pw,
                                ph,
                                C_TEXT,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                            );
                        }
                    }
                }
            }

            // The popup menu is the topmost layer of the UI chrome.
            if model.more_menu_open && model.titlebar_visible {
                self.draw_more_menu(dc, model, &fonts, s, w, &mut hits);
            }

            if let Some(f) = fonts.as_ref() {
                SelectObject(dc, old_font);
                let _ = f;
            }
        }

        // Copy Layer A pixels into out and derive straight alpha (non-black => opaque).
        unsafe {
            let src = std::slice::from_raw_parts(self.bits, (self.width * self.height * 4) as usize);
            self.out.copy_from_slice(src);
        }
        for px in self.out.chunks_exact_mut(4) {
            let lit = px[0] | px[1] | px[2];
            px[3] = if lit != 0 { 255 } else { 0 };
        }

        // ---------- Layer B: semi-transparent keymap overlay ----------
        let draw_keymap = model.keymap_overlay_visible
            && model.keymap_enabled
            && model.has_keymap
            && model.keymap.is_some()
            && !model.borderless
            && model.viewport.2 > 8.0
            && model.viewport.3 > 8.0;
        if draw_keymap {
            let opacity = (model.keymap_opacity * if model.keymap_enabled { 1.0 } else { 0.45 })
                .clamp(0.0, 1.0);
            // B1: dark label backdrops encoded in the red channel.
            unsafe {
                std::ptr::write_bytes(self.bits, 0, (self.width * self.height * 4) as usize);
                SetBkMode(dc, TRANSPARENT);
                if let Some(f) = fonts.as_ref() {
                    SelectObject(dc, HGDIOBJ(f.small.0));
                }
                self.draw_keymap_backdrops(dc, model, s);
            }
            {
                let src = unsafe {
                    std::slice::from_raw_parts(self.bits, (self.width * self.height * 4) as usize)
                };
                for (i, px) in self.out.chunks_exact_mut(4).enumerate() {
                    let o = i * 4;
                    let cov = src[o + 2] as f32 / 255.0;
                    if cov <= 0.01 {
                        continue;
                    }
                    let a = (cov * opacity).clamp(0.0, 1.0);
                    let dst_a = px[3] as f32 / 255.0;
                    let out_a = a + dst_a * (1.0 - a);
                    if out_a <= 0.001 {
                        continue;
                    }
                    let blend = |dst: u8, color: f32| -> u8 {
                        ((color * a + dst as f32 * dst_a * (1.0 - a)) / out_a)
                            .round()
                            .clamp(0.0, 255.0) as u8
                    };
                    px[0] = blend(px[0], 16.0);
                    px[1] = blend(px[1], 19.0);
                    px[2] = blend(px[2], 27.0);
                    px[3] = (out_a * 255.0).round() as u8;
                }
            }
            // B2: light rings/crosses/dots/labels encoded as a white coverage mask.
            unsafe {
                std::ptr::write_bytes(self.bits, 0, (self.width * self.height * 4) as usize);
                SetBkMode(dc, TRANSPARENT);
                if let Some(f) = fonts.as_ref() {
                    SelectObject(dc, HGDIOBJ(f.small.0));
                }
                self.draw_keymap_layer(dc, model, s);
            }
            // Merge white coverage mask into `out` using a cool accent tint.
            let src = unsafe {
                std::slice::from_raw_parts(self.bits, (self.width * self.height * 4) as usize)
            };
            for (i, px) in self.out.chunks_exact_mut(4).enumerate() {
                let o = i * 4;
                let b = src[o] as u32;
                let g = src[o + 1] as u32;
                let r = src[o + 2] as u32;
                let luma = (r.max(g).max(b).min(255) as f32 / 255.0).powf(0.72);
                if luma <= 0.01 {
                    continue;
                }
                let a = (luma * opacity).clamp(0.0, 1.0);
                if px[3] == 0 {
                    // cool white-blue tint
                    px[0] = 255;
                    px[1] = 230;
                    px[2] = 210;
                    px[3] = (a * 255.0).round() as u8;
                } else {
                    let inv = 1.0 - a;
                    px[0] = ((px[0] as f32) * inv + 255.0 * a).round() as u8;
                    px[1] = ((px[1] as f32) * inv + 230.0 * a).round() as u8;
                    px[2] = ((px[2] as f32) * inv + 210.0 * a).round() as u8;
                }
            }
        }

        // Release GDI objects created for this draw.
        unsafe {
            if let Some(f) = fonts {
                SelectObject(dc, HGDIOBJ(f.ui.0));
            }
            for obj in used_fonts {
                let _ = DeleteObject(obj);
            }
        }

        Ok(OverlayFrame {
            pixels: &self.out,
            hits,
        })
    }

    fn draw_titlebar(
        &self,
        dc: HDC,
        model: &OverlayModel,
        fonts: &Option<Fonts>,
        s: f32,
        tbh: i32,
        w: i32,
        hits: &mut Vec<HitRegion>,
    ) {
        let (Some(fonts), Some(_)) = (fonts.as_ref(), Some(())) else {
            return;
        };
        unsafe {
            // --- Left: device tabs ---
            let mut x = (8.0 * s) as i32;
            let tab_h = tbh - (8.0 * s) as i32;
            let tab_y = (4.0 * s) as i32;
            let gap = (2.0 * s).max(1.0) as i32;
            let btn_w = if w < (560.0 * s) as i32 {
                (28.0 * s).round() as i32
            } else {
                (32.0 * s).round() as i32
            };
            // Width reserved by the right-side quick actions and window buttons.
            let right_reserve = (14.0 * s) as i32 + 9 * btn_w + 8 * gap;
            let tabs_right_edge = w - right_reserve - (2.0 * s) as i32;
            let max_tab_w = ((190.0 * s) as i32).min(tabs_right_edge - x);
            SelectObject(dc, HGDIOBJ(fonts.ui.0));
            for (idx, tab) in model.tabs.iter().enumerate() {
                let is_active = idx == model.active_tab;
                SelectObject(
                    dc,
                    HGDIOBJ(if is_active { fonts.bold.0 } else { fonts.ui.0 }),
                );
                let title_w = text_width(dc, &tab.title, s);
                let remaining = tabs_right_edge - x;
                if remaining < (48.0 * s) as i32 || max_tab_w < (48.0 * s) as i32 {
                    break;
                }
                let desired = (title_w as f32 + 44.0 * s).round() as i32;
                let min_w = (96.0 * s) as i32;
                let tw = desired.clamp(min_w, (190.0 * s) as i32).min(remaining);
                if tw < (48.0 * s) as i32 {
                    break;
                }
                let is_hover = model.hover == Some(Action::Tab(idx));
                let bg = if is_active {
                    C_ACTIVE_TAB
                } else if is_hover {
                    C_HOVER
                } else {
                    C_TAB
                };
                rounded_rect(dc, x, tab_y, tw, tab_h, (8.0 * s) as i32, bg, bg);
                // status dot
                let dot_r = (4.0 * s).max(2.0) as i32;
                let dot_cx = x + (14.0 * s) as i32;
                let dot_cy = tab_y + tab_h / 2;
                fill_circle(
                    dc,
                    dot_cx,
                    dot_cy,
                    dot_r,
                    if tab.online { C_GREEN } else { C_RED },
                );
                // title text
                let text_x = x + (25.0 * s) as i32;
                let mut avail = tw - (32.0 * s) as i32;
                if tab.recording {
                    fill_circle(
                        dc,
                        x + tw - (14.0 * s) as i32,
                        dot_cy,
                        dot_r,
                        C_RED,
                    );
                    avail -= (12.0 * s) as i32;
                } else if tab.has_audio && tab.audio_muted {
                    fill_circle(
                        dc,
                        x + tw - (14.0 * s) as i32,
                        dot_cy,
                        dot_r,
                        C_TEXT_DIM,
                    );
                    avail -= (12.0 * s) as i32;
                }
                draw_text(
                    dc,
                    &tab.title,
                    text_x,
                    tab_y,
                    avail,
                    tab_h,
                    if is_active { C_TEXT } else { C_TEXT_DIM },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                if is_active {
                    fill_rect(dc, x + (10.0 * s) as i32, tbh - (2.0 * s) as i32, tw - (20.0 * s) as i32, (2.0 * s).max(1.0) as i32, C_ACCENT);
                }
                hits.push(HitRegion {
                    x,
                    y: tab_y,
                    w: tw,
                    h: tab_h,
                    action: Action::Tab(idx),
                });
                x += tw + (5.0 * s) as i32;
            }

            // --- Right: window buttons + quick actions ---
            let btn_h = (26.0 * s).round() as i32;
            let btn_y = (tbh - btn_h) / 2;
            let mut rx = w - (6.0 * s) as i32;
            let place = |rx: &mut i32| -> i32 {
                *rx -= btn_w;
                let bx = *rx;
                *rx -= gap;
                bx
            };

            // window controls
            let close_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                close_x,
                btn_y,
                btn_w,
                btn_h,
                "\u{E8BB}",
                if model.hover == Some(Action::Close) {
                    Some((C_RED, (255, 255, 255)))
                } else {
                    None
                },
                C_TEXT,
            );
            hits.push(HitRegion {
                x: close_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Close,
            });
            let max_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                max_x,
                btn_y,
                btn_w,
                btn_h,
                if model.maximized { "\u{E923}" } else { "\u{E922}" },
                if model.hover == Some(Action::Maximize) {
                    Some((C_HOVER, C_TEXT))
                } else {
                    None
                },
                C_TEXT,
            );
            hits.push(HitRegion {
                x: max_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Maximize,
            });
            let min_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                min_x,
                btn_y,
                btn_w,
                btn_h,
                "\u{E921}",
                if model.hover == Some(Action::Minimize) {
                    Some((C_HOVER, C_TEXT))
                } else {
                    None
                },
                C_TEXT,
            );
            hits.push(HitRegion {
                x: min_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Minimize,
            });
            // separator
            fill_rect(
                dc,
                rx - (2.0 * s) as i32,
                (10.0 * s) as i32,
                (1.0 * s).max(1.0) as i32,
                tbh - (20.0 * s) as i32,
                C_BAR_LINE,
            );
            rx -= (8.0 * s) as i32;

            // more menu
            let more_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                more_x,
                btn_y,
                btn_w,
                btn_h,
                "\u{E712}",
                if model.hover == Some(Action::More) || model.more_menu_open {
                    Some((C_HOVER, C_TEXT))
                } else {
                    None
                },
                C_TEXT,
            );
            hits.push(HitRegion {
                x: more_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::More,
            });

            // keymap toggle
            let km_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                km_x,
                btn_y,
                btn_w,
                btn_h,
                "\u{E765}",
                if model.hover == Some(Action::KeymapToggle) {
                    Some((C_HOVER, C_TEXT))
                } else {
                    None
                },
                if model.keymap_enabled { C_ACCENT } else { C_TEXT_DIM },
            );
            hits.push(HitRegion {
                x: km_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::KeymapToggle,
            });

            // record toggle
            let rec_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                rec_x,
                btn_y,
                btn_w,
                btn_h,
                if model.recorder_active { "\u{E71A}" } else { "\u{E7C8}" },
                if model.hover == Some(Action::Record) {
                    Some((C_HOVER, C_TEXT))
                } else if model.recorder_active {
                    Some(((120, 26, 30), C_RED))
                } else {
                    None
                },
                if model.recorder_active { C_RED } else { C_TEXT },
            );
            hits.push(HitRegion {
                x: rec_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Record,
            });

            // screenshot
            let shot_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                shot_x,
                btn_y,
                btn_w,
                btn_h,
                "\u{E722}",
                if model.hover == Some(Action::Screenshot) {
                    Some((C_HOVER, C_TEXT))
                } else {
                    None
                },
                C_TEXT,
            );
            hits.push(HitRegion {
                x: shot_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Screenshot,
            });

            // mute
            let mute_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                mute_x,
                btn_y,
                btn_w,
                btn_h,
                if !model.audio_active || model.audio_muted {
                    "\u{E74F}"
                } else {
                    "\u{E767}"
                },
                if model.hover == Some(Action::Mute) {
                    Some((C_HOVER, C_TEXT))
                } else {
                    None
                },
                if !model.audio_active {
                    C_TEXT_DIM
                } else if model.audio_muted {
                    C_AMBER
                } else {
                    C_TEXT
                },
            );
            hits.push(HitRegion {
                x: mute_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Mute,
            });

            // sync multi-device control
            let sync_x = place(&mut rx);
            draw_icon_button(
                dc,
                fonts,
                s,
                sync_x,
                btn_y,
                btn_w,
                btn_h,
                "\u{E8B9}",
                if model.hover == Some(Action::Sync) {
                    Some((C_HOVER, C_TEXT))
                } else if model.sync_control {
                    Some(((30, 62, 88), C_ACCENT))
                } else {
                    None
                },
                if model.sync_control { C_ACCENT } else { C_TEXT_DIM },
            );
            hits.push(HitRegion {
                x: sync_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                action: Action::Sync,
            });

            // recording badge text left of quick actions if recording
            if model.recorder_active && !model.recorder_text.is_empty() {
                SelectObject(dc, HGDIOBJ(fonts.small.0));
                let tw = text_width(dc, &model.recorder_text, s);
                let px = sync_x - tw - (16.0 * s) as i32;
                if px > x + (40.0 * s) as i32 {
                    draw_text(
                        dc,
                        &model.recorder_text,
                        px,
                        btn_y,
                        tw + 4,
                        btn_h,
                        C_RED,
                        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }
        }
    }

    fn draw_more_menu(
        &self,
        dc: HDC,
        model: &OverlayModel,
        fonts: &Option<Fonts>,
        s: f32,
        w: i32,
        hits: &mut Vec<HitRegion>,
    ) {
        let Some(fonts) = fonts.as_ref() else {
            return;
        };
        unsafe {
            let menu_w = (228.0 * s).round() as i32;
            let row_h = (30.0 * s).round() as i32;
            let pad = (6.0 * s).round() as i32;
            let x = w - menu_w - (8.0 * s) as i32;
            let y = (36.0 * s).round() as i32 + (6.0 * s) as i32;
            let items: Vec<(&str, String, MenuAction, bool)> = vec![
                ("1:1", t!("1:1 原始像素"), MenuAction::OneToOne, model.one_to_one),
                ("框", t!("纯净无边框模式"), MenuAction::Borderless, model.borderless),
                ("\u{E9D9}", t!("状态 HUD"), MenuAction::Hud, model.show_hud),
                ("\u{E765}", t!("键位叠加层"), MenuAction::KeymapOverlay, model.keymap_overlay_visible),
                ("\u{E7C8}", if model.macro_recording { t!("停止宏录制") } else { t!("开始宏录制") }, MenuAction::MacroRecord, model.macro_recording),
                ("\u{E768}", t!("回放上次宏"), MenuAction::MacroReplay, false),
                ("\u{E767}", t!("音量 +"), MenuAction::VolumeUp, false),
                ("\u{E993}", t!("音量 -"), MenuAction::VolumeDown, false),
                ("\u{E7E7}", t!("通知中心"), MenuAction::NotificationCenter, false),
                ("\u{E72E}", t!("锁屏"), MenuAction::LockScreen, false),
                ("\u{E7AD}", t!("旋转屏幕"), MenuAction::Rotate, false),
                ("\u{E895}", t!("立即重连"), MenuAction::Reconnect, false),
            ];
            let menu_h = row_h * items.len() as i32 + pad * 2;
            rounded_rect(dc, x, y, menu_w, menu_h, (10.0 * s) as i32, C_PANEL, C_PANEL_BORDER);
            for (i, (icon, label, action, checked)) in items.iter().enumerate() {
                let ry = y + pad + i as i32 * row_h;
                let hovered = model.hover == Some(Action::MenuItem(*action));
                if hovered {
                    rounded_rect(
                        dc,
                        x + (3.0 * s) as i32,
                        ry,
                        menu_w - (6.0 * s) as i32,
                        row_h - (2.0 * s) as i32,
                        (6.0 * s) as i32,
                        C_HOVER,
                        C_HOVER,
                    );
                }
                if *icon == "1:1" || *icon == "框" {
                    SelectObject(dc, HGDIOBJ(fonts.ui.0));
                    draw_text(
                        dc,
                        icon,
                        x + (8.0 * s) as i32,
                        ry,
                        (30.0 * s) as i32,
                        row_h,
                        if *checked { C_ACCENT } else { C_TEXT_DIM },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                } else {
                    SelectObject(dc, HGDIOBJ(fonts.icon_small.0));
                    draw_text(
                        dc,
                        icon,
                        x + (12.0 * s) as i32,
                        ry,
                        (22.0 * s) as i32,
                        row_h,
                        if *checked { C_ACCENT } else { C_TEXT_DIM },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
                SelectObject(dc, HGDIOBJ(fonts.ui.0));
                draw_text(
                    dc,
                    label,
                    x + (40.0 * s) as i32,
                    ry,
                    menu_w - (62.0 * s) as i32,
                    row_h,
                    C_TEXT,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                if *checked {
                    SelectObject(dc, HGDIOBJ(fonts.icon_small.0));
                    draw_text(
                        dc,
                        "\u{E73E}",
                        x + menu_w - (26.0 * s) as i32,
                        ry,
                        (18.0 * s) as i32,
                        row_h,
                        C_ACCENT,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
                hits.push(HitRegion {
                    x: x + (3.0 * s) as i32,
                    y: ry,
                    w: menu_w - (6.0 * s) as i32,
                    h: row_h,
                    action: Action::MenuItem(*action),
                });
            }
        }
    }

    fn draw_keymap_layer(&self, dc: HDC, model: &OverlayModel, s: f32) {
        let Some(km) = model.keymap else {
            return;
        };
        let (vx, vy, vw, vh) = model.viewport;
        let k = keymap_scale(model);
        unsafe {
            let ring_pen = CreatePen(
                PS_SOLID,
                (3.2 * s * k).max(2.0) as i32,
                rgb(255, 255, 255),
            );
            let cross_pen = CreatePen(
                PS_SOLID,
                (1.2 * s * k).max(1.0) as i32,
                rgb(200, 205, 214),
            );
            let fill_brush = CreateSolidBrush(rgb(40, 44, 54));
            let null_pen = windows::Win32::Graphics::Gdi::HPEN::default();
            let old_pen = SelectObject(dc, HGDIOBJ(ring_pen.0));
            let old_brush = SelectObject(dc, HGDIOBJ(fill_brush.0));
            let _ = &null_pen;

            for binding in &km.bindings {
                match binding {
                    ResolvedBinding::Tap { x, y, .. } | ResolvedBinding::Hold { x, y, .. } => {
                        let cx = (vx + x * vw).round() as i32;
                        let cy = (vy + y * vh).round() as i32;
                        let r = ((24.0 * s * k).round() as i32).max((12.0 * s) as i32);
                        let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
                        fill_circle(
                            dc,
                            cx,
                            cy,
                            ((5.0 * s * k).max(2.0)) as i32,
                            (255, 255, 255),
                        );
                    }
                    ResolvedBinding::Stick { center, radius, .. } => {
                        let cx = (vx + center[0] * vw).round() as i32;
                        let cy = (vy + center[1] * vh).round() as i32;
                        let r = ((*radius) * vw.min(vh)).round().max(20.0 * s) as i32;
                        let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
                        SelectObject(dc, HGDIOBJ(cross_pen.0));
                        let _ = MoveToEx(dc, cx - r, cy, None);
                        let _ = LineTo(dc, cx + r, cy);
                        let _ = MoveToEx(dc, cx, cy - r, None);
                        let _ = LineTo(dc, cx, cy + r);
                        SelectObject(dc, HGDIOBJ(ring_pen.0));
                        fill_circle(
                            dc,
                            cx,
                            cy,
                            ((6.0 * s * k).max(2.0)) as i32,
                            (255, 255, 255),
                        );
                    }
                    ResolvedBinding::Look { x, y, .. } => {
                        let cx = (vx + x * vw).round() as i32;
                        let cy = (vy + y * vh).round() as i32;
                        let r = ((26.0 * s * k).round() as i32).max((13.0 * s) as i32);
                        let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
                        SelectObject(dc, HGDIOBJ(cross_pen.0));
                        let arm = ((8.0 * s * k).max(4.0)) as i32;
                        let _ = MoveToEx(dc, cx - r - arm, cy, None);
                        let _ = LineTo(dc, cx - r / 2, cy);
                        let _ = MoveToEx(dc, cx + r / 2, cy, None);
                        let _ = LineTo(dc, cx + r + arm, cy);
                        let _ = MoveToEx(dc, cx, cy - r - arm, None);
                        let _ = LineTo(dc, cx, cy - r / 2);
                        let _ = MoveToEx(dc, cx, cy + r / 2, None);
                        let _ = LineTo(dc, cx, cy + r + arm);
                        SelectObject(dc, HGDIOBJ(ring_pen.0));
                    }
                }
            }
            for (lx, ly, lw, lh, text) in keymap_label_layout(dc, model, s) {
                draw_text(
                    dc,
                    &text,
                    lx,
                    ly,
                    lw,
                    lh,
                    (255, 255, 255),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            let _ = DeleteObject(HGDIOBJ(ring_pen.0));
            let _ = DeleteObject(HGDIOBJ(cross_pen.0));
            let _ = DeleteObject(HGDIOBJ(fill_brush.0));
        }
    }

    fn draw_keymap_backdrops(&self, dc: HDC, model: &OverlayModel, s: f32) {
        for (x, y, w, h, _) in keymap_label_layout(dc, model, s) {
            unsafe {
                rounded_rect(
                    dc,
                    x,
                    y,
                    w,
                    h,
                    (5.0 * s).round() as i32,
                    (255, 0, 0),
                    (255, 0, 0),
                );
            }
        }
    }
}

impl Drop for OverlayRenderer {
    fn drop(&mut self) {
        self.destroy_surface();
    }
}

fn create_fonts(
    scale: f32,
    used: &mut Vec<HGDIOBJ>,
) -> Option<Fonts> {
    unsafe {
        let mk = |px: f32, weight: i32, family: windows::core::PCWSTR| {
            CreateFontW(
                -(px * scale).round() as i32,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                family,
            )
        };
        let ui = mk(13.5, FW_NORMAL.0 as i32, w!("Microsoft YaHei UI"));
        let small = mk(11.5, FW_NORMAL.0 as i32, w!("Microsoft YaHei UI"));
        let bold = mk(13.5, 600, w!("Microsoft YaHei UI"));
        let icon = mk(15.0, FW_NORMAL.0 as i32, w!("Segoe MDL2 Assets"));
        let icon_small = mk(13.0, FW_NORMAL.0 as i32, w!("Segoe MDL2 Assets"));
        for f in [&ui, &small, &bold, &icon, &icon_small] {
            if f.0.is_null() {
                return None;
            }
            used.push(HGDIOBJ(f.0));
        }
        Some(Fonts {
            ui,
            small,
            bold,
            icon,
            icon_small,
        })
    }
}

unsafe fn fill_rect(dc: HDC, x: i32, y: i32, w: i32, h: i32, color: (u8, u8, u8)) {
    if w <= 0 || h <= 0 {
        return;
    }
    let brush = CreateSolidBrush(rgb(color.0, color.1, color.2));
    let rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    FillRect(dc, &rect, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn fill_circle(dc: HDC, cx: i32, cy: i32, r: i32, color: (u8, u8, u8)) {
    let brush = CreateSolidBrush(rgb(color.0, color.1, color.2));
    let pen = CreatePen(PS_SOLID, 1, rgb(color.0, color.1, color.2));
    let old_b = SelectObject(dc, HGDIOBJ(brush.0));
    let old_p = SelectObject(dc, HGDIOBJ(pen.0));
    let _ = Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
    SelectObject(dc, old_b);
    SelectObject(dc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn rounded_rect(
    dc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    fill: (u8, u8, u8),
    border: (u8, u8, u8),
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let brush = CreateSolidBrush(rgb(fill.0, fill.1, fill.2));
    let pen = CreatePen(PS_SOLID, 1, rgb(border.0, border.1, border.2));
    let old_b = SelectObject(dc, HGDIOBJ(brush.0));
    let old_p = SelectObject(dc, HGDIOBJ(pen.0));
    let _ = RoundRect(dc, x, y, x + w, y + h, radius * 2, radius * 2);
    SelectObject(dc, old_b);
    SelectObject(dc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn text_width(dc: HDC, text: &str, _scale: f32) -> i32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    if wide.is_empty() {
        return 0;
    }
    let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
    size.cx
}

unsafe fn draw_text(
    dc: HDC,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: (u8, u8, u8),
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    if w <= 0 || h <= 0 || text.is_empty() {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    SetTextColor(dc, rgb(color.0, color.1, color.2));
    DrawTextW(dc, &mut wide, &mut rect, format);
}

unsafe fn draw_icon_button(
    dc: HDC,
    fonts: &Fonts,
    _s: f32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    glyph: &str,
    bg: Option<((u8, u8, u8), (u8, u8, u8))>,
    fg: (u8, u8, u8),
) {
    if let Some((fill, _)) = bg {
        rounded_rect(dc, x, y, w, h, (6.0 * _s) as i32, fill, fill);
    }
    SelectObject(dc, HGDIOBJ(fonts.icon.0));
    draw_text(
        dc,
        glyph,
        x,
        y,
        w,
        h,
        fg,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}

fn keymap_scale(model: &OverlayModel) -> f32 {
    (model.viewport.2.min(model.viewport.3) / 720.0).clamp(0.6, 1.35)
}

fn pretty_key_label(label: &str) -> String {
    match label {
        "Space" => t!("空格"),
        "Enter" => t!("回车"),
        "Escape" => "Esc".into(),
        "ShiftLeft" | "ShiftRight" => "Shift".into(),
        "ControlLeft" | "ControlRight" => "Ctrl".into(),
        "AltLeft" | "AltRight" => "Alt".into(),
        s if s.starts_with("Key") && s.len() == 4 => s[3..].to_string(),
        s if s.starts_with("Digit") && s.len() == 6 => s[5..].to_string(),
        s if s.starts_with("Arrow") && s.len() > 5 => s[5..].to_string(),
        other => other.to_string(),
    }
}

/// Compute label pill rectangles for every keymap binding, clamped to the client area.
fn keymap_label_layout(
    dc: HDC,
    model: &OverlayModel,
    s: f32,
) -> Vec<(i32, i32, i32, i32, String)> {
    let Some(km) = model.keymap else {
        return Vec::new();
    };
    let (vx, vy, vw, vh) = model.viewport;
    let k = keymap_scale(model);
    let cw = model.client_w as i32;
    let ch = model.client_h as i32;
    let pill_h = (19.0 * s).round() as i32;
    let mut out = Vec::new();
    for binding in &km.bindings {
        let (cx, cy, r, text) = match binding {
            ResolvedBinding::Tap {
                key_label, x, y, ..
            }
            | ResolvedBinding::Hold {
                key_label, x, y, ..
            } => {
                let r = ((24.0 * s * k).round() as i32).max((12.0 * s) as i32);
                (
                    (vx + x * vw).round() as i32,
                    (vy + y * vh).round() as i32,
                    r,
                    pretty_key_label(key_label),
                )
            }
            ResolvedBinding::Stick { center, radius, .. } => {
                let r = ((*radius) * vw.min(vh)).round().max(20.0 * s) as i32;
                (
                    (vx + center[0] * vw).round() as i32,
                    (vy + center[1] * vh).round() as i32,
                    r,
                    "WASD".to_string(),
                )
            }
            ResolvedBinding::Look { x, y, .. } => {
                let r = ((26.0 * s * k).round() as i32).max((13.0 * s) as i32);
                (
                    (vx + x * vw).round() as i32,
                    (vy + y * vh).round() as i32,
                    r,
                    t!("视角"),
                )
            }
        };
        let tw = unsafe { text_width(dc, &text, s) };
        let pill_w = (tw + (14.0 * s).round() as i32).max((34.0 * s) as i32);
        let mut lx = cx - pill_w / 2;
        lx = lx.clamp((3.0 * s) as i32, (cw - pill_w - (3.0 * s) as i32).max(0));
        let below = cy + r + (3.0 * s) as i32;
        let mut ly = if below + pill_h <= ch - 2 {
            below
        } else {
            cy - r - pill_h - (3.0 * s) as i32
        };
        ly = ly.clamp(2, (ch - pill_h - 2).max(0));
        out.push((lx, ly, pill_w, pill_h, text));
    }
    out
}

fn action_tooltip(action: Action) -> Option<String> {
    match action {
        Action::Sync => Some(t!("多设备同步控制")),
        Action::Mute => Some(t!("静音 / 取消静音")),
        Action::Screenshot => Some(t!("截图并复制到剪贴板")),
        Action::Record => Some(t!("开始 / 停止录制 MP4")),
        Action::KeymapToggle => Some(t!("键鼠映射 (F8)")),
        Action::More => Some(t!("更多功能")),
        Action::Minimize => Some(t!("最小化")),
        Action::Maximize => Some(t!("最大化 / 还原")),
        Action::Close => Some(t!("关闭")),
        Action::Tab(_) | Action::MenuItem(_) => None,
    }
}

pub fn hit_test(hits: &[HitRegion], x: i32, y: i32) -> Option<Action> {
    hits.iter().rev().find(|r| r.contains(x, y)).map(|r| r.action)
}
