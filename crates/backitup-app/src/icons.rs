use backitup_connectors::ConnectorIcon;
use eframe::egui::{
    Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Home,
    Drive,
    Folder,
    File,
    Activity,
    Cloud,
    Archive,
    Settings,
    Sidebar,
    Pause,
    Play,
    Stop,
    Check,
    X,
    Plus,
    Trash,
    ChevronRight,
    Refresh,
    Shield,
    Bolt,
    Clock,
    Search,
    Upload,
    Download,
    Info,
    Alert,
    External,
    Spark,
}

fn norm(rect: Rect, x: f32, y: f32) -> Pos2 {
    Pos2::new(
        rect.left() + x * rect.width(),
        rect.top() + y * rect.height(),
    )
}

fn polyline(painter: &Painter, rect: Rect, points: &[(f32, f32)], stroke: Stroke) {
    let positions: Vec<Pos2> = points.iter().map(|(x, y)| norm(rect, *x, *y)).collect();
    painter.add(Shape::line(positions, stroke));
}

fn circle_stroke(painter: &Painter, rect: Rect, cx: f32, cy: f32, r: f32, stroke: Stroke) {
    painter.circle_stroke(norm(rect, cx, cy), r * rect.width(), stroke);
}

fn arc_points(
    cx: f32,
    cy: f32,
    r: f32,
    start_deg: f32,
    end_deg: f32,
    steps: usize,
) -> Vec<(f32, f32)> {
    (0..=steps)
        .map(|index| {
            let t = index as f32 / steps as f32;
            let angle = (start_deg + (end_deg - start_deg) * t).to_radians();
            (cx + r * angle.cos(), cy + r * angle.sin())
        })
        .collect()
}

pub fn paint_icon(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    let scale = rect.width().min(rect.height());
    let square = Rect::from_center_size(rect.center(), Vec2::splat(scale));
    let stroke = Stroke::new((scale * 0.085).clamp(1.3, 2.1), color);
    let thin = Stroke::new((scale * 0.065).clamp(1.1, 1.75), color);

    match icon {
        Icon::Home => {
            polyline(
                painter,
                square,
                &[(0.12, 0.48), (0.5, 0.15), (0.88, 0.48)],
                stroke,
            );
            polyline(
                painter,
                square,
                &[(0.24, 0.42), (0.24, 0.86), (0.76, 0.86), (0.76, 0.42)],
                stroke,
            );
            polyline(
                painter,
                square,
                &[(0.42, 0.86), (0.42, 0.62), (0.58, 0.62), (0.58, 0.86)],
                thin,
            );
        }
        Icon::Drive | Icon::Archive => {
            let body = Rect::from_min_max(norm(square, 0.14, 0.22), norm(square, 0.86, 0.8));
            painter.rect_stroke(body, (scale * 0.12) as u8, stroke, StrokeKind::Inside);
            painter.line_segment([norm(square, 0.14, 0.54), norm(square, 0.86, 0.54)], thin);
            painter.circle_filled(norm(square, 0.7, 0.67), scale * 0.042, color);
            painter.line_segment([norm(square, 0.27, 0.67), norm(square, 0.52, 0.67)], stroke);
            if matches!(icon, Icon::Archive) {
                painter.line_segment([norm(square, 0.27, 0.38), norm(square, 0.55, 0.38)], stroke);
            }
        }
        Icon::Folder => {
            polyline(
                painter,
                square,
                &[
                    (0.12, 0.34),
                    (0.38, 0.34),
                    (0.47, 0.44),
                    (0.88, 0.44),
                    (0.88, 0.82),
                    (0.12, 0.82),
                    (0.12, 0.34),
                ],
                stroke,
            );
        }
        Icon::File => {
            polyline(
                painter,
                square,
                &[
                    (0.25, 0.14),
                    (0.6, 0.14),
                    (0.78, 0.32),
                    (0.78, 0.86),
                    (0.25, 0.86),
                    (0.25, 0.14),
                ],
                stroke,
            );
            polyline(
                painter,
                square,
                &[(0.6, 0.14), (0.6, 0.32), (0.78, 0.32)],
                thin,
            );
            painter.line_segment([norm(square, 0.36, 0.55), norm(square, 0.67, 0.55)], thin);
            painter.line_segment([norm(square, 0.36, 0.69), norm(square, 0.6, 0.69)], thin);
        }
        Icon::Activity => {
            polyline(
                painter,
                square,
                &[
                    (0.1, 0.55),
                    (0.3, 0.55),
                    (0.4, 0.27),
                    (0.53, 0.76),
                    (0.64, 0.45),
                    (0.72, 0.55),
                    (0.9, 0.55),
                ],
                stroke,
            );
        }
        Icon::Cloud => {
            let left = norm(square, 0.33, 0.6);
            let top = norm(square, 0.5, 0.42);
            let right = norm(square, 0.68, 0.58);
            painter.circle_stroke(left, scale * 0.19, stroke);
            painter.circle_stroke(top, scale * 0.23, stroke);
            painter.circle_stroke(right, scale * 0.2, stroke);
            painter.line_segment([norm(square, 0.17, 0.79), norm(square, 0.82, 0.79)], stroke);
            // Cover the interior lower arcs to keep the cloud silhouette clean.
            // (The icon is drawn on flat cards; the fill is invisible there.)
        }
        Icon::Settings => {
            circle_stroke(painter, square, 0.5, 0.5, 0.19, stroke);
            circle_stroke(painter, square, 0.5, 0.5, 0.33, thin);
            for step in 0..8 {
                let angle = step as f32 * std::f32::consts::TAU / 8.0;
                let inner = 0.36;
                let outer = 0.45;
                painter.line_segment(
                    [
                        norm(square, 0.5 + inner * angle.cos(), 0.5 + inner * angle.sin()),
                        norm(square, 0.5 + outer * angle.cos(), 0.5 + outer * angle.sin()),
                    ],
                    Stroke::new(stroke.width * 1.05, color),
                );
            }
        }
        Icon::Sidebar => {
            let body = Rect::from_min_max(norm(square, 0.13, 0.17), norm(square, 0.87, 0.83));
            painter.rect_stroke(body, (scale * 0.12) as u8, stroke, StrokeKind::Inside);
            painter.line_segment([norm(square, 0.38, 0.17), norm(square, 0.38, 0.83)], stroke);
            painter.line_segment([norm(square, 0.21, 0.36), norm(square, 0.3, 0.36)], thin);
            painter.line_segment([norm(square, 0.21, 0.5), norm(square, 0.3, 0.5)], thin);
        }
        Icon::Pause => {
            let bar = scale * 0.12;
            painter.rect_filled(
                Rect::from_center_size(norm(square, 0.37, 0.5), Vec2::new(bar, scale * 0.5)),
                2.0,
                color,
            );
            painter.rect_filled(
                Rect::from_center_size(norm(square, 0.63, 0.5), Vec2::new(bar, scale * 0.5)),
                2.0,
                color,
            );
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![
                    norm(square, 0.3, 0.16),
                    norm(square, 0.8, 0.5),
                    norm(square, 0.3, 0.84),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            let body = Rect::from_min_max(norm(square, 0.25, 0.25), norm(square, 0.75, 0.75));
            painter.rect_filled(body, (scale * 0.09) as u8, color);
        }
        Icon::Check => {
            polyline(
                painter,
                square,
                &[(0.17, 0.53), (0.4, 0.75), (0.84, 0.26)],
                Stroke::new(stroke.width * 1.12, color),
            );
        }
        Icon::X => {
            painter.line_segment([norm(square, 0.24, 0.24), norm(square, 0.76, 0.76)], stroke);
            painter.line_segment([norm(square, 0.76, 0.24), norm(square, 0.24, 0.76)], stroke);
        }
        Icon::Plus => {
            painter.line_segment([norm(square, 0.5, 0.2), norm(square, 0.5, 0.8)], stroke);
            painter.line_segment([norm(square, 0.2, 0.5), norm(square, 0.8, 0.5)], stroke);
        }
        Icon::Trash => {
            painter.line_segment([norm(square, 0.15, 0.28), norm(square, 0.85, 0.28)], stroke);
            polyline(
                painter,
                square,
                &[(0.36, 0.28), (0.38, 0.16), (0.62, 0.16), (0.64, 0.28)],
                thin,
            );
            polyline(
                painter,
                square,
                &[(0.24, 0.28), (0.3, 0.86), (0.7, 0.86), (0.76, 0.28)],
                stroke,
            );
            painter.line_segment([norm(square, 0.42, 0.42), norm(square, 0.44, 0.72)], thin);
            painter.line_segment([norm(square, 0.58, 0.42), norm(square, 0.56, 0.72)], thin);
        }
        Icon::ChevronRight => {
            polyline(
                painter,
                square,
                &[(0.36, 0.2), (0.68, 0.5), (0.36, 0.8)],
                stroke,
            );
        }
        Icon::Refresh => {
            let points = arc_points(0.5, 0.5, 0.31, 35.0, 330.0, 28);
            polyline(painter, square, &points, stroke);
            let end = points.last().copied().unwrap_or((0.7, 0.73));
            polyline(
                painter,
                square,
                &[
                    (end.0 - 0.16, end.1 - 0.08),
                    end,
                    (end.0 + 0.07, end.1 - 0.16),
                ],
                stroke,
            );
        }
        Icon::Shield => {
            polyline(
                painter,
                square,
                &[
                    (0.5, 0.12),
                    (0.82, 0.24),
                    (0.8, 0.55),
                    (0.68, 0.75),
                    (0.5, 0.89),
                    (0.32, 0.75),
                    (0.2, 0.55),
                    (0.18, 0.24),
                    (0.5, 0.12),
                ],
                stroke,
            );
            polyline(
                painter,
                square,
                &[(0.34, 0.5), (0.46, 0.62), (0.67, 0.37)],
                thin,
            );
        }
        Icon::Bolt => {
            let points: Vec<Pos2> = [
                (0.56, 0.09),
                (0.24, 0.55),
                (0.47, 0.55),
                (0.4, 0.91),
                (0.77, 0.43),
                (0.53, 0.43),
            ]
            .iter()
            .map(|(x, y)| norm(square, *x, *y))
            .collect();
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        Icon::Clock => {
            circle_stroke(painter, square, 0.5, 0.5, 0.35, stroke);
            polyline(
                painter,
                square,
                &[(0.5, 0.28), (0.5, 0.51), (0.67, 0.62)],
                stroke,
            );
        }
        Icon::Search => {
            circle_stroke(painter, square, 0.43, 0.43, 0.24, stroke);
            painter.line_segment([norm(square, 0.61, 0.61), norm(square, 0.84, 0.84)], stroke);
        }
        Icon::Upload => {
            painter.line_segment([norm(square, 0.5, 0.16), norm(square, 0.5, 0.64)], stroke);
            polyline(
                painter,
                square,
                &[(0.31, 0.35), (0.5, 0.16), (0.69, 0.35)],
                stroke,
            );
            polyline(
                painter,
                square,
                &[(0.16, 0.67), (0.16, 0.85), (0.84, 0.85), (0.84, 0.67)],
                stroke,
            );
        }
        Icon::Download => {
            painter.line_segment([norm(square, 0.5, 0.16), norm(square, 0.5, 0.64)], stroke);
            polyline(
                painter,
                square,
                &[(0.31, 0.46), (0.5, 0.65), (0.69, 0.46)],
                stroke,
            );
            polyline(
                painter,
                square,
                &[(0.16, 0.67), (0.16, 0.85), (0.84, 0.85), (0.84, 0.67)],
                stroke,
            );
        }
        Icon::Info => {
            circle_stroke(painter, square, 0.5, 0.5, 0.36, stroke);
            painter.circle_filled(norm(square, 0.5, 0.32), scale * 0.048, color);
            painter.line_segment([norm(square, 0.5, 0.45), norm(square, 0.5, 0.7)], stroke);
        }
        Icon::Alert => {
            polyline(
                painter,
                square,
                &[(0.5, 0.12), (0.9, 0.84), (0.1, 0.84), (0.5, 0.12)],
                stroke,
            );
            painter.line_segment([norm(square, 0.5, 0.39), norm(square, 0.5, 0.61)], stroke);
            painter.circle_filled(norm(square, 0.5, 0.72), scale * 0.045, color);
        }
        Icon::External => {
            polyline(
                painter,
                square,
                &[(0.44, 0.2), (0.2, 0.2), (0.2, 0.8), (0.8, 0.8), (0.8, 0.56)],
                stroke,
            );
            painter.line_segment([norm(square, 0.5, 0.5), norm(square, 0.84, 0.16)], stroke);
            polyline(
                painter,
                square,
                &[(0.62, 0.16), (0.84, 0.16), (0.84, 0.38)],
                stroke,
            );
        }
        Icon::Spark => {
            polyline(
                painter,
                square,
                &[
                    (0.5, 0.09),
                    (0.58, 0.42),
                    (0.91, 0.5),
                    (0.58, 0.58),
                    (0.5, 0.91),
                    (0.42, 0.58),
                    (0.09, 0.5),
                    (0.42, 0.42),
                    (0.5, 0.09),
                ],
                stroke,
            );
        }
    }
}

pub fn icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_icon(ui.painter(), icon, rect, color);
    response
}

pub fn paint_connector_icon(painter: &Painter, kind: ConnectorIcon, rect: Rect, fallback: Color32) {
    let scale = rect.width().min(rect.height());
    let square = Rect::from_center_size(rect.center(), Vec2::splat(scale));
    let stroke_w = (scale * 0.08).clamp(1.4, 2.2);
    match kind {
        ConnectorIcon::LocalFolder => {
            paint_icon(painter, Icon::Drive, square, fallback);
        }
        ConnectorIcon::GoogleDrive => {
            // Monochrome geometric Drive-inspired triangle, drawn in segments
            // with Google's brand palette.
            let blue = Color32::from_rgb(66, 133, 244);
            let green = Color32::from_rgb(52, 168, 83);
            let yellow = Color32::from_rgb(251, 188, 5);
            let red = Color32::from_rgb(234, 67, 53);
            let top = norm(square, 0.5, 0.16);
            let left = norm(square, 0.11, 0.82);
            let right = norm(square, 0.89, 0.82);
            let left_inner = norm(square, 0.52, 0.82);
            let right_inner = norm(square, 0.73, 0.5);
            let left_upper = norm(square, 0.38, 0.49);
            let stroke = Stroke::new(stroke_w, blue);
            painter.line_segment([top, left_upper], stroke);
            painter.line_segment([left_upper, right_inner], Stroke::new(stroke_w, yellow));
            painter.line_segment([left, left_inner], Stroke::new(stroke_w, green));
            painter.line_segment([left_inner, right], Stroke::new(stroke_w, green));
            painter.line_segment([right_inner, right], Stroke::new(stroke_w, blue));
            painter.line_segment([left_upper, left], Stroke::new(stroke_w, red));
            painter.line_segment([top, norm(square, 0.5, 0.16)], Stroke::new(stroke_w, blue));
        }
        ConnectorIcon::OneDrive => {
            let blue = Color32::from_rgb(74, 155, 255);
            paint_icon(painter, Icon::Cloud, square, blue);
        }
        ConnectorIcon::Dropbox => {
            let blue = Color32::from_rgb(57, 132, 255);
            let stroke = Stroke::new(stroke_w, blue);
            let diamond = |cx: f32, cy: f32, rx: f32, ry: f32| {
                vec![
                    norm(square, cx, cy - ry),
                    norm(square, cx + rx, cy),
                    norm(square, cx, cy + ry),
                    norm(square, cx - rx, cy),
                    norm(square, cx, cy - ry),
                ]
            };
            polyline(
                painter,
                square,
                &[(0.27, 0.37), (0.5, 0.53), (0.73, 0.37)],
                Stroke::new(stroke_w, blue),
            );
            for points in [
                diamond(0.28, 0.34, 0.17, 0.17),
                diamond(0.72, 0.34, 0.17, 0.17),
            ] {
                let positions: Vec<Pos2> = points;
                painter.add(Shape::line(positions, stroke));
            }
            let bottom = stroke;
            polyline(
                painter,
                square,
                &[(0.36, 0.66), (0.5, 0.76), (0.64, 0.66)],
                bottom,
            );
        }
    }
}
