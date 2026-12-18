//! High-speed virtual desktop capture (`PerMonitorV2` physical pixels).
//!
//! Primary path uses **DXGI Desktop Duplication** (`ID3D11Device` +
//! `IDXGIOutput1::DuplicateOutput`) across all GPU adapters and outputs (~2–8 ms)
//! and immediately releases all D3D11/DXGI COM resources once the single BGRA8
//! frame is extracted.
//!
//! Any monitor not covered by DXGI (e.g., virtual display drivers like
//! `GameViewer`, HDR 10/16-bit surfaces, or transient DXGI timeouts) is
//! seamlessly patched using Win32 `BitBlt(..., SRCCOPY | CAPTUREBLT)` into a
//! top-down 32-bit DIB section.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use tracing::{debug, warn};
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE180,
    DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIResource,
    DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CAPTUREBLT, DIB_RGB_COLORS, HDC, HGDIOBJ, HMONITOR, MONITORINFO, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::types::{ensure_per_monitor_dpi_awareness, CaptureError, CapturedImage, ScreenRect};

/// Full virtual desktop capture together with its physical virtual-screen bounds.
#[derive(Debug, Clone)]
pub(crate) struct DesktopSnapshot {
    pub bounds: ScreenRect,
    pub image: CapturedImage,
}

/// Returns the full virtual desktop bounds in physical pixels.
pub(crate) fn virtual_screen_bounds() -> Result<ScreenRect, CaptureError> {
    ensure_per_monitor_dpi_awareness();
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if w <= 0 || h <= 0 {
        return Err(CaptureError::ScreenCapture(format!(
            "invalid virtual screen dimensions: {}x{}",
            w, h
        )));
    }
    Ok(ScreenRect::from_xywh(x, y, w, h))
}

/// Enumerates all active display monitor rects in virtual-desktop physical coordinates.
pub(crate) fn enumerate_monitor_rects() -> Vec<ScreenRect> {
    ensure_per_monitor_dpi_awareness();
    let mut rects = Vec::<ScreenRect>::new();
    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _lprect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let out = &mut *(lparam.0 as *mut Vec<ScreenRect>);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmonitor, &mut info).as_bool() {
            let r = ScreenRect::new(
                info.rcMonitor.left,
                info.rcMonitor.top,
                info.rcMonitor.right,
                info.rcMonitor.bottom,
            );
            if !r.is_empty() {
                out.push(r);
            }
        }
        TRUE
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut rects as *mut Vec<ScreenRect> as isize),
        );
    }
    rects
}

/// Captures the entire virtual desktop at native `PerMonitorV2` physical resolution.
///
/// Uses DXGI Desktop Duplication first, then seamlessly fills any missed or
/// virtual displays with GDI `BitBlt(..., SRCCOPY | CAPTUREBLT)`.
pub(crate) fn capture_virtual_desktop() -> Result<DesktopSnapshot, CaptureError> {
    let bounds = virtual_screen_bounds()?;
    let width = bounds.width() as u32;
    let height = bounds.height() as u32;
    let total_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| CaptureError::ScreenCapture("virtual desktop size overflow".to_string()))?;

    let mut bgra = vec![0u8; total_bytes];
    let monitors = enumerate_monitor_rects();

    // Fast path: DXGI Desktop Duplication (all COM objects scoped & released inside).
    let dxgi_covered = match capture_via_dxgi(bounds, &mut bgra) {
        Ok(rects) => rects,
        Err(err) => {
            warn!(error = %err, "DXGI Desktop Duplication unavailable; falling back to GDI BitBlt");
            Vec::new()
        }
    };

    if dxgi_covered.is_empty() {
        debug!("capturing full virtual desktop via GDI BitBlt fallback");
        capture_rect_via_gdi(bounds, bounds, &mut bgra)?;
    } else {
        // Patch any monitor not covered by DXGI (e.g., GameViewer virtual monitor or HDR panel).
        for mon in monitors {
            let clipped = mon.intersect(bounds);
            if clipped.is_empty() {
                continue;
            }
            let covered = dxgi_covered.iter().any(|c| {
                c.left <= clipped.left
                    && c.top <= clipped.top
                    && c.right >= clipped.right
                    && c.bottom >= clipped.bottom
            });
            if !covered {
                debug!(?clipped, "patching monitor missed by DXGI via GDI BitBlt");
                if let Err(err) = capture_rect_via_gdi(clipped, bounds, &mut bgra) {
                    warn!(?clipped, error = %err, "GDI patch for uncovered monitor failed");
                }
            }
        }
    }

    Ok(DesktopSnapshot {
        bounds,
        image: CapturedImage {
            width,
            height,
            bgra,
        },
    })
}

/// Captures every attached SDR DXGI output across all adapters into `dst_bgra`.
/// Returns the list of screen rects successfully populated by DXGI.
fn capture_via_dxgi(
    virtual_bounds: ScreenRect,
    dst_bgra: &mut [u8],
) -> Result<Vec<ScreenRect>, CaptureError> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut covered_rects = Vec::new();
    let mut adapter_idx = 0u32;

    loop {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(err) => return Err(err.into()),
        };
        adapter_idx += 1;

        // Collect attached outputs on this adapter before spinning up a D3D11 device.
        let mut attached_outputs = Vec::new();
        let mut out_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(out_idx) } {
                Ok(o) => o,
                Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => break,
            };
            out_idx += 1;
            if let Ok(desc) = unsafe { output.GetDesc() } {
                if desc.AttachedToDesktop.as_bool() {
                    attached_outputs.push((output, desc));
                }
            }
        }

        if attached_outputs.is_empty() {
            continue;
        }

        let adapter_base: IDXGIAdapter = adapter.cast()?;
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device_opt: Option<ID3D11Device> = None;
        let mut context_opt: Option<ID3D11DeviceContext> = None;

        let create_res = unsafe {
            D3D11CreateDevice(
                &adapter_base,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device_opt),
                None,
                Some(&mut context_opt),
            )
        };
        if let Err(err) = create_res {
            debug!(adapter_idx = adapter_idx - 1, error = %err, "D3D11CreateDevice failed on adapter");
            continue;
        }
        let (Some(device), Some(context)) = (device_opt, context_opt) else {
            continue;
        };

        for (output, desc) in attached_outputs {
            let output_rect = ScreenRect::new(
                desc.DesktopCoordinates.left,
                desc.DesktopCoordinates.top,
                desc.DesktopCoordinates.right,
                desc.DesktopCoordinates.bottom,
            );
            if output_rect.is_empty() {
                continue;
            }
            match capture_dxgi_output(
                &device,
                &context,
                &output,
                output_rect,
                desc.Rotation,
                virtual_bounds,
                dst_bgra,
            ) {
                Ok(()) => covered_rects.push(output_rect),
                Err(err) => {
                    debug!(?output_rect, error = %err, "DXGI output duplication skipped; will fall back to GDI");
                }
            }
        }
        // `device`, `context`, `adapter`, and outputs drop immediately at end of loop iteration.
    }

    Ok(covered_rects)
}

/// Duplicates a single DXGI output for one frame, copies to a CPU staging texture,
/// blits into `dst_bgra` (respecting monitor rotation), and immediately releases everything.
fn capture_dxgi_output(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    output: &windows::Win32::Graphics::Dxgi::IDXGIOutput,
    output_rect: ScreenRect,
    rotation: DXGI_MODE_ROTATION,
    virtual_bounds: ScreenRect,
    dst_bgra: &mut [u8],
) -> Result<(), CaptureError> {
    let output1: IDXGIOutput1 = output.cast()?;
    let dupl = unsafe { output1.DuplicateOutput(device)? };

    let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
    let mut resource_opt: Option<IDXGIResource> = None;

    // On Windows DXGI Desktop Duplication, the first `AcquireNextFrame` frequently
    // returns `S_OK` with `LastPresentTime == 0` (an uninitialized all-black surface
    // or pointer-only update). Release dummy frames and only accept a real presented
    // desktop frame (`LastPresentTime != 0`); otherwise fail fast so GDI BitBlt
    // captures the static desktop cleanly with zero black-screen risk.
    let mut acquired = false;
    for attempt in 0..3u32 {
        frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        resource_opt = None;
        let timeout_ms = if attempt == 0 { 40 } else { 30 };
        match unsafe { dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource_opt) } {
            Ok(()) => {
                if frame_info.LastPresentTime != 0 && resource_opt.is_some() {
                    acquired = true;
                    break;
                }
                // Release dummy/pointer-only frame (LastPresentTime == 0) before retrying.
                resource_opt = None;
                let _ = unsafe { dupl.ReleaseFrame() };
            }
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(err) => return Err(err.into()),
        }
    }
    if !acquired {
        return Err(CaptureError::ScreenCapture(
            "DXGI AcquireNextFrame produced no presented desktop frame (falling back to GDI)"
                .to_string(),
        ));
    }

    // Ensure ReleaseFrame is always called before `dupl` is dropped.
    let copy_result = (|| -> Result<(), CaptureError> {
        let resource = resource_opt.ok_or_else(|| {
            CaptureError::ScreenCapture("DXGI AcquireNextFrame returned null resource".to_string())
        })?;
        let gpu_tex: ID3D11Texture2D = resource.cast()?;
        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { gpu_tex.GetDesc(&mut tex_desc) };

        if tex_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(CaptureError::ScreenCapture(format!(
                "unsupported DXGI surface format {:?} (falling back to GDI)",
                tex_desc.Format
            )));
        }

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: tex_desc.Width,
            Height: tex_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut staging_opt: Option<ID3D11Texture2D> = None;
        unsafe {
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))?;
        }
        let staging = staging_opt.ok_or_else(|| {
            CaptureError::ScreenCapture("CreateTexture2D returned null staging texture".to_string())
        })?;

        let staging_res: ID3D11Resource = staging.cast()?;
        let gpu_res: ID3D11Resource = gpu_tex.cast()?;
        unsafe {
            context.CopyResource(&staging_res, &gpu_res);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.Map(&staging_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }

        let blit_res = blit_dxgi_surface_to_desktop(
            mapped.pData as *const u8,
            mapped.RowPitch as usize,
            tex_desc.Width as usize,
            tex_desc.Height as usize,
            rotation,
            output_rect,
            virtual_bounds,
            dst_bgra,
        );

        unsafe {
            context.Unmap(&staging_res, 0);
        }
        blit_res?;

        // Hybrid iGPU/dGPU guard: if a 16×16 sample grid across this output is
        // completely zero RGB (0,0,0), treat DXGI readback as blank so the caller
        // seamlessly falls back to GDI BitBlt (zero cost on real frames).
        if is_region_all_black(output_rect, virtual_bounds, dst_bgra) {
            return Err(CaptureError::ScreenCapture(
                "DXGI readback returned an all-black surface (falling back to GDI)".to_string(),
            ));
        }
        Ok(())
    })();

    let _ = unsafe { dupl.ReleaseFrame() };
    copy_result
}

/// Fast 16×16 grid check returning `true` if every sampled pixel in `region` has RGB == (0,0,0).
fn is_region_all_black(region: ScreenRect, virtual_bounds: ScreenRect, bgra: &[u8]) -> bool {
    let clipped = region.intersect(virtual_bounds);
    if clipped.is_empty() {
        return true;
    }
    let dst_w = virtual_bounds.width() as usize;
    let dst_stride = dst_w * 4;
    let w = clipped.width() as usize;
    let h = clipped.height() as usize;
    let ox = (clipped.left - virtual_bounds.left) as usize;
    let oy = (clipped.top - virtual_bounds.top) as usize;

    let cols = 16usize.min(w);
    let rows = 16usize.min(h);
    for r in 0..rows {
        let y = oy + (r * h) / rows;
        for c in 0..cols {
            let x = ox + (c * w) / cols;
            let off = y * dst_stride + x * 4;
            if off + 2 < bgra.len() && (bgra[off] != 0 || bgra[off + 1] != 0 || bgra[off + 2] != 0)
            {
                return false;
            }
        }
    }
    true
}

/// Copies a mapped BGRA8 DXGI output surface into the virtual desktop buffer,
/// applying display rotation if needed and normalizing alpha to `0xFF`.
#[allow(clippy::too_many_arguments)]
fn blit_dxgi_surface_to_desktop(
    src_ptr: *const u8,
    src_pitch: usize,
    tex_w: usize,
    tex_h: usize,
    rotation: DXGI_MODE_ROTATION,
    output_rect: ScreenRect,
    virtual_bounds: ScreenRect,
    dst_bgra: &mut [u8],
) -> Result<(), CaptureError> {
    if src_ptr.is_null() || tex_w == 0 || tex_h == 0 || src_pitch < tex_w * 4 {
        return Err(CaptureError::ScreenCapture(
            "invalid mapped DXGI surface".to_string(),
        ));
    }

    let dst_w = virtual_bounds.width() as usize;
    let dst_h = virtual_bounds.height() as usize;
    let dst_stride = dst_w * 4;
    let out_w = output_rect.width().max(0) as usize;
    let out_h = output_rect.height().max(0) as usize;
    let off_x = output_rect.left - virtual_bounds.left;
    let off_y = output_rect.top - virtual_bounds.top;

    // Fast path for unrotated displays (99% of desktops).
    let is_identity = rotation != DXGI_MODE_ROTATION_ROTATE90
        && rotation != DXGI_MODE_ROTATION_ROTATE180
        && rotation != DXGI_MODE_ROTATION_ROTATE270;

    if is_identity {
        let copy_w = tex_w.min(out_w);
        let copy_h = tex_h.min(out_h);
        for y in 0..copy_h {
            let dy = off_y + y as i32;
            if dy < 0 || (dy as usize) >= dst_h {
                continue;
            }
            let src_row =
                unsafe { std::slice::from_raw_parts(src_ptr.add(y * src_pitch), copy_w * 4) };
            let start_x = off_x.max(0) as usize;
            let src_start_px = (-off_x).max(0) as usize;
            let end_x = (off_x + copy_w as i32).min(dst_w as i32).max(0) as usize;
            if end_x <= start_x {
                continue;
            }
            let px_count = end_x - start_x;
            let dst_row_start = (dy as usize) * dst_stride + start_x * 4;
            let dst_slice = &mut dst_bgra[dst_row_start..dst_row_start + px_count * 4];
            let src_slice = &src_row[src_start_px * 4..(src_start_px + px_count) * 4];
            dst_slice.copy_from_slice(src_slice);
            for px in dst_slice.chunks_exact_mut(4) {
                px[3] = 0xFF;
            }
        }
        return Ok(());
    }

    // Rotated outputs (90 / 180 / 270 deg).
    for y in 0..out_h {
        let dy = off_y + y as i32;
        if dy < 0 || (dy as usize) >= dst_h {
            continue;
        }
        for x in 0..out_w {
            let dx = off_x + x as i32;
            if dx < 0 || (dx as usize) >= dst_w {
                continue;
            }
            let (sx, sy) = match rotation {
                DXGI_MODE_ROTATION_ROTATE90 => (y, tex_h.saturating_sub(1).saturating_sub(x)),
                DXGI_MODE_ROTATION_ROTATE180 => (
                    tex_w.saturating_sub(1).saturating_sub(x),
                    tex_h.saturating_sub(1).saturating_sub(y),
                ),
                DXGI_MODE_ROTATION_ROTATE270 => (tex_w.saturating_sub(1).saturating_sub(y), x),
                _ => (x, y),
            };
            if sx >= tex_w || sy >= tex_h {
                continue;
            }
            let src_off = sy * src_pitch + sx * 4;
            let dst_off = (dy as usize) * dst_stride + (dx as usize) * 4;
            unsafe {
                dst_bgra[dst_off] = *src_ptr.add(src_off);
                dst_bgra[dst_off + 1] = *src_ptr.add(src_off + 1);
                dst_bgra[dst_off + 2] = *src_ptr.add(src_off + 2);
                dst_bgra[dst_off + 3] = 0xFF;
            }
        }
    }

    Ok(())
}

/// Captures a specific screen rectangle `region` via GDI `BitBlt(..., SRCCOPY | CAPTUREBLT)`
/// into a top-down 32-bit DIB section and copies it into `dst_bgra` (anchored at `virtual_bounds`).
fn capture_rect_via_gdi(
    region: ScreenRect,
    virtual_bounds: ScreenRect,
    dst_bgra: &mut [u8],
) -> Result<(), CaptureError> {
    let clipped = region.intersect(virtual_bounds);
    if clipped.is_empty() {
        return Ok(());
    }

    let w = clipped.width();
    let h = clipped.height();

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(CaptureError::ScreenCapture(
                "GetDC(None) returned null".to_string(),
            ));
        }

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(CaptureError::ScreenCapture(
                "CreateCompatibleDC returned null".to_string(),
            ));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: Default::default(),
        };

        let mut bits: *mut c_void = ptr::null_mut();
        let hbitmap = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        {
            Ok(bmp) => bmp,
            Err(err) => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(err.into());
            }
        };

        let old_obj = SelectObject(mem_dc, HGDIOBJ(hbitmap.0));
        let blt_res = BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            Some(screen_dc),
            clipped.left,
            clipped.top,
            SRCCOPY | CAPTUREBLT,
        );

        let result = if let Err(err) = blt_res {
            Err(err.into())
        } else if bits.is_null() {
            Err(CaptureError::ScreenCapture(
                "CreateDIBSection returned null pixel pointer".to_string(),
            ))
        } else {
            let src_stride = (w as usize) * 4;
            let dst_stride = (virtual_bounds.width() as usize) * 4;
            let off_x = (clipped.left - virtual_bounds.left) as usize;
            let off_y = (clipped.top - virtual_bounds.top) as usize;
            let src_bytes =
                std::slice::from_raw_parts(bits as *const u8, src_stride * (h as usize));

            for row in 0..(h as usize) {
                let src_start = row * src_stride;
                let dst_start = (off_y + row) * dst_stride + off_x * 4;
                let dst_slice = &mut dst_bgra[dst_start..dst_start + src_stride];
                dst_slice.copy_from_slice(&src_bytes[src_start..src_start + src_stride]);
                // GDI BitBlt often leaves alpha byte = 0; normalize to fully opaque.
                for px in dst_slice.chunks_exact_mut(4) {
                    px[3] = 0xFF;
                }
            }
            Ok(())
        };

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn region_all_black_detects_zero_and_non_zero_pixels() {
        let bounds = ScreenRect::from_xywh(0, 0, 64, 64);
        let mut buf = vec![0u8; 64 * 64 * 4];
        for px in buf.chunks_exact_mut(4) {
            px[3] = 0xFF;
        }
        assert!(is_region_all_black(bounds, bounds, &buf));
        buf[0] = 42;
        assert!(!is_region_all_black(bounds, bounds, &buf));
    }

    #[test]
    fn live_virtual_desktop_capture_produces_non_black_frame() {
        let started = Instant::now();
        let snap = capture_virtual_desktop().expect("capture_virtual_desktop should succeed");
        let elapsed_ms = started.elapsed().as_millis();
        assert!(snap.image.width > 0 && snap.image.height > 0);
        let non_black = !is_region_all_black(snap.bounds, snap.bounds, &snap.image.bgra);
        println!(
            "live_capture: {}x{} in {} ms, non_black={}",
            snap.image.width, snap.image.height, elapsed_ms, non_black
        );
        assert!(
            non_black,
            "captured desktop frame must not be completely black"
        );
    }
}
