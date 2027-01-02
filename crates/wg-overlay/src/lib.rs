pub mod controller;
pub mod foreground;
pub mod hotkey;
pub mod layout;
pub mod png_export;
pub mod renderer;

pub use controller::{
    should_show_for_foreground, OverlayController, OverlayError, OverlayEvent, OverlayOptions,
};
pub use foreground::{
    classify_foreground, classify_foreground_pure, intersect_rect, is_desktop_or_shell_window,
    is_rect_fullscreen, is_shell_host_exe, is_window_cloaked, list_connected_monitors,
    monitor_device_name_for_hwnd, monitor_dpi_for_hwnd, monitor_rect_for_hwnd,
    monitor_rect_for_name, monitor_work_rect_for_hwnd, root_owner, window_class_name,
    window_cloaked_flags, window_frame_rect, ForegroundKind, ForegroundSnapshot,
};
pub use hotkey::{parse_hotkey, HotKeyParseError, HotKeySpec};
pub use layout::{
    build_scene, build_scene_scaled, build_scene_with_measurer, clamp_font_size_delta,
    clamp_frame_time_ms, clamp_scale, compute_offsets_from_origin, compute_overlay_origin,
    effective_font_size_delta, font_role_base_px, font_role_px, fps_color, keep_snapped_rect,
    resolve_text_edge, select_primary_gpu, snap_rect_to_bounds, temp_color, touching_edges,
    AlertGlow, AlertUnderline, ApproxMeasurer, CoreBarItem, DrawBar, DrawBarGrid, DrawDivider,
    DrawGraph, DrawLabel, DrawPill, Edges, FontRole, OverlayScene, RectF, RectI, RgbaColor,
    TextAlign, TextMeasurer, EDGE_SNAP_DISTANCE_PX, FRAME_TIME_GRAPH_CAP_MS, MAX_FONT_SIZE_DELTA,
    MAX_OVERLAY_OFFSET, MAX_OVERLAY_SCALE, MIN_FONT_PX, MIN_FONT_SIZE_DELTA, MIN_OVERLAY_OFFSET,
    MIN_OVERLAY_SCALE,
};
pub use png_export::{encode_rgba_png, write_rgba_png};
pub use renderer::{
    list_available_hud_fonts, Backdrop, DWriteMeasurer, DibSurface, OverlayRenderer,
};
pub use wg_core::config::{
    AnchorPosition, HudItemConfig, OverlayConfig, OverlayPreset, TextEdgeStyle, ThresholdColors,
};
