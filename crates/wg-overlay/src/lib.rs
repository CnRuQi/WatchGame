pub mod controller;
pub mod hotkey;
pub mod layout;
pub mod renderer;

pub use controller::{OverlayController, OverlayError, OverlayEvent, OverlayOptions};
pub use hotkey::{parse_hotkey, HotKeyParseError, HotKeySpec};
pub use layout::{
    build_scene, clamp_frame_time_ms, clamp_scale, compute_offsets_from_origin,
    compute_overlay_origin, fps_color, select_primary_gpu, temp_color, DrawBar, DrawDivider,
    DrawGraph, DrawLabel, FontRole, OverlayScene, RectF, RectI, RgbaColor, TextAlign,
    FRAME_TIME_GRAPH_CAP_MS, MAX_OVERLAY_SCALE, MIN_OVERLAY_SCALE,
};
pub use renderer::{DibSurface, OverlayRenderer};
pub use wg_core::config::{
    AnchorPosition, HudItemConfig, OverlayConfig, OverlayPreset, ThresholdColors,
};
