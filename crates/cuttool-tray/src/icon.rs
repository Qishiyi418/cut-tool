//! Crisp, high-DPI procedural 32-bit ARGB tray icon generated with pure Rust + GDI
//! (`CreateDIBSection` + `CreateIconIndirect`, zero GDI+ / image-crate dependencies).
//!
//! Renders a sleek dark-graphite rounded square (`#121418`) with a subtle specular
//! hairline rim and crisp ice-teal / cyan geometric crop corner marks (`#5EEAD4` -> `#38BDF8`)
//! matching CutTool v3's locked Dark Frosted Glass palette.

use std::ffi::c_void;
use std::ptr;

use cuttool_common::theme::colors;
use windows::core::BOOL;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON, SM_CYSMICON,
};

/// RAII wrapper around a Win32 `HICON` destroyed via `DestroyIcon`.
#[derive(Debug)]
pub struct OwnedIcon(HICON);

impl OwnedIcon {
    #[inline]
    pub fn raw(&self) -> HICON {
        self.0
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
            self.0 = HICON::default();
        }
    }
}

/// Returns the system small-icon edge length in physical pixels (`SM_CXSMICON`),
/// clamped to a safe high-DPI range (`16..=64`).
pub fn system_small_icon_size() -> u32 {
    unsafe {
        let cx = GetSystemMetrics(SM_CXSMICON);
        let cy = GetSystemMetrics(SM_CYSMICON);
        let chosen = cx.max(cy);
        if chosen <= 0 {
            24
        } else {
            (chosen as u32).clamp(16, 64)
        }
    }
}

/// Creates a crisp, DPI-scaled Win32 `HICON` for the system notification area.
pub fn create_tray_icon_for_system() -> Option<OwnedIcon> {
    let size = system_small_icon_size();
    let pixels = generate_tray_icon_bgra(size);
    create_hicon_from_bgra(size, &pixels)
}

/// Generates a top-down `size × size` premultiplied 32-bit BGRA pixel buffer
/// (`[B, G, R, A]` per pixel) using 4×4 supersampling for clean anti-aliased edges
/// at 16px, 24px, and 32px.
pub fn generate_tray_icon_bgra(size: u32) -> Vec<u8> {
    let side = size.max(1) as usize;
    let mut out = vec![0u8; side * side * 4];
    let inv_size = 1.0 / (side as f32);

    // Normalized palette channels in 0.0..=1.0
    let bg_r = colors::BACKDROP_GRAPHITE.rf;
    let bg_g = colors::BACKDROP_GRAPHITE.gf;
    let bg_b = colors::BACKDROP_GRAPHITE.bf;

    let card_r = colors::SURFACE_CARD.rf;
    let card_g = colors::SURFACE_CARD.gf;
    let card_b = colors::SURFACE_CARD.bf;

    let focus_r = colors::ACCENT_FOCUS.rf;
    let focus_g = colors::ACCENT_FOCUS.gf;
    let focus_b = colors::ACCENT_FOCUS.bf;

    let sel_r = colors::ACCENT_SELECTION.rf;
    let sel_g = colors::ACCENT_SELECTION.gf;
    let sel_b = colors::ACCENT_SELECTION.bf;

    // 4x4 stratified supersampling grid for studio-crisp rounded edges and thin corners.
    const SS: usize = 4;
    const INV_SS: f32 = 1.0 / (SS as f32);
    const INV_SAMPLES: f32 = 1.0 / ((SS * SS) as f32);

    // Outer rounded square geometry in normalized [-0.5, +0.5] coordinates.
    let box_half = 0.465_f32;
    let corner_r = 0.135_f32;
    let rim_width = (1.15 * inv_size).clamp(0.035, 0.075);

    // Crop corner bracket geometry inside the rounded square.
    let crop_outer = 0.285_f32;
    let crop_arm = 0.145_f32;
    let stroke = (1.85 * inv_size).clamp(0.068, 0.115);
    let crop_inner = crop_outer - stroke;
    let dot_radius = (1.35 * inv_size).clamp(0.048, 0.085);

    for y in 0..side {
        for x in 0..side {
            let mut acc_r = 0.0_f32;
            let mut acc_g = 0.0_f32;
            let mut acc_b = 0.0_f32;
            let mut acc_a = 0.0_f32;

            for sy in 0..SS {
                let ny = ((y as f32) + ((sy as f32) + 0.5) * INV_SS) * inv_size - 0.5;
                for sx in 0..SS {
                    let nx = ((x as f32) + ((sx as f32) + 0.5) * INV_SS) * inv_size - 0.5;

                    let sdf = sd_rounded_box(nx, ny, box_half, box_half, corner_r);
                    if sdf > 0.0 {
                        continue;
                    }

                    // Subtle top-to-bottom graphite sheen inside the rounded badge.
                    let sheen = (0.5 - ny).clamp(0.0, 1.0);
                    let mut r = lerp(bg_r, card_r, sheen * 0.65);
                    let mut g = lerp(bg_g, card_g, sheen * 0.65);
                    let mut b = lerp(bg_b, card_b, sheen * 0.65);

                    // Specular hairline rim so the dark badge stays legible on dark taskbars.
                    if sdf > -rim_width {
                        let rim_strength = if ny < 0.0 { 0.24 } else { 0.14 };
                        r = lerp(r, 1.0, rim_strength);
                        g = lerp(g, 1.0, rim_strength);
                        b = lerp(b, 1.0, rim_strength);
                    }

                    let ax = nx.abs();
                    let ay = ny.abs();

                    // Four crisp L-shaped geometric crop corner brackets.
                    let in_corner_horiz = ax <= crop_outer
                        && ax >= (crop_outer - crop_arm)
                        && ay <= crop_outer
                        && ay >= crop_inner;
                    let in_corner_vert = ay <= crop_outer
                        && ay >= (crop_outer - crop_arm)
                        && ax <= crop_outer
                        && ax >= crop_inner;

                    // Small center viewfinder dot.
                    let in_center_dot = (nx * nx + ny * ny) <= (dot_radius * dot_radius);

                    if in_corner_horiz || in_corner_vert || in_center_dot {
                        // Diagonal ice-teal (#5EEAD4) -> selection cyan (#38BDF8) gradient.
                        let t = ((nx + ny) * 0.9 + 0.5).clamp(0.0, 1.0);
                        r = lerp(focus_r, sel_r, t);
                        g = lerp(focus_g, sel_g, t);
                        b = lerp(focus_b, sel_b, t);
                    }

                    acc_r += r;
                    acc_g += g;
                    acc_b += b;
                    acc_a += 1.0;
                }
            }

            let a = (acc_a * INV_SAMPLES).clamp(0.0, 1.0);
            // Premultiplied alpha values (each sample contributed alpha = 1.0 when inside).
            let pr = (acc_r * INV_SAMPLES).clamp(0.0, a);
            let pg = (acc_g * INV_SAMPLES).clamp(0.0, a);
            let pb = (acc_b * INV_SAMPLES).clamp(0.0, a);

            let a_u8 = to_u8(a);
            let r_u8 = to_u8(pr).min(a_u8);
            let g_u8 = to_u8(pg).min(a_u8);
            let b_u8 = to_u8(pb).min(a_u8);

            let idx = (y * side + x) * 4;
            out[idx] = b_u8;
            out[idx + 1] = g_u8;
            out[idx + 2] = r_u8;
            out[idx + 3] = a_u8;
        }
    }

    out
}

/// Converts a top-down 32-bit BGRA pixel buffer into a Win32 `HICON` using
/// `CreateDIBSection` and `CreateIconIndirect` (zero GDI+).
fn create_hicon_from_bgra(size: u32, pixels: &[u8]) -> Option<OwnedIcon> {
    let expected_len = (size as usize).checked_mul(size as usize)?.checked_mul(4)?;
    if size == 0 || pixels.len() != expected_len {
        return None;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            // Negative height specifies a top-down DIB matching `pixels` row order.
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: expected_len as u32,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mut bits: *mut c_void = ptr::null_mut();
        let hbm_color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(hbm_color.into());
            return None;
        }

        ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, expected_len);

        // Monochrome mask bitmap required by ICONINFO (alpha channel comes from hbmColor).
        let hbm_mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_color.into());
            return None;
        }

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };

        let icon_result = CreateIconIndirect(&icon_info).ok();

        // CreateIconIndirect clones both bitmaps; release our temporary GDI objects immediately.
        let _ = DeleteObject(hbm_color.into());
        let _ = DeleteObject(hbm_mask.into());

        icon_result.map(OwnedIcon)
    }
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let qx = px.abs() - (half_w - radius);
    let qy = py.abs() - (half_h - radius);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - radius
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_premultiplied_bgra_at_common_dpi_sizes() {
        for size in [16u32, 24u32, 32u32] {
            let buf = generate_tray_icon_bgra(size);
            assert_eq!(buf.len(), (size * size * 4) as usize);

            // Outer corner (0, 0) must be transparent due to rounded square geometry.
            assert_eq!(
                buf[3], 0,
                "top-left corner should be transparent at {size}px"
            );

            let mut accent_pixels = 0usize;
            let mut opaque_graphite_pixels = 0usize;

            for px in buf.chunks_exact(4) {
                let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
                // Premultiplied alpha invariant: channels never exceed alpha.
                assert!(b <= a && g <= a && r <= a);

                if a == 255 {
                    if g > 170 && b > 170 && r < 140 {
                        accent_pixels += 1;
                    } else if r < 60 && g < 60 && b < 70 {
                        opaque_graphite_pixels += 1;
                    }
                }
            }

            assert!(
                accent_pixels > 0,
                "expected crisp teal/cyan crop mark pixels at {size}px"
            );
            assert!(
                opaque_graphite_pixels > 0,
                "expected opaque dark-graphite backdrop pixels at {size}px"
            );
        }
    }
}
