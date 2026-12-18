//! Bespoke Direct2D linear vector icons (`1.5px` logical stroke, round caps &
//! joins) for the Dark Frosted Glass floating pill toolbar and Screen Pin
//! micro-toolbar. Crisp at any DPI (`100%`–`250%`) with zero raster blur.

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_LINE_JOIN_ROUND,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows_numerics::Vector2;

/// Bespoke linear vector icon glyphs used across overlay and pin toolbars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolbarIcon {
    Copy,
    Pin,
    Ocr,
    Translate,
    Save,
    SaveAs,
    Reselect,
    Cancel,
    ToggleInPlace,
}

/// Creates a shared round-cap, round-join Direct2D stroke style so every icon
/// line and arc renders with refined Raycast / CleanShot X geometry.
pub(crate) fn create_round_stroke_style(
    factory: &ID2D1Factory,
) -> windows::core::Result<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 2.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    unsafe { factory.CreateStrokeStyle(&props, None) }
}

/// Draws `icon` centered at `(cx, cy)` inside a square box of physical pixel
/// size `size`, using `stroke_width` (typically `scale_dpi(1.5, dpi)`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn draw_icon(
    factory: &ID2D1Factory,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
    icon: ToolbarIcon,
    cx: f32,
    cy: f32,
    size: f32,
    stroke_width: f32,
) {
    // Normalized 20×20 icon coordinate space mapped onto `[cx - size/2, cx + size/2]`.
    let scale = size / 20.0;
    let ox = cx - size * 0.5;
    let oy = cy - size * 0.5;
    let pt = |x: f32, y: f32| Vector2::new(ox + x * scale, oy + y * scale);
    let rect = |l: f32, t: f32, r: f32, b: f32| D2D_RECT_F {
        left: ox + l * scale,
        top: oy + t * scale,
        right: ox + r * scale,
        bottom: oy + b * scale,
    };

    match icon {
        ToolbarIcon::Copy => {
            // Front rounded card (bottom-right)
            let front = D2D1_ROUNDED_RECT {
                rect: rect(7.5, 7.5, 17.5, 17.5),
                radiusX: 2.0 * scale,
                radiusY: 2.0 * scale,
            };
            rt.DrawRoundedRectangle(&front, brush, stroke_width, stroke_style);

            // Back overlapping card L-outline (top-left)
            if let Ok(geo) = factory.CreatePathGeometry() {
                if let Ok(sink) = geo.Open() {
                    sink.BeginFigure(pt(5.5, 13.0), D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddLine(pt(4.0, 13.0));
                    sink.AddLine(pt(2.8, 11.8));
                    sink.AddLine(pt(2.8, 4.2));
                    sink.AddLine(pt(4.0, 3.0));
                    sink.AddLine(pt(11.8, 3.0));
                    sink.AddLine(pt(13.0, 4.2));
                    sink.AddLine(pt(13.0, 5.5));
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        rt.DrawGeometry(&geo, brush, stroke_width, stroke_style);
                    }
                }
            }
        }

        ToolbarIcon::Pin => {
            // Diagonal minimalist pushpin pointing bottom-left
            // Pin head bar
            rt.DrawLine(
                pt(11.5, 2.8),
                pt(17.2, 8.5),
                brush,
                stroke_width,
                stroke_style,
            );
            // Tapered body
            if let Ok(geo) = factory.CreatePathGeometry() {
                if let Ok(sink) = geo.Open() {
                    sink.BeginFigure(pt(12.6, 4.0), D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddLine(pt(9.0, 8.2));
                    sink.AddLine(pt(5.4, 8.6));
                    sink.AddLine(pt(11.4, 14.6));
                    sink.AddLine(pt(11.8, 11.0));
                    sink.AddLine(pt(16.0, 7.4));
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        rt.DrawGeometry(&geo, brush, stroke_width, stroke_style);
                    }
                }
            }
            // Needle
            rt.DrawLine(
                pt(8.2, 11.8),
                pt(3.2, 16.8),
                brush,
                stroke_width,
                stroke_style,
            );
        }

        ToolbarIcon::Ocr => {
            // 4 crisp scanner viewfinder corner brackets
            let corners: &[(&[(f32, f32)],)] = &[
                (&[(3.0, 6.8), (3.0, 3.8), (3.8, 3.0), (6.8, 3.0)],),
                (&[(13.2, 3.0), (16.2, 3.0), (17.0, 3.8), (17.0, 6.8)],),
                (&[(17.0, 13.2), (17.0, 16.2), (16.2, 17.0), (13.2, 17.0)],),
                (&[(6.8, 17.0), (3.8, 17.0), (3.0, 16.2), (3.0, 13.2)],),
            ];
            for (pts,) in corners {
                draw_polyline(
                    factory,
                    rt,
                    brush,
                    stroke_style,
                    pts,
                    false,
                    ox,
                    oy,
                    scale,
                    stroke_width,
                );
            }
            // 3 clean text lines inside scanner frame
            rt.DrawLine(
                pt(6.2, 7.6),
                pt(13.8, 7.6),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(6.2, 10.4),
                pt(13.8, 10.4),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(6.2, 13.2),
                pt(11.0, 13.2),
                brush,
                stroke_width,
                stroke_style,
            );
        }

        ToolbarIcon::Translate => {
            // Crisp bilingual `文 / A` linear glyph
            // Top-left `文`
            rt.DrawLine(
                pt(6.2, 2.8),
                pt(6.2, 4.6),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(2.6, 4.9),
                pt(10.0, 4.9),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(8.4, 5.0),
                pt(3.4, 11.0),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(4.5, 6.6),
                pt(9.0, 10.6),
                brush,
                stroke_width,
                stroke_style,
            );
            // Bottom-right `A`
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[(10.8, 17.0), (14.1, 9.2), (17.4, 17.0)],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
            rt.DrawLine(
                pt(12.0, 14.4),
                pt(16.2, 14.4),
                brush,
                stroke_width,
                stroke_style,
            );
        }

        ToolbarIcon::Save => {
            // Clean downward save arrow into minimalist open tray
            rt.DrawLine(
                pt(10.0, 3.0),
                pt(10.0, 12.6),
                brush,
                stroke_width,
                stroke_style,
            );
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[(6.4, 9.2), (10.0, 12.8), (13.6, 9.2)],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[
                    (3.2, 13.2),
                    (3.2, 16.0),
                    (4.2, 17.0),
                    (15.8, 17.0),
                    (16.8, 16.0),
                    (16.8, 13.2),
                ],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
        }

        ToolbarIcon::SaveAs => {
            // Minimalist folder with bottom-right `+` badge
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[
                    (10.2, 16.2),
                    (3.6, 16.2),
                    (2.8, 15.4),
                    (2.8, 5.2),
                    (3.6, 4.4),
                    (7.8, 4.4),
                    (9.4, 6.2),
                    (16.2, 6.2),
                    (17.0, 7.0),
                    (17.0, 10.4),
                ],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
            // Plus sign
            rt.DrawLine(
                pt(14.5, 11.8),
                pt(14.5, 17.2),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(11.8, 14.5),
                pt(17.2, 14.5),
                brush,
                stroke_width,
                stroke_style,
            );
        }

        ToolbarIcon::Reselect => {
            // ~300-degree clockwise circular arc + crisp arrowhead at top-right
            let r = 6.2 * scale;
            if let Ok(geo) = factory.CreatePathGeometry() {
                if let Ok(sink) = geo.Open() {
                    sink.BeginFigure(pt(16.1, 11.1), D2D1_FIGURE_BEGIN_HOLLOW);
                    let arc = D2D1_ARC_SEGMENT {
                        point: pt(14.4, 5.6),
                        size: D2D_SIZE_F {
                            width: r,
                            height: r,
                        },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: D2D1_ARC_SIZE_LARGE,
                    };
                    sink.AddArc(&arc);
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        rt.DrawGeometry(&geo, brush, stroke_width, stroke_style);
                    }
                }
            }
            // Arrowhead at top-right end of clockwise arc
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[(14.6, 2.6), (14.6, 5.8), (11.4, 5.6)],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
        }

        ToolbarIcon::Cancel => {
            // Crisp minimalist ×
            rt.DrawLine(
                pt(4.8, 4.8),
                pt(15.2, 15.2),
                brush,
                stroke_width,
                stroke_style,
            );
            rt.DrawLine(
                pt(15.2, 4.8),
                pt(4.8, 15.2),
                brush,
                stroke_width,
                stroke_style,
            );
        }

        ToolbarIcon::ToggleInPlace => {
            // Stacked dual-layer icon (toggle original / translated image)
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[(10.0, 3.0), (17.2, 7.0), (10.0, 11.0), (2.8, 7.0)],
                true,
                ox,
                oy,
                scale,
                stroke_width,
            );
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[(2.8, 11.4), (10.0, 15.4), (17.2, 11.4)],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
            draw_polyline(
                factory,
                rt,
                brush,
                stroke_style,
                &[(2.8, 14.4), (10.0, 18.0), (17.2, 14.4)],
                false,
                ox,
                oy,
                scale,
                stroke_width,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_polyline(
    factory: &ID2D1Factory,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
    points: &[(f32, f32)],
    closed: bool,
    ox: f32,
    oy: f32,
    scale: f32,
    stroke_width: f32,
) {
    let Some(&(x0, y0)) = points.first() else {
        return;
    };
    if let Ok(geo) = factory.CreatePathGeometry() {
        if let Ok(sink) = geo.Open() {
            sink.BeginFigure(
                Vector2::new(ox + x0 * scale, oy + y0 * scale),
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            for &(x, y) in &points[1..] {
                sink.AddLine(Vector2::new(ox + x * scale, oy + y * scale));
            }
            sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
            if sink.Close().is_ok() {
                rt.DrawGeometry(&geo, brush, stroke_width, stroke_style);
            }
        }
    }
}
