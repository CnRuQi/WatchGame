use std::mem::{offset_of, size_of};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crossbeam_channel::unbounded;
use wg_core::config::GameDetectionConfig;
use wg_core::handle::{current_process_handle_count, is_current_process_elevated};
use wg_core::model::{EtwStatus, PresentMode, RenderApi, SessionEndReason, FRAME_TIME_HISTORY_CAP};
use wg_core::window_rules::{
    is_shell_or_desktop_class, presenting_process_from_children, UWP_CORE_CLASS, UWP_FRAME_CLASS,
};
use wg_fps::{
    classify_etw_event, compute_frametime_histogram, compute_lows_from_intervals, current_qpc_ns,
    decode_event_userdata, effective_etw_session_name, find_child_pids,
    has_strong_3d_evidence_with_window, is_likely_game_jvm, is_maximized_captioned_style,
    is_maximized_captioned_window, is_window_on_virtual_display, qpc_to_ns, quantile_r8,
    query_process_window_title, query_qpc_frequency, query_window_title, scan_for_game,
    should_allow_auto_session, stop_orphan_etw_session, window_monitor_coverage, BenchmarkCapture,
    DecodedEventUserData, EtwEventKind, EtwFpsEngine, EventIdFilter, FpsTracker,
    HeuristicAutoDetectState, HeuristicCandidate, PresentPairingState, SessionEvent,
    SessionManager, SessionStatsAccumulator, TracePropertiesBuffer, API_DEDUP_WINDOW_NS,
    BENCHMARK_SAMPLE_CAP, D3D9_PROVIDER_GUID, D3DPRESENT_DONOTFLIP, D3DPRESENT_FORCEIMMEDIATE,
    DEFAULT_ETW_PROVIDERS, DWM_CORE_PROVIDER_GUID, DXGI_PRESENT_ALLOW_TEARING,
    DXGI_PRESENT_DO_NOT_SEQUENCE, DXGI_PRESENT_TEST, DXGI_PROVIDER_GUID,
    DXGI_STATUS_MODE_CHANGE_IN_PROGRESS, DXGI_STATUS_NO_DESKTOP_ACCESS, DXGI_STATUS_OCCLUDED,
    DXGKRNL_BLIT_FALLBACK_CHAIN_BIT, DXGKRNL_FALLBACK_CHAIN_BIT, DXGKRNL_PROVIDER_GUID,
    D3DKMT_PRESENT_FLIP, D3DKMT_PRESENT_FLIP_DO_NOT_FLIP,
    D3DKMT_PRESENT_PRESENT_HISTORY_TOKEN_ONLY, ETW_FLUSH_TIMER_MS, ETW_IDLE_FLUSH_TIMER_MS,
    ETW_LOG_FILE_MODE, ETW_MAX_BUFFERS, ETW_MIN_BUFFERS, ETW_PROCESS_TRACE_MODE, ETW_SESSION_NAME,
    EVENT_HEADER_FLAG_32_BIT_HEADER, EVENT_HEADER_FLAG_64_BIT_HEADER,
    EVENT_ID_D3D9_PRESENT_START, EVENT_ID_D3D9_PRESENT_STOP, EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED,
    EVENT_ID_DWM_OVERLAY_PRESENT_START, EVENT_ID_DWM_PRESENT, EVENT_ID_DWM_SCHEDULE_PRESENT_START,
    EVENT_ID_DXGI_PRESENT_MPO_START, EVENT_ID_DXGI_PRESENT_MPO_STOP, EVENT_ID_DXGI_PRESENT_START,
    EVENT_ID_DXGI_PRESENT_STOP, EVENT_ID_DXGKRNL_BLIT, EVENT_ID_DXGKRNL_FLIP,
    EVENT_ID_DXGKRNL_INDEPENDENT_FLIP, EVENT_ID_DXGKRNL_MMIO_FLIP, EVENT_ID_DXGKRNL_PRESENT,
    EVENT_ID_WIN32K_TOKEN_STATE_CHANGED, EVENT_ID_WIN32K_TOKEN_SURFACE,
    EVENT_TRACE_USE_MS_FLUSH_TIMER, FRAME_QUEUE_CAP, HEURISTIC_COVERAGE_THRESHOLD,
    HEURISTIC_IDLE_TIMEOUT, HEURISTIC_MIN_FPS, HEURISTIC_MIN_SAMPLES, JVM_GAME_MIN_PRESENT_FRAMES,
    KW_DXGKRNL_PRESENT, MAX_EVENT_IDS, PROCESS_TRACE_MODE_RAW_TIMESTAMP, STALE_STREAM_TIMEOUT_NS,
    S_PRESENT_OCCLUDED, WIN32K_PROVIDER_GUID, WS_CAPTION_MASK,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Diagnostics::Etw::{
    EVENT_FILTER_EVENT_ID, EVENT_TRACE_REAL_TIME_MODE, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME,
};
use windows::Win32::System::Performance::QueryPerformanceCounter;

fn assert_approx(actual: f32, expected: f32, tol: f32, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: expected {expected} +/- {tol}, got {actual} (diff={diff})"
    );
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_ptr(buf: &mut Vec<u8>, v: u64, is_32bit: bool) {
    if is_32bit {
        buf.extend_from_slice(&(v as u32).to_le_bytes());
    } else {
        buf.extend_from_slice(&v.to_le_bytes());
    }
}

fn make_dxgi_start_bytes(swapchain: u64, flags: u32, sync_interval: u32, is_32bit: bool) -> Vec<u8> {
    let mut b = Vec::new();
    push_ptr(&mut b, swapchain, is_32bit);
    push_u32(&mut b, flags);
    push_u32(&mut b, sync_interval);
    b
}

fn make_stop_bytes(result: u32) -> Vec<u8> {
    result.to_le_bytes().to_vec()
}

fn make_d3d9_start_bytes(swapchain: u64, flags: u32, is_32bit: bool) -> Vec<u8> {
    let mut b = Vec::new();
    push_ptr(&mut b, swapchain, is_32bit);
    push_u32(&mut b, flags);
    b
}

fn make_dxgkrnl_184_bytes(
    h_context: u32,
    h_window: u64,
    vid_pn_source_id: u32,
    flip_interval: u32,
    flags: u32,
    return_status: u32,
    is_32bit: bool,
) -> Vec<u8> {
    let mut b = Vec::new();
    push_u32(&mut b, h_context);
    // Packed: hWindow starts immediately at offset 4 even for 64-bit events!
    push_ptr(&mut b, h_window, is_32bit);
    push_u32(&mut b, vid_pn_source_id);
    push_u32(&mut b, flip_interval);
    push_u32(&mut b, flags);
    push_u32(&mut b, return_status);
    b
}

// =========================================================================
// Required §5.1 Test 1: userdata_decode_dxgi_d3d9_32_and_64
// =========================================================================
#[test]
fn userdata_decode_dxgi_d3d9_32_and_64() {
    for (is_32bit, hdr_flag) in [
        (true, EVENT_HEADER_FLAG_32_BIT_HEADER),
        (false, EVENT_HEADER_FLAG_64_BIT_HEADER),
    ] {
        let sc = if is_32bit {
            0xDEAD_BEEF
        } else {
            0x0000_7FF6_1234_5678
        };

        // DXGI 42 & 55
        let dxgi_start = make_dxgi_start_bytes(sc, DXGI_PRESENT_ALLOW_TEARING, 0, is_32bit);
        for id in [EVENT_ID_DXGI_PRESENT_START, EVENT_ID_DXGI_PRESENT_MPO_START] {
            assert_eq!(
                decode_event_userdata(&DXGI_PROVIDER_GUID, id, hdr_flag, &dxgi_start),
                Some(DecodedEventUserData::DxgiPresentStart {
                    swapchain: sc,
                    flags: DXGI_PRESENT_ALLOW_TEARING,
                    sync_interval: 0,
                })
            );
        }
        // DXGI 43 & 56
        let stop_ok = make_stop_bytes(0);
        for id in [EVENT_ID_DXGI_PRESENT_STOP, EVENT_ID_DXGI_PRESENT_MPO_STOP] {
            assert_eq!(
                decode_event_userdata(&DXGI_PROVIDER_GUID, id, hdr_flag, &stop_ok),
                Some(DecodedEventUserData::DxgiPresentStop { result: 0 })
            );
        }

        // D3D9 1 & 2
        let d3d9_flags = D3DPRESENT_DONOTFLIP | D3DPRESENT_FORCEIMMEDIATE;
        let d3d9_start = make_d3d9_start_bytes(sc, d3d9_flags, is_32bit);
        assert_eq!(
            decode_event_userdata(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_START, hdr_flag, &d3d9_start),
            Some(DecodedEventUserData::D3D9PresentStart {
                swapchain: sc,
                flags: d3d9_flags,
                mapped_dxgi_flags: DXGI_PRESENT_DO_NOT_SEQUENCE,
                sync_interval: 0,
            })
        );
        assert_eq!(
            decode_event_userdata(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_STOP, hdr_flag, &make_stop_bytes(S_PRESENT_OCCLUDED)),
            Some(DecodedEventUserData::D3D9PresentStop {
                result: S_PRESENT_OCCLUDED,
            })
        );

        // DxgKrnl 184 packed layout (64-bit hWindow MUST sit at byte offset 4, NOT 8!)
        let hwnd = if is_32bit {
            0x0012_3456
        } else {
            0x0000_0000_0045_6789
        };
        let dxgk184 = make_dxgkrnl_184_bytes(0x77, hwnd, 1, 2, 0x2000_0000, 0, is_32bit);
        assert_eq!(dxgk184.len(), if is_32bit { 24 } else { 28 });
        if !is_32bit {
            assert_eq!(u64::from_le_bytes(dxgk184[4..12].try_into().unwrap()), hwnd);
        }
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_PRESENT, hdr_flag, &dxgk184),
            Some(DecodedEventUserData::DxgKrnlPresentInfo {
                h_context: 0x77,
                h_window: hwnd,
                vid_pn_source_id: 1,
                flip_interval: 2,
                flags: 0x2000_0000,
                return_status: 0,
            })
        );

        // DxgKrnl 168 Flip_Info
        let mut flip = Vec::new();
        push_ptr(&mut flip, 0x1111, is_32bit); // pDmaBuffer
        push_u32(&mut flip, 0); // VidPnSourceId
        push_ptr(&mut flip, 0x2222, is_32bit); // FlipToAllocation
        push_u32(&mut flip, 1); // FlipInterval
        push_u32(&mut flip, 0); // FlipWithNoWait
        push_u32(&mut flip, 1); // MMIOFlip
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_FLIP, hdr_flag, &flip),
            Some(DecodedEventUserData::DxgKrnlFlipInfo {
                flip_interval: 1,
                mmio_flip: true,
            })
        );

        // DxgKrnl 266 IndependentFlip_Info
        let mut iflip = Vec::new();
        push_ptr(&mut iflip, 0x3333, is_32bit); // hContext
        push_u32(&mut iflip, 42); // SubmitSequence
        push_u32(&mut iflip, 0); // VidPnSourceId
        push_ptr(&mut iflip, 0x4444, is_32bit); // FlipToAllocation
        push_u32(&mut iflip, 0); // FlipInterval
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_INDEPENDENT_FLIP, hdr_flag, &iflip),
            Some(DecodedEventUserData::DxgKrnlIndependentFlipInfo {
                submit_sequence: 42,
                flip_interval: 0,
            })
        );

        // DxgKrnl 116 MMIOFlip_Info
        let mut mmio = Vec::new();
        push_ptr(&mut mmio, 0x10, is_32bit); // pDxgAdapter
        push_u32(&mut mmio, 2); // VidPnSourceId
        push_u32(&mut mmio, 99); // FlipSubmitSequence
        push_ptr(&mut mmio, 0x20, is_32bit); // FlipToDriverAllocation
        push_u64(&mut mmio, 0xABCD); // FlipToPhysicalAddress
        push_u32(&mut mmio, 1); // FlipToSegmentId
        push_u32(&mut mmio, 5); // FlipPresentId
        push_u32(&mut mmio, 1); // FlipPhysicalAdapterMask
        push_u32(&mut mmio, 0x2); // Flags (FlipImmediate)
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_MMIO_FLIP, hdr_flag, &mmio),
            Some(DecodedEventUserData::DxgKrnlMmioFlipInfo {
                vid_pn_source_id: 2,
                submit_sequence: 99,
                flags: 0x2,
            })
        );

        // Win32k 201 TokenCompositionSurfaceObject_Info (v1)
        let mut w201 = Vec::new();
        push_ptr(&mut w201, 1, is_32bit); // pToken
        push_ptr(&mut w201, 2, is_32bit); // pCompositionSurfaceObject
        push_u32(&mut w201, 3); // SwapChainIndex
        push_u64(&mut w201, 4); // PresentCount
        push_u64(&mut w201, 5); // CompositionSurfaceLuid
        push_u64(&mut w201, 6); // BindId
        push_u32(&mut w201, 0); // FlipInterval
        push_u32(&mut w201, 1920); // DestWidth
        push_u32(&mut w201, 1080); // DestHeight
        assert_eq!(
            decode_event_userdata(&WIN32K_PROVIDER_GUID, EVENT_ID_WIN32K_TOKEN_SURFACE, hdr_flag, &w201),
            Some(DecodedEventUserData::Win32kTokenSurface {
                swapchain_index: 3,
                dest_width: 1920,
                dest_height: 1080,
            })
        );

        // Win32k 301 TokenStateChanged_Info (v1)
        let mut w301 = Vec::new();
        push_ptr(&mut w301, 0x5555, is_32bit); // pCompositionSurfaceObject
        push_u32(&mut w301, 0); // SwapChainIndex
        push_u32(&mut w301, 10); // PresentCount
        push_u64(&mut w301, 20); // FenceValue
        push_u32(&mut w301, 3); // NewState = InFrame
        push_u32(&mut w301, 1); // IndependentFlip = TRUE
        assert_eq!(
            decode_event_userdata(&WIN32K_PROVIDER_GUID, EVENT_ID_WIN32K_TOKEN_STATE_CHANGED, hdr_flag, &w301),
            Some(DecodedEventUserData::Win32kTokenStateChanged {
                new_state: 3,
                independent_flip: true,
            })
        );

        // Truncated buffers must return None without panicking
        assert_eq!(
            decode_event_userdata(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_START, hdr_flag, &dxgi_start[..3]),
            None
        );
        assert_eq!(
            decode_event_userdata(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_START, hdr_flag, &d3d9_start[..3]),
            None
        );
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_PRESENT, hdr_flag, &dxgk184[..10]),
            None
        );
        assert_eq!(
            decode_event_userdata(&WIN32K_PROVIDER_GUID, EVENT_ID_WIN32K_TOKEN_SURFACE, hdr_flag, &w201[..12]),
            None
        );
        assert_eq!(
            decode_event_userdata(&WIN32K_PROVIDER_GUID, EVENT_ID_WIN32K_TOKEN_STATE_CHANGED, hdr_flag, &w301[..8]),
            None
        );
    }
}

// =========================================================================
// Required §5.1 Test 2: present_start_stop_pairing_and_filtering
// =========================================================================
#[test]
fn present_start_stop_pairing_and_filtering() {
    let mut pairing = PresentPairingState::new();
    let mut tracker = FpsTracker::new();
    let pid = 5001u32;
    let tid = 77u32;
    let sc = 0x0000_7FF6_ABCD_0000u64;
    let f64 = EVENT_HEADER_FLAG_64_BIT_HEADER;

    // 1. DXGI_PRESENT_TEST must be dropped and never enter pending_by_tid.
    assert!(!pairing.process_raw_event(
        &DXGI_PROVIDER_GUID,
        EVENT_ID_DXGI_PRESENT_START,
        f64,
        0,
        pid,
        tid,
        1_000_000_000,
        &make_dxgi_start_bytes(sc, DXGI_PRESENT_TEST, 0, false),
        &mut tracker,
    ));
    assert_eq!(pairing.pending_count(), 0);
    assert_eq!(pairing.filtered_test_presents, 1);

    // 2. Start(42) -> Stop(43, S_OK) counts exactly 1 frame using Start's timestamp.
    assert!(!pairing.process_raw_event(
        &DXGI_PROVIDER_GUID,
        EVENT_ID_DXGI_PRESENT_START,
        f64,
        0,
        pid,
        tid,
        10_000_000_000,
        &make_dxgi_start_bytes(sc, 0, 1, false),
        &mut tracker,
    ));
    assert!(pairing.process_raw_event(
        &DXGI_PROVIDER_GUID,
        EVENT_ID_DXGI_PRESENT_STOP,
        f64,
        0,
        pid,
        tid,
        10_005_000_000,
        &make_stop_bytes(0),
        &mut tracker,
    ));
    assert_eq!(pairing.present_events, 1);
    let recent = tracker.recent_presenting_pids(10_006_000_000, 1_000_000_000);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].last_ts_ns, 10_000_000_000);

    // 3. Invisible/failed DXGI Stop codes produce 0 frames.
    for (idx, hr) in [
        DXGI_STATUS_OCCLUDED,
        0x8000_4005u32, // E_FAIL
        DXGI_STATUS_NO_DESKTOP_ACCESS,
        DXGI_STATUS_MODE_CHANGE_IN_PROGRESS,
    ]
    .iter()
    .enumerate()
    {
        let ts = 10_100_000_000 + (idx as u64) * 16_000_000;
        pairing.process_raw_event(
            &DXGI_PROVIDER_GUID,
            EVENT_ID_DXGI_PRESENT_START,
            f64,
            0,
            pid,
            tid,
            ts,
            &make_dxgi_start_bytes(sc, 0, 0, false),
            &mut tracker,
        );
        assert!(!pairing.process_raw_event(
            &DXGI_PROVIDER_GUID,
            EVENT_ID_DXGI_PRESENT_STOP,
            f64,
            0,
            pid,
            tid,
            ts + 1_000_000,
            &make_stop_bytes(*hr),
            &mut tracker,
        ));
    }
    assert_eq!(pairing.present_events, 1);
    assert_eq!(pairing.filtered_invisible_stops, 4);

    // 4. D3D9 Start(1) -> Stop(2, S_PRESENT_OCCLUDED) produces 0 frames.
    pairing.process_raw_event(
        &D3D9_PROVIDER_GUID,
        EVENT_ID_D3D9_PRESENT_START,
        f64,
        0,
        pid,
        tid,
        10_200_000_000,
        &make_d3d9_start_bytes(sc, 0, false),
        &mut tracker,
    );
    assert!(!pairing.process_raw_event(
        &D3D9_PROVIDER_GUID,
        EVENT_ID_D3D9_PRESENT_STOP,
        f64,
        0,
        pid,
        tid,
        10_201_000_000,
        &make_stop_bytes(S_PRESENT_OCCLUDED),
        &mut tracker,
    ));
    assert_eq!(pairing.present_events, 1);

    // 5. DxgKrnl 184 ReturnStatus != 0 or TokenOnly/DoNotFlip filtered out.
    let fb_pid = 5002u32;
    assert!(!pairing.process_raw_event(
        &DXGKRNL_PROVIDER_GUID,
        EVENT_ID_DXGKRNL_PRESENT,
        f64,
        1,
        fb_pid,
        tid,
        10_300_000_000,
        &make_dxgkrnl_184_bytes(1, 0x999, 0, 1, 0, 0xC000_0001, false),
        &mut tracker,
    ));
    assert!(!pairing.process_raw_event(
        &DXGKRNL_PROVIDER_GUID,
        EVENT_ID_DXGKRNL_PRESENT,
        f64,
        1,
        fb_pid,
        tid,
        10_316_000_000,
        &make_dxgkrnl_184_bytes(1, 0x999, 0, 1, D3DKMT_PRESENT_PRESENT_HISTORY_TOKEN_ONLY, 0, false),
        &mut tracker,
    ));
    assert!(!pairing.process_raw_event(
        &DXGKRNL_PROVIDER_GUID,
        EVENT_ID_DXGKRNL_PRESENT,
        f64,
        1,
        fb_pid,
        tid,
        10_320_000_000,
        &make_dxgkrnl_184_bytes(1, 0x999, 0, 1, D3DKMT_PRESENT_FLIP_DO_NOT_FLIP, 0, false),
        &mut tracker,
    ));
    // Valid DxgKrnl 184 fallback on a PID without DXGI/D3D9 succeeds with high-bit chain tag.
    assert!(pairing.process_raw_event(
        &DXGKRNL_PROVIDER_GUID,
        EVENT_ID_DXGKRNL_PRESENT,
        f64,
        1,
        fb_pid,
        tid,
        10_332_000_000,
        &make_dxgkrnl_184_bytes(1, 0x999, 0, 1, 0, 0, false),
        &mut tracker,
    ));
    assert_eq!(pairing.dxgkrnl_fallback_events, 1);
    let fb_recent = tracker.recent_presenting_pids(10_340_000_000, 1_000_000_000);
    let fb_entry = fb_recent.iter().find(|p| p.pid == fb_pid).unwrap();
    assert_eq!(fb_entry.primary_swapchain, Some(DXGKRNL_FALLBACK_CHAIN_BIT | 0x999));

    // 6. Two consecutive Starts dropping first Stop -> unpaired_starts increments & 2nd pairs cleanly.
    let unpaired_before = pairing.unpaired_starts;
    pairing.process_raw_event(
        &DXGI_PROVIDER_GUID,
        EVENT_ID_DXGI_PRESENT_START,
        f64,
        0,
        pid,
        tid,
        10_400_000_000,
        &make_dxgi_start_bytes(sc, 0, 0, false),
        &mut tracker,
    );
    pairing.process_raw_event(
        &DXGI_PROVIDER_GUID,
        EVENT_ID_DXGI_PRESENT_START,
        f64,
        0,
        pid,
        tid,
        10_416_000_000,
        &make_dxgi_start_bytes(sc, 0, 0, false),
        &mut tracker,
    );
    assert_eq!(pairing.unpaired_starts, unpaired_before + 1);
    assert!(pairing.process_raw_event(
        &DXGI_PROVIDER_GUID,
        EVENT_ID_DXGI_PRESENT_STOP,
        f64,
        0,
        pid,
        tid,
        10_418_000_000,
        &make_stop_bytes(0),
        &mut tracker,
    ));
    let recent_after = tracker.recent_presenting_pids(10_420_000_000, 1_000_000_000);
    let dxgi_entry = recent_after.iter().find(|p| p.pid == pid).unwrap();
    assert_eq!(dxgi_entry.last_ts_ns, 10_416_000_000);
}

// =========================================================================
// Required §5.1 Test 3: event_id_filter_layout_and_bounds
// =========================================================================
#[test]
fn event_id_filter_layout_and_bounds() {
    let filter = EventIdFilter::new(&[0xB8, 0x11]).expect("2 ids fit");
    assert_eq!(filter.header.FilterIn.0, 1);
    assert_eq!(filter.header.Count, 2);
    assert_eq!(filter.header.Events, [0xB8]);
    assert_eq!(filter.more.first(), Some(&0x11));
    assert_eq!(
        offset_of!(EventIdFilter, more),
        offset_of!(EventIdFilter, header) + offset_of!(EVENT_FILTER_EVENT_ID, Events) + size_of::<u16>(),
        "second event id must sit directly after header.Events[0]"
    );
    assert_eq!(filter.size(), 4 + 2 * 2);

    let max_ok = EventIdFilter::new(&[42; MAX_EVENT_IDS]).expect("64 ids allowed");
    assert_eq!(max_ok.header.Count as usize, MAX_EVENT_IDS);
    assert_eq!(max_ok.size() as usize, 4 + MAX_EVENT_IDS * 2);

    assert!(EventIdFilter::new(&[42; MAX_EVENT_IDS + 1]).is_err());
}

// =========================================================================
// Required §5.1 Test 4: multi_swapchain_primary_lock_and_hysteresis
// =========================================================================
#[test]
fn multi_swapchain_primary_lock_and_hysteresis() {
    let mut tracker = FpsTracker::new();
    let pid = 6001u32;
    let chain_a = 0x1000_0000u64; // 120 FPS HardwareIndependentFlip (game)
    let chain_b = 0x2000_0000u64; // 30 FPS ComposedFlip (WebView2)
    let chain_c = 0x3000_0000u64; // 144 FPS ComposedFlip (challenger)
    let base = 50_000_000_000u64;

    tracker.set_swapchain_present_mode(pid, chain_a, PresentMode::HardwareIndependentFlip);
    tracker.set_swapchain_present_mode(pid, chain_b, PresentMode::ComposedFlip);
    tracker.set_swapchain_present_mode(pid, chain_c, PresentMode::ComposedFlip);

    // Interleave chain A (120 FPS) and chain B (30 FPS) for 2 seconds.
    for i in 0..=240u64 {
        let ts = base + (i * 1_000_000_000) / 120;
        tracker.record_swapchain_present(pid, chain_a, ts, RenderApi::Dxgi, 0, 0, false);
    }
    for i in 0..=60u64 {
        let ts = base + (i * 1_000_000_000) / 30;
        tracker.record_swapchain_present(pid, chain_b, ts, RenderApi::Dxgi, 0, 1, false);
    }
    let m = tracker.snapshot(Some(pid), base + 2_000_000_000);
    assert_eq!(m.primary_swapchain, chain_a);
    assert_eq!(m.present_mode, PresentMode::HardwareIndependentFlip);
    assert_approx(m.fps, 120.0, 0.5, "primary chain isolated 120fps");
    assert_approx(m.fps_1_low, 120.0, 1.0, "primary chain stable 1% low");

    // Chain C (144 FPS ComposedFlip) bursts for 1.5s while A is still active: must NOT hijack.
    let t_burst = base + 2_000_000_000;
    for i in 1..=180u64 {
        let ts = t_burst + (i * 1_000_000_000) / 120;
        tracker.record_swapchain_present(pid, chain_a, ts, RenderApi::Dxgi, 0, 0, false);
    }
    for i in 0..=216u64 {
        let ts = t_burst + (i * 1_000_000_000) / 144;
        tracker.record_swapchain_present(pid, chain_c, ts, RenderApi::Dxgi, 0, 0, false);
    }
    let during = tracker.snapshot(Some(pid), t_burst + 1_500_000_000);
    assert_eq!(during.primary_swapchain, chain_a);

    // Stop chain A for > 1.5s while chain C keeps presenting -> immediate switch to chain C.
    let t_after_a_stop = t_burst + 1_500_000_000 + STALE_STREAM_TIMEOUT_NS + 100_000_000;
    for i in 1..=230u64 {
        let ts = t_burst + 1_500_000_000 + (i * 1_000_000_000) / 144;
        if ts <= t_after_a_stop {
            tracker.record_swapchain_present(pid, chain_c, ts, RenderApi::Dxgi, 0, 0, false);
        }
    }
    let switched = tracker.snapshot(Some(pid), t_after_a_stop);
    assert_eq!(switched.primary_swapchain, chain_c);
    assert_approx(switched.fps, 144.0, 1.0, "switched to chain C");

    // 2s hysteresis test between two equal-tier chains (60fps vs 144fps ComposedFlip).
    let pid_hyst = 6002u32;
    let slow_c = 0x4000_0000u64;
    let fast_c = 0x5000_0000u64;
    tracker.set_swapchain_present_mode(pid_hyst, slow_c, PresentMode::ComposedFlip);
    tracker.set_swapchain_present_mode(pid_hyst, fast_c, PresentMode::ComposedFlip);
    for i in 0..=60u64 {
        tracker.record_swapchain_present(
            pid_hyst,
            slow_c,
            base + (i * 1_000_000_000) / 60,
            RenderApi::Dxgi,
            0,
            1,
            false,
        );
    }
    assert_eq!(
        tracker
            .snapshot(Some(pid_hyst), base + 1_000_000_000)
            .primary_swapchain,
        slow_c
    );
    // Feed both chains over 4.5s (t = 1.0s ..= 5.5s).
    for i in 1..=270u64 {
        tracker.record_swapchain_present(
            pid_hyst,
            slow_c,
            base + 1_000_000_000 + (i * 1_000_000_000) / 60,
            RenderApi::Dxgi,
            0,
            1,
            false,
        );
    }
    for i in 1..=648u64 {
        tracker.record_swapchain_present(
            pid_hyst,
            fast_c,
            base + 1_000_000_000 + (i * 1_000_000_000) / 144,
            RenderApi::Dxgi,
            0,
            0,
            false,
        );
    }
    // At t+2.5s fast_c (216 frames / 1.5s) decisively beats slow_c (90 frames / 1.5s) -> starts 2s timer.
    assert_eq!(
        tracker
            .snapshot(Some(pid_hyst), base + 2_500_000_000)
            .primary_swapchain,
        slow_c
    );
    // At t+4.4s (1.9s < 2.0s elapsed) -> must stay locked on slow_c.
    assert_eq!(
        tracker
            .snapshot(Some(pid_hyst), base + 4_400_000_000)
            .primary_swapchain,
        slow_c
    );
    // At t+4.55s (2.05s >= 2.0s elapsed) -> now switches to fast_c.
    assert_eq!(
        tracker
            .snapshot(Some(pid_hyst), base + 4_550_000_000)
            .primary_swapchain,
        fast_c
    );

    // Known 64x64 helper chain must NOT steal lock from 1920x1080 main chain.
    let pid_size = 6003u32;
    let big = 0x6000_0000u64;
    let tiny = 0x7000_0000u64;
    tracker.set_swapchain_surface_size(pid_size, big, 1920, 1080);
    tracker.set_swapchain_surface_size(pid_size, tiny, 64, 64);
    for i in 0..=60u64 {
        let ts = base + (i * 1_000_000_000) / 60;
        tracker.record_swapchain_present(pid_size, big, ts, RenderApi::Dxgi, 0, 1, false);
    }
    for i in 0..=240u64 {
        let ts = base + (i * 1_000_000_000) / 240;
        tracker.record_swapchain_present(pid_size, tiny, ts, RenderApi::Dxgi, 0, 0, false);
    }
    assert_eq!(
        tracker.snapshot(Some(pid_size), base + 1_000_000_000).primary_swapchain,
        big
    );
}

// =========================================================================
// Required §5.1 Test 5: future_skew_guard_and_pause_gap_filtering
// =========================================================================
#[test]
fn future_skew_guard_and_pause_gap_filtering() {
    let mut tracker = FpsTracker::new();
    let pid_ok = 7001u32;
    let base = 20_000_000_000u64;

    // 10ms ahead of now_ns (< 50ms MAX_FUTURE_SKEW_NS) is accepted.
    for i in 0..=60u64 {
        tracker.record_present(pid_ok, base + (i * 1_000_000_000) / 60, RenderApi::Dxgi);
    }
    let m_ok = tracker.snapshot(Some(pid_ok), base + 990_000_000);
    assert_approx(m_ok.fps, 60.0, 0.1, "10ms future skew accepted");
    assert!(!m_ok.is_degraded);

    // 5s ahead of now_ns (clock domain mismatch regression!) must be rejected and flagged degraded.
    let pid_bad = 7002u32;
    for i in 0..=60u64 {
        tracker.record_present(
            pid_bad,
            base + 5_000_000_000 + (i * 1_000_000_000) / 60,
            RenderApi::Dxgi,
        );
    }
    let m_bad = tracker.snapshot(Some(pid_bad), base);
    assert_eq!(m_bad.fps, 0.0);
    assert!(m_bad.is_degraded);

    // A 2.0s pause gap (> PAUSE_GAP_CUTOFF_NS) must not pollute 1% / 0.1% Low or frametime history.
    let pid_pause = 7003u32;
    let mut ts = base;
    tracker.record_present(pid_pause, ts, RenderApi::Dxgi);
    for _ in 0..30 {
        ts += 16_666_667;
        tracker.record_present(pid_pause, ts, RenderApi::Dxgi);
    }
    ts += 2_000_000_000; // 2s pause (loading screen / Alt+Tab)
    tracker.record_present(pid_pause, ts, RenderApi::Dxgi);
    for _ in 0..30 {
        ts += 16_666_667;
        tracker.record_present(pid_pause, ts, RenderApi::Dxgi);
    }
    let m_pause = tracker.snapshot(Some(pid_pause), ts);
    assert_approx(m_pause.fps, 60.0, 0.5, "post-pause fps");
    assert_approx(m_pause.fps_1_low, 60.0, 0.5, "pause gap excluded from 1% low");
    assert_approx(m_pause.fps_01_low, 60.0, 0.5, "pause gap excluded from 0.1% low");
    assert!(m_pause.frame_time_history_ms.iter().all(|&dt| dt < 100.0));

    // > 1.5s without frames drops FPS to 0.
    let m_stale = tracker.snapshot(Some(pid_pause), ts + STALE_STREAM_TIMEOUT_NS + 10_000_000);
    assert_eq!(m_stale.fps, 0.0);
}

// =========================================================================
// Required §5.1 Test 6: fps_low_algorithms_and_histogram_wiring
// =========================================================================
#[test]
fn fps_low_algorithms_and_histogram_wiring() {
    let mut tracker = FpsTracker::new();
    let pid = 8001u32;
    let mut ts = 30_000_000_000u64;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    let mut raw_intervals = Vec::with_capacity(1000);
    for _ in 0..990 {
        let dt_ns = 4_000_000u64;
        ts += dt_ns;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
        raw_intervals.push(dt_ns as f64 / 1_000_000.0);
    }
    for _ in 0..9 {
        let dt_ns = 33_333_333u64;
        ts += dt_ns;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
        raw_intervals.push(dt_ns as f64 / 1_000_000.0);
    }
    let dt_ns = 100_000_000u64;
    ts += dt_ns;
    tracker.record_present(pid, ts, RenderApi::Dxgi);
    raw_intervals.push(dt_ns as f64 / 1_000_000.0);

    // Compare compute_lows_from_intervals vs CapFrameX quantile_r8.
    let mut desc = raw_intervals.clone();
    let (low1, low01) = compute_lows_from_intervals(&mut desc);
    assert_approx(low1, 25.0, 0.2, "compute_lows 1%");
    assert_approx(low01, 10.0, 0.2, "compute_lows 0.1%");

    let mut asc = raw_intervals.clone();
    asc.sort_unstable_by(|a, b| a.total_cmp(b));
    let q99 = quantile_r8(&asc, 0.99).expect("q99");
    let q999 = quantile_r8(&asc, 0.999).expect("q999");
    // R-8 interpolation at n=1000: h(0.99)=990.6633 between 4.0 and 33.3333; h(0.999)=999.6663 between 33.3333 and 100.0.
    assert_approx(q99 as f32, 23.4578, 0.05, "quantile_r8 p99");
    assert_approx(q999 as f32, 77.7556, 0.05, "quantile_r8 p99.9");

    // Incremental drain_session_frame_times_ms must return exact intervals without duplicates.
    let drained = tracker.drain_session_frame_times_ms(pid);
    assert_eq!(drained.len(), 1000);
    assert!(tracker.drain_session_frame_times_ms(pid).is_empty());

    let mut acc = SessionStatsAccumulator::new();
    for dt_ms in drained {
        acc.record_frame_time_ms(dt_ms);
    }
    let summary = acc.summarize();
    assert_approx(summary.low1_fps, 25.0, 0.3, "histogram wired 1% low");
    assert_approx(summary.low01_fps, 10.0, 0.3, "histogram wired 0.1% low");
}

// =========================================================================
// Required §5.1 Test 7: uwp_foreground_unwrap_and_heuristic_debounce
// =========================================================================
#[test]
fn uwp_foreground_unwrap_and_heuristic_debounce() {
    // UWP unwrapping via shared wg-core window rules.
    assert_eq!(
        presenting_process_from_children(100, UWP_FRAME_CLASS, &[(200, UWP_CORE_CLASS)]),
        200
    );
    assert_eq!(
        presenting_process_from_children(100, "UnrealWindow", &[(200, UWP_CORE_CLASS)]),
        100
    );
    assert!(is_shell_or_desktop_class("Progman"));
    assert!(is_shell_or_desktop_class("Shell_TrayWnd"));
    assert!(!is_shell_or_desktop_class("UnrealWindow"));

    assert_eq!(window_monitor_coverage(HWND::default()), 0.0);

    let cfg = GameDetectionConfig {
        auto_detect_foreground_3d: true,
        heuristic_enter_debounce_ms: 3000,
        ..GameDetectionConfig::default()
    };
    let mut state = HeuristicAutoDetectState::new();
    let t0 = Instant::now();
    let self_pid = 9999;

    let game_cand = HeuristicCandidate {
        pid: 1234,
        exe_name: "CustomIndieGame.exe".to_string(),
        exe_path: Some(r"D:\Games\CustomIndieGame\CustomIndieGame.exe".to_string()),
        fps: 60.0,
        sample_count: 50,
        present_mode: PresentMode::HardwareIndependentFlip,
        allows_tearing: false,
        monitor_coverage: 1.0,
        is_maximized_captioned: false,
    };

    // Debounce: 2.5s must NOT trigger, 3.0s MUST trigger.
    assert_eq!(state.evaluate_candidate(Some(&game_cand), self_pid, &cfg, t0), None);
    assert_eq!(
        state.evaluate_candidate(Some(&game_cand), self_pid, &cfg, t0 + Duration::from_millis(2500)),
        None
    );
    assert_eq!(
        state.evaluate_candidate(Some(&game_cand), self_pid, &cfg, t0 + Duration::from_millis(3000)),
        Some(1234)
    );

    // Blacklisted processes must NEVER start a heuristic session even after 10s.
    for blocked in [
        "msedgewebview2.exe",
        "explorer.exe",
        "steamwebhelper.exe",
        "WatchGame.exe",
    ] {
        let mut s = HeuristicAutoDetectState::new();
        let bad = HeuristicCandidate {
            pid: 4321,
            exe_name: blocked.to_string(),
            exe_path: None,
            fps: 120.0,
            sample_count: 120,
            present_mode: PresentMode::HardwareIndependentFlip,
            allows_tearing: true,
            monitor_coverage: 1.0,
            is_maximized_captioned: false,
        };
        assert_eq!(s.evaluate_candidate(Some(&bad), self_pid, &cfg, t0), None);
        assert_eq!(
            s.evaluate_candidate(Some(&bad), self_pid, &cfg, t0 + Duration::from_secs(10)),
            None
        );
    }

    // Idle timeout: heuristic session ends after 10s without presents; whitelist never times out.
    assert!(!state.should_end_idle_heuristic(true, true, t0 + Duration::from_secs(5)));
    assert!(!state.should_end_idle_heuristic(true, false, t0 + Duration::from_secs(10)));
    assert!(state.should_end_idle_heuristic(
        true,
        false,
        t0 + Duration::from_secs(5) + HEURISTIC_IDLE_TIMEOUT
    ));
    assert!(!state.should_end_idle_heuristic(false, false, t0 + Duration::from_secs(60)));
}

// =========================================================================
// Required §5.1 Test 8: timestamp_mode_and_dxgkrnl_win10_keyword
// =========================================================================
#[test]
fn timestamp_mode_and_dxgkrnl_win10_keyword() {
    assert_ne!(ETW_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_REAL_TIME, 0);
    assert_ne!(ETW_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_EVENT_RECORD, 0);
    assert_ne!(ETW_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_RAW_TIMESTAMP, 0);

    // Win10 + Win11 DxgKrnl keyword MUST include Base (0x1) and NEVER Performance (0x4000...).
    assert_ne!(KW_DXGKRNL_PRESENT & 0x1, 0);
    assert_eq!(KW_DXGKRNL_PRESENT & 0x4000_0000_0000_0000, 0);
    assert_eq!(KW_DXGKRNL_PRESENT, 0x0800_0001);

    let dxgkrnl_spec = DEFAULT_ETW_PROVIDERS
        .iter()
        .find(|p| p.guid == DXGKRNL_PROVIDER_GUID)
        .expect("DxgKrnl provider present");
    assert_eq!(dxgkrnl_spec.match_any_keyword, 0x0800_0001);
    assert!(
        !dxgkrnl_spec.event_ids.is_empty(),
        "DxgKrnl MUST attach an EventIdFilter"
    );
    assert!(dxgkrnl_spec.event_ids.contains(&EVENT_ID_DXGKRNL_PRESENT));

    // Verify controller properties: ms flush timer = 10ms, MinBuffers=32, MaxBuffers=512.
    assert_ne!(ETW_LOG_FILE_MODE & EVENT_TRACE_USE_MS_FLUSH_TIMER, 0);
    let props = TracePropertiesBuffer::new("WatchGame_UnitTest_Props");
    let (log_mode, flush_ms, min_bufs, max_bufs) = props.configured_params();
    assert_ne!(log_mode & EVENT_TRACE_USE_MS_FLUSH_TIMER, 0);
    assert_eq!(flush_ms, ETW_FLUSH_TIMER_MS);
    assert_eq!(flush_ms, 10);
    assert_eq!(min_bufs, ETW_MIN_BUFFERS);
    assert_eq!(min_bufs, 32);
    assert_eq!(max_bufs, ETW_MAX_BUFFERS);
    assert_eq!(max_bufs, 512);
}

// =========================================================================
// Existing regression & integration tests (preserved)
// =========================================================================
#[test]
fn fps_tracker_constant_60_and_120_fps() {
    let mut tracker = FpsTracker::new();
    let pid60 = 1001;
    let base_ns = 10_000_000_000u64;

    for i in 0..=60u64 {
        let ts = base_ns + (i * 1_000_000_000) / 60;
        assert!(tracker.record_present(pid60, ts, RenderApi::Dxgi));
    }
    let m60 = tracker.snapshot(Some(pid60), base_ns + 1_000_000_000);
    assert_approx(m60.fps, 60.0, 0.05, "60fps avg");
    assert_approx(m60.frame_time_ms, 16.6667, 0.05, "60fps frametime");
    assert_approx(m60.fps_1_low, 60.0, 0.1, "60fps 1% low");
    assert_approx(m60.fps_01_low, 60.0, 0.1, "60fps 0.1% low");
    assert_eq!(m60.frame_time_history_ms.len(), 60);
    assert_eq!(m60.render_api, RenderApi::Dxgi);

    let pid120 = 1002;
    for i in 0..=120u64 {
        let ts = base_ns + (i * 1_000_000_000) / 120;
        assert!(tracker.record_present(pid120, ts, RenderApi::D3D9));
    }
    let m120 = tracker.snapshot(Some(pid120), base_ns + 1_000_000_000);
    assert_approx(m120.fps, 120.0, 0.1, "120fps avg");
    assert_approx(m120.frame_time_ms, 8.3333, 0.05, "120fps frametime");
    assert_approx(m120.fps_1_low, 120.0, 0.2, "120fps 1% low");
    assert_eq!(m120.frame_time_history_ms.len(), FRAME_TIME_HISTORY_CAP);
}

#[test]
fn fps_tracker_stutter_spikes_lows_and_history_cap() {
    let mut tracker = FpsTracker::new();
    let pid = 2001;
    let mut ts = 20_000_000_000u64;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    for _ in 0..990 {
        ts += 4_000_000;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    for _ in 0..9 {
        ts += 33_333_333;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    ts += 100_000_000;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    let m = tracker.snapshot(Some(pid), ts);
    assert_approx(m.fps_1_low, 25.0, 0.2, "stutter 1% low");
    assert_approx(m.fps_01_low, 10.0, 0.2, "stutter 0.1% low");
    assert_eq!(m.frame_time_history_ms.len(), FRAME_TIME_HISTORY_CAP);

    tracker.reset_lows(Some(pid));
    for _ in 0..20 {
        ts += 16_666_667;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    let after_reset = tracker.snapshot(Some(pid), ts);
    assert_approx(after_reset.fps_1_low, 60.0, 0.2, "reset 1% low");
    assert_approx(after_reset.fps_01_low, 60.0, 0.2, "reset 0.1% low");
}

#[test]
fn fps_tracker_short_sequence_degradation() {
    let mut tracker = FpsTracker::new();
    let pid = 2002;
    let mut ts = 5_000_000_000u64;
    tracker.record_present(pid, ts, RenderApi::Dxgi);

    for dt in [10_000_000u64, 10_000_000, 50_000_000, 10_000_000, 10_000_000] {
        ts += dt;
        tracker.record_present(pid, ts, RenderApi::Dxgi);
    }
    let m = tracker.snapshot(Some(pid), ts);
    assert_approx(m.fps_1_low, 20.0, 0.1, "short 1% low");
    assert_approx(m.fps_01_low, 20.0, 0.1, "short 0.1% low");
}

#[test]
fn fps_tracker_capacity_cap_dedup_and_stale() {
    let mut tracker = FpsTracker::new();
    let pid = 3001;
    let base_ns = 100_000_000_000u64;

    // 9000 frames spaced 0.9ms apart => 8.1s span (inside 10s LOW_WINDOW_NS), capped at FRAME_QUEUE_CAP (8192).
    for i in 0..9000u64 {
        tracker.record_present(pid, base_ns + i * 900_000, RenderApi::Dxgi);
    }
    assert_eq!(tracker.buffered_frames(pid), FRAME_QUEUE_CAP);

    let stale_now = base_ns + 9000 * 900_000 + STALE_STREAM_TIMEOUT_NS + 1_000_000;
    let stale = tracker.snapshot(Some(pid), stale_now);
    assert_eq!(stale.fps, 0.0);

    let dxgi_pid = 3002;
    let fb_pid = 3003;
    assert!(tracker.record_present_with_source(dxgi_pid, base_ns, RenderApi::Dxgi, false));
    assert!(!tracker.record_present_with_source(
        dxgi_pid,
        base_ns + 8_000_000,
        RenderApi::Unknown,
        true
    ));
    assert!(tracker.record_present_with_source(fb_pid, base_ns, RenderApi::Unknown, true));
    assert!(tracker.record_present_with_source(
        fb_pid,
        base_ns + 16_000_000,
        RenderApi::Unknown,
        true
    ));

    let active = tracker.active_present_pids_at(base_ns + 20_000_000, 1_000_000_000);
    assert_eq!(active[0].0, fb_pid);
    assert_eq!(active[0].1, 2);
    assert!(active.iter().any(|&(p, c, _)| p == dxgi_pid && c == 1));

    tracker.remove_pid(dxgi_pid);
    assert_eq!(tracker.buffered_frames(dxgi_pid), 0);
}

#[test]
fn session_stats_accumulator_histogram_and_samples() {
    let mut hist = SessionStatsAccumulator::new();
    for _ in 0..990 {
        hist.record_frame_time_ms(10.0);
    }
    for _ in 0..9 {
        hist.record_frame_time_ms(33.33);
    }
    hist.record_frame_time_ms(100.0);
    let summary = hist.summarize();
    assert_approx(summary.low1_fps, 25.0, 0.3, "hist 1% low");
    assert_approx(summary.low01_fps, 10.0, 0.3, "hist 0.1% low");

    let mut sampled = SessionStatsAccumulator::new();
    for _ in 0..9 {
        sampled.record_sample(60.0, 50.0, 40.0);
    }
    sampled.record_sample(60.0, 20.0, 10.0);
    let s = sampled.summarize();
    assert_approx(s.avg_fps, 60.0, 0.05, "sample avg fps");
    assert_approx(s.low1_fps, 20.0, 0.05, "sample 1% low");
    assert_approx(s.low01_fps, 10.0, 0.05, "sample 0.1% low");
}

#[test]
fn etw_event_classifier_matches_verified_ids() {
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_START),
        EtwEventKind::FramePresent {
            api: RenderApi::Dxgi
        }
    );
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_MPO_START),
        EtwEventKind::FramePresent {
            api: RenderApi::Dxgi
        }
    );
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_STOP),
        EtwEventKind::Ignored
    );
    assert_eq!(
        classify_etw_event(&DXGI_PROVIDER_GUID, EVENT_ID_DXGI_PRESENT_MPO_STOP),
        EtwEventKind::Ignored
    );
    assert_eq!(
        classify_etw_event(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_START),
        EtwEventKind::FramePresent {
            api: RenderApi::D3D9
        }
    );
    assert_eq!(
        classify_etw_event(&D3D9_PROVIDER_GUID, EVENT_ID_D3D9_PRESENT_STOP),
        EtwEventKind::Ignored
    );
    assert_eq!(
        classify_etw_event(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_PRESENT),
        EtwEventKind::FallbackPresent {
            api: RenderApi::Unknown
        }
    );
    for id in [
        EVENT_ID_DWM_SCHEDULE_PRESENT_START,
        EVENT_ID_DWM_DXGI_PRESENT_SUCCEEDED,
        EVENT_ID_DWM_OVERLAY_PRESENT_START,
        EVENT_ID_DWM_PRESENT,
    ] {
        assert_eq!(
            classify_etw_event(&DWM_CORE_PROVIDER_GUID, id),
            EtwEventKind::DwmPresent
        );
    }
}

#[test]
fn etw_engine_gracefully_degrades_without_admin() {
    let _ = stop_orphan_etw_session();
    let tracker = std::sync::Arc::new(std::sync::Mutex::new(FpsTracker::new()));
    let mut engine = EtwFpsEngine::start(tracker);
    let status = engine.wait_until_initialized(Duration::from_secs(2));
    let elevated = is_current_process_elevated();
    println!("ETW status (elevated={elevated}): {status:?}");

    let health = engine.health_stats();
    if elevated {
        assert!(matches!(status, EtwStatus::Active | EtwStatus::Failed(_)));
        if status == EtwStatus::Active {
            let _ = engine.query_session_losses();
        }
    } else {
        assert_eq!(status, EtwStatus::AccessDeniedNeedsAdmin);
        assert!(!engine.is_running());
        assert_eq!(health.events_lost, 0);
        assert_eq!(engine.query_session_losses(), None);
    }

    engine.stop();
    assert!(!engine.is_running());
    drop(engine);
}

fn spawn_sleeper() -> std::process::Child {
    Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ping sleeper")
}

fn force_kill_pid(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[test]
fn session_detects_taskkill_under_1s_and_returns_handles_to_baseline() {
    let (tx, rx) = unbounded();
    let mut manager = SessionManager::new(tx);

    let mut warm = spawn_sleeper();
    let warm_pid = warm.id();
    manager
        .start_session(warm_pid, "ping.exe", None, RenderApi::Dxgi, true)
        .expect("start warm session");
    let _ = rx.recv_timeout(Duration::from_secs(1)).expect("Started");
    force_kill_pid(warm_pid);
    let _ = rx.recv_timeout(Duration::from_secs(2)).expect("Ended");
    let _ = warm.wait();
    manager.reap_ended();

    let baseline = current_process_handle_count();
    let mut max_kill_ms = 0u128;

    for iter in 0..10u32 {
        let mut child = spawn_sleeper();
        let pid = child.id();
        manager
            .start_session(pid, "ping.exe", None, RenderApi::Dxgi, true)
            .expect("start child session");

        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(SessionEvent::Started(info)) => assert_eq!(info.pid, pid),
            other => panic!("expected Started event, got {other:?}"),
        }

        let kill_started = Instant::now();
        force_kill_pid(pid);
        let ended = rx
            .recv_timeout(Duration::from_millis(1000))
            .expect("Ended event must arrive within 1000ms of taskkill /F");
        let elapsed_ms = kill_started.elapsed().as_millis();
        max_kill_ms = max_kill_ms.max(elapsed_ms);

        match ended {
            SessionEvent::Ended {
                info, end_reason, ..
            } => {
                assert_eq!(info.pid, pid);
                assert_eq!(end_reason, SessionEndReason::ProcessExited);
            }
            other => panic!("expected Ended event, got {other:?}"),
        }
        assert!(manager.active_session().is_none());
        let _ = child.wait();
        manager.reap_ended();
        println!("kill iter={iter} pid={pid} detect_ms={elapsed_ms}");
    }

    let after = current_process_handle_count();
    let delta = (after as i64) - (baseline as i64);
    println!("handle check (10 kill cycles): baseline={baseline}, after={after}, delta={delta}, max_detect_ms={max_kill_ms}");
    assert!(
        delta <= 2,
        "handle leak detected across 10 kill cycles: baseline={baseline}, after={after}, delta={delta}"
    );
}

#[test]
fn session_stop_and_drop_emit_ended_exactly_once() {
    let (tx, rx) = unbounded();
    {
        let mut manager = SessionManager::new(tx.clone());
        let mut child = spawn_sleeper();
        let pid = child.id();
        manager
            .start_session(pid, "ping.exe", None, RenderApi::Dxgi, true)
            .expect("start session");
        manager.record_session_fps(60.0, 48.0, 35.0);

        let stopped = manager.stop_active_session(SessionEndReason::UserStopped);
        assert!(matches!(
            stopped,
            Some(SessionEvent::Ended {
                end_reason: SessionEndReason::UserStopped,
                ..
            })
        ));
        assert!(manager
            .stop_active_session(SessionEndReason::AppShutdown)
            .is_none());
        drop(manager);

        force_kill_pid(pid);
        let _ = child.wait();
    }

    let events: Vec<SessionEvent> = rx.try_iter().collect();
    let started_count = events
        .iter()
        .filter(|e| matches!(e, SessionEvent::Started(_)))
        .count();
    let ended_count = events
        .iter()
        .filter(|e| matches!(e, SessionEvent::Ended { .. }))
        .count();
    assert_eq!(started_count, 1);
    assert_eq!(ended_count, 1);

    let (tx2, rx2) = unbounded();
    {
        let mut manager2 = SessionManager::new(tx2);
        manager2
            .start_mock_session("MockGame.exe")
            .expect("start mock");
    }
    let events2: Vec<SessionEvent> = rx2.try_iter().collect();
    assert_eq!(events2.len(), 2);
    assert!(matches!(
        events2[1],
        SessionEvent::Ended {
            end_reason: SessionEndReason::AppShutdown,
            ..
        }
    ));
}

#[test]
fn process_helpers_and_scan_guardrails() {
    let before = current_process_handle_count();
    for _ in 0..10 {
        let _ = find_child_pids(std::process::id()).expect("find_child_pids");
    }
    let after = current_process_handle_count();
    assert!((after as i64) - (before as i64) <= 1);

    let cfg = GameDetectionConfig::default();
    assert!(!is_window_on_virtual_display(HWND::default(), &cfg));

    let (tx, _rx) = unbounded();
    let mut manager = SessionManager::new(tx);
    let tracker = FpsTracker::new();
    let mut strict_cfg = GameDetectionConfig {
        whitelist_exes: vec![std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()],
        ..GameDetectionConfig::default()
    };
    strict_cfg.custom_game_paths.clear();
    assert!(scan_for_game(&strict_cfg, &tracker, &mut manager).is_none());
}

#[test]
fn etw_process_trace_mode_uses_raw_qpc_timestamp_scale() {
    assert_ne!(ETW_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_RAW_TIMESTAMP, 0);
    let freq = query_qpc_frequency();
    assert!(freq > 0);
    let mut counter: i64 = 0;
    unsafe { QueryPerformanceCounter(&mut counter) }.expect("QueryPerformanceCounter");
    let raw_ns = qpc_to_ns(counter, freq);
    let now_ns = current_qpc_ns();
    assert!(
        raw_ns.abs_diff(now_ns) < 50_000_000,
        "qpc_to_ns({counter}, {freq})={raw_ns} diverged from current_qpc_ns()={now_ns}"
    );
}

#[test]
fn fps_tracker_accepts_frames_slightly_ahead_of_now() {
    let mut tracker = FpsTracker::new();
    let pid = 4001;
    let base_ns = 10_000_000_000u64;
    for i in 0..=60u64 {
        let ts = base_ns + (i * 1_000_000_000) / 60;
        assert!(tracker.record_present(pid, ts, RenderApi::Dxgi));
    }
    let now_ns = base_ns + 999_000_000;
    let m = tracker.snapshot(Some(pid), now_ns);
    assert_approx(m.fps, 60.0, 0.05, "1ms ahead fps");
    assert_eq!(m.frame_time_history_ms.len(), 60);
}

#[allow(clippy::too_many_arguments)]
fn make_dxgkrnl_166_bytes(
    hwnd: u64,
    p_dma_buffer: u64,
    present_history_token: u64,
    h_source_allocation: u64,
    h_dest_allocation: u64,
    b_submit: u32,
    b_redirected_present: u32,
    is_32bit: bool,
) -> Vec<u8> {
    let mut b = Vec::new();
    push_ptr(&mut b, hwnd, is_32bit);
    push_ptr(&mut b, p_dma_buffer, is_32bit);
    push_u64(&mut b, present_history_token);
    push_ptr(&mut b, h_source_allocation, is_32bit);
    push_ptr(&mut b, h_dest_allocation, is_32bit);
    push_u32(&mut b, b_submit);
    push_u32(&mut b, b_redirected_present);
    b
}

// =========================================================================
// WatchGame v2 Step 3.3.1: JVM / Minecraft disambiguation
// =========================================================================
#[test]
fn jvm_disambiguation_blocks_idle_daemons_and_allows_games() {
    assert!(GameDetectionConfig::is_generic_jvm_exe("javaw.exe"));
    assert!(GameDetectionConfig::is_generic_jvm_exe("JAVA.EXE"));
    assert!(GameDetectionConfig::is_generic_jvm_exe(
        r"C:\Program Files\Java\jdk-21\bin\javaw.exe"
    ));
    assert!(!GameDetectionConfig::is_generic_jvm_exe("cs2.exe"));

    // Gradle / Maven / IDE / empty title with < 5 recent frames must be rejected.
    for title in [
        None,
        Some(""),
        Some("   "),
        Some("Gradle Daemon"),
        Some("Maven Build"),
        Some("IntelliJ IDEA - MyProject"),
    ] {
        for frames in 0..JVM_GAME_MIN_PRESENT_FRAMES {
            assert!(
                !is_likely_game_jvm(title, frames),
                "expected JVM title={title:?} frames={frames} to be rejected"
            );
        }
    }

    // Known Minecraft / launcher keywords pass even with 0 frames (case-insensitive).
    for title in [
        "Minecraft 1.21",
        "minecraft* 1.20.4 - Singleplayer",
        "我的世界 - 启动中",
        "LWJGL 3.3 Window",
        "Badlion Client v4",
        "Lunar Client 1.8.9",
        "FEATHER CLIENT",
    ] {
        assert!(
            is_likely_game_jvm(Some(title), 0),
            "expected JVM game title={title:?} to be allowed"
        );
    }

    // Sufficient present cadence (>= 5) passes even with unknown/empty title.
    assert!(is_likely_game_jvm(None, JVM_GAME_MIN_PRESENT_FRAMES));
    assert!(is_likely_game_jvm(Some("Custom Modpack Window"), 60));

    // should_allow_auto_session only gates generic JVM executables.
    assert!(!should_allow_auto_session("javaw.exe", None, 0));
    assert!(!should_allow_auto_session("java.exe", Some("Gradle"), 4));
    assert!(should_allow_auto_session("javaw.exe", Some("Minecraft 1.21"), 0));
    assert!(should_allow_auto_session("java.exe", None, 5));
    assert!(should_allow_auto_session("cs2.exe", None, 0));

    // Window title query helpers handle null/zero safely.
    assert_eq!(query_window_title(HWND::default()), None);
    assert_eq!(query_process_window_title(0), None);

    // SessionManager::start_auto_session intercepts non-game JVM while start_session (Pin) does not.
    let (tx, _rx) = unbounded();
    let mut manager = SessionManager::new(tx);
    let mut child = spawn_sleeper();
    let pid = child.id();

    let blocked = manager
        .start_auto_session(
            pid,
            "javaw.exe",
            Some(r"C:\Java\bin\javaw.exe".to_string()),
            RenderApi::Unknown,
            false,
            Some("Gradle Daemon"),
            0,
        )
        .expect("start_auto_session should return Ok(None)");
    assert!(blocked.is_none());
    assert!(manager.active_session().is_none());

    let allowed_title = manager
        .start_auto_session(
            pid,
            "javaw.exe",
            Some(r"C:\Java\bin\javaw.exe".to_string()),
            RenderApi::Unknown,
            false,
            Some("Minecraft 1.21"),
            0,
        )
        .expect("start_auto_session should succeed for Minecraft title");
    assert!(allowed_title.is_some());
    assert_eq!(manager.active_pid(), Some(pid));
    let _ = manager.stop_active_session(SessionEndReason::UserStopped);

    let allowed_frames = manager
        .start_auto_session(
            pid,
            "java.exe",
            Some(r"C:\Java\bin\java.exe".to_string()),
            RenderApi::Unknown,
            true,
            None,
            JVM_GAME_MIN_PRESENT_FRAMES,
        )
        .expect("start_auto_session should succeed when recent_present_frames >= 5");
    assert!(allowed_frames.is_some());
    assert!(manager.is_active_heuristic());
    let _ = manager.stop_active_session(SessionEndReason::UserStopped);

    // Manual PinTargetProcess path calls start_session directly and is never intercepted.
    let pinned = manager
        .start_session(
            pid,
            "javaw.exe",
            Some(r"C:\Java\bin\javaw.exe".to_string()),
            RenderApi::Unknown,
            false,
        )
        .expect("manual start_session must bypass JVM disambiguation");
    assert_eq!(pinned.pid, pid);
    let _ = manager.stop_active_session(SessionEndReason::UserStopped);

    force_kill_pid(pid);
    let _ = child.wait();
}

// =========================================================================
// WatchGame v2 Step 3.3.1: OpenGL wglSwapBuffers via DxgKrnl 184 / 166
// =========================================================================
#[test]
fn opengl_dxgkrnl_184_and_166_decode_and_fps_no_double_count() {
    let f64 = EVENT_HEADER_FLAG_64_BIT_HEADER;
    let base_ns = 80_000_000_000u64;
    let hwnd = 0x0012_3456u64;

    // 1. Verify DxgKrnl 166 (Blit_Info) decode for both 32-bit and 64-bit layouts.
    for (is_32bit, hdr_flag) in [
        (true, EVENT_HEADER_FLAG_32_BIT_HEADER),
        (false, EVENT_HEADER_FLAG_64_BIT_HEADER),
    ] {
        let blit_redir = make_dxgkrnl_166_bytes(hwnd, 0x11, 0x22, 0x33, 0x44, 1, 1, is_32bit);
        assert_eq!(
            blit_redir.len(),
            if is_32bit { 32 } else { 48 },
            "unexpected DxgKrnl 166 buffer length"
        );
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_BLIT, hdr_flag, &blit_redir),
            Some(DecodedEventUserData::DxgKrnlBlitInfo {
                hwnd,
                b_redirected_present: true,
            })
        );
        let blit_direct = make_dxgkrnl_166_bytes(hwnd, 0x11, 0x22, 0x33, 0x44, 1, 0, is_32bit);
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_BLIT, hdr_flag, &blit_direct),
            Some(DecodedEventUserData::DxgKrnlBlitInfo {
                hwnd,
                b_redirected_present: false,
            })
        );
        assert_eq!(
            decode_event_userdata(&DXGKRNL_PROVIDER_GUID, EVENT_ID_DXGKRNL_BLIT, hdr_flag, &blit_redir[..12]),
            None
        );
    }

    // 2. OpenGL windowed/borderless emitting ONLY DxgKrnl 166 (bRedirectedPresent=1) at 60 FPS.
    {
        let mut pairing = PresentPairingState::new();
        let mut tracker = FpsTracker::new();
        let pid = 9101u32;
        let blit_bytes = make_dxgkrnl_166_bytes(hwnd, 1, 2, 3, 4, 1, 1, false);
        for i in 0..=60u64 {
            let ts = base_ns + (i * 1_000_000_000) / 60;
            assert!(pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid,
                11,
                ts,
                &blit_bytes,
                &mut tracker,
            ));
        }
        let m = tracker.snapshot(Some(pid), base_ns + 1_000_000_000);
        assert_approx(m.fps, 60.0, 0.2, "OpenGL DxgKrnl 166 redirected fps");
        assert_eq!(m.present_mode, PresentMode::ComposedCopyCpuGdi);
        assert_eq!(
            m.primary_swapchain,
            DXGKRNL_FALLBACK_CHAIN_BIT | DXGKRNL_BLIT_FALLBACK_CHAIN_BIT | hwnd
        );
        assert_eq!(pairing.dxgkrnl_fallback_events, 61);
    }

    // 3. DxgKrnl 184 TokenOnly + DxgKrnl 166 (bRedirectedPresent=1) -> TokenOnly dropped, 166 counted once.
    {
        let mut pairing = PresentPairingState::new();
        let mut tracker = FpsTracker::new();
        let pid = 9102u32;
        let tok_only = make_dxgkrnl_184_bytes(
            1,
            hwnd,
            0,
            1,
            D3DKMT_PRESENT_PRESENT_HISTORY_TOKEN_ONLY,
            0,
            false,
        );
        let blit_bytes = make_dxgkrnl_166_bytes(hwnd, 1, 2, 3, 4, 1, 1, false);
        for i in 0..=60u64 {
            let ts = base_ns + (i * 1_000_000_000) / 60;
            assert!(!pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_PRESENT,
                f64,
                1,
                pid,
                12,
                ts,
                &tok_only,
                &mut tracker,
            ));
            assert!(pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid,
                12,
                ts + 150_000,
                &blit_bytes,
                &mut tracker,
            ));
        }
        let m = tracker.snapshot(Some(pid), base_ns + 1_001_000_000);
        assert_approx(m.fps, 60.0, 0.2, "TokenOnly 184 + redirected 166 fps");
        assert_eq!(pairing.dxgkrnl_fallback_events, 61);
        assert_eq!(pairing.filtered_events, 61);
    }

    // 4. Valid DxgKrnl 184 + DxgKrnl 166 (bRedirectedPresent=1): no double counting in either order.
    {
        // 4a: 184 arrives before 166.
        let mut pairing = PresentPairingState::new();
        let mut tracker = FpsTracker::new();
        let pid = 9103u32;
        let present_ok = make_dxgkrnl_184_bytes(1, hwnd, 0, 1, D3DKMT_PRESENT_FLIP, 0, false);
        let blit_bytes = make_dxgkrnl_166_bytes(hwnd, 1, 2, 3, 4, 1, 1, false);
        for i in 0..=60u64 {
            let ts = base_ns + (i * 1_000_000_000) / 60;
            assert!(pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_PRESENT,
                f64,
                1,
                pid,
                13,
                ts,
                &present_ok,
                &mut tracker,
            ));
            assert!(!pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid,
                13,
                ts + 200_000,
                &blit_bytes,
                &mut tracker,
            ));
        }
        let m = tracker.snapshot(Some(pid), base_ns + 1_001_000_000);
        assert_approx(m.fps, 60.0, 0.2, "184 then 166 no double count");
        assert_eq!(m.primary_swapchain, DXGKRNL_FALLBACK_CHAIN_BIT | hwnd);
        assert_eq!(pairing.dxgkrnl_fallback_events, 61);

        // 4b: 166 arrives before 184 on frame 1 -> still exact 60 FPS with 184 owning primary chain.
        let mut pairing2 = PresentPairingState::new();
        let mut tracker2 = FpsTracker::new();
        let pid2 = 9104u32;
        for i in 0..=60u64 {
            let ts = base_ns + (i * 1_000_000_000) / 60;
            let blit_accepted = pairing2.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid2,
                14,
                ts,
                &blit_bytes,
                &mut tracker2,
            );
            assert_eq!(blit_accepted, i == 0);
            assert!(pairing2.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_PRESENT,
                f64,
                1,
                pid2,
                14,
                ts + 200_000,
                &present_ok,
                &mut tracker2,
            ));
        }
        let m2 = tracker2.snapshot(Some(pid2), base_ns + 1_001_000_000);
        assert_approx(m2.fps, 60.0, 0.2, "166 then 184 no double count");
        assert_eq!(m2.primary_swapchain, DXGKRNL_FALLBACK_CHAIN_BIT | hwnd);
    }

    // 5. DxgKrnl 166 with bRedirectedPresent=0 must NOT fabricate FPS.
    {
        let mut pairing = PresentPairingState::new();
        let mut tracker = FpsTracker::new();
        let pid = 9105u32;
        let blit_non_redir = make_dxgkrnl_166_bytes(hwnd, 1, 2, 3, 4, 1, 0, false);
        for i in 0..=60u64 {
            let ts = base_ns + (i * 1_000_000_000) / 60;
            assert!(!pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid,
                15,
                ts,
                &blit_non_redir,
                &mut tracker,
            ));
        }
        let m = tracker.snapshot(Some(pid), base_ns + 1_000_000_000);
        assert_eq!(m.fps, 0.0);
        assert_eq!(m.present_mode, PresentMode::Unknown);
        assert!(tracker
            .recent_presenting_pids(base_ns + 1_000_000_000, 1_000_000_000)
            .is_empty());
        assert_eq!(pairing.dxgkrnl_fallback_events, 0);
    }

    // 6. DXGI game emitting DXGI 42/43 alongside DxgKrnl 184 & 166: zero regression, zero double count.
    {
        let mut pairing = PresentPairingState::new();
        let mut tracker = FpsTracker::new();
        let pid = 9106u32;
        let sc = 0x0000_7FF6_2000_0000u64;
        let present_ok = make_dxgkrnl_184_bytes(1, hwnd, 0, 1, 0, 0, false);
        let blit_bytes = make_dxgkrnl_166_bytes(hwnd, 1, 2, 3, 4, 1, 1, false);
        for i in 0..=60u64 {
            let ts = base_ns + (i * 1_000_000_000) / 60;
            pairing.process_raw_event(
                &DXGI_PROVIDER_GUID,
                EVENT_ID_DXGI_PRESENT_START,
                f64,
                0,
                pid,
                16,
                ts,
                &make_dxgi_start_bytes(sc, 0, 1, false),
                &mut tracker,
            );
            assert!(pairing.process_raw_event(
                &DXGI_PROVIDER_GUID,
                EVENT_ID_DXGI_PRESENT_STOP,
                f64,
                0,
                pid,
                16,
                ts + 100_000,
                &make_stop_bytes(0),
                &mut tracker,
            ));
            assert!(!pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_PRESENT,
                f64,
                1,
                pid,
                16,
                ts + 200_000,
                &present_ok,
                &mut tracker,
            ));
            assert!(!pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid,
                16,
                ts + 300_000,
                &blit_bytes,
                &mut tracker,
            ));
        }
        let m = tracker.snapshot(Some(pid), base_ns + 1_001_000_000);
        assert_approx(m.fps, 60.0, 0.2, "DXGI suppresses 184 and 166");
        assert_eq!(m.render_api, RenderApi::Dxgi);
        assert_eq!(pairing.dxgkrnl_fallback_events, 0);
    }

    // 7. When DxgKrnl 184 stops, DxgKrnl 166 takes over seamlessly after API_DEDUP_WINDOW_NS.
    {
        let mut pairing = PresentPairingState::new();
        let mut tracker = FpsTracker::new();
        let pid = 9107u32;
        let present_ok = make_dxgkrnl_184_bytes(1, hwnd, 0, 1, 0, 0, false);
        let blit_bytes = make_dxgkrnl_166_bytes(hwnd, 1, 2, 3, 4, 1, 1, false);
        assert!(pairing.process_raw_event(
            &DXGKRNL_PROVIDER_GUID,
            EVENT_ID_DXGKRNL_PRESENT,
            f64,
            1,
            pid,
            17,
            base_ns,
            &present_ok,
            &mut tracker,
        ));
        let takeover_base = base_ns + API_DEDUP_WINDOW_NS + 100_000_000;
        for i in 0..=60u64 {
            let ts = takeover_base + (i * 1_000_000_000) / 60;
            assert!(pairing.process_raw_event(
                &DXGKRNL_PROVIDER_GUID,
                EVENT_ID_DXGKRNL_BLIT,
                f64,
                0,
                pid,
                17,
                ts,
                &blit_bytes,
                &mut tracker,
            ));
        }
        let m = tracker.snapshot(Some(pid), takeover_base + 1_000_000_000);
        assert_approx(m.fps, 60.0, 0.2, "166 takeover after 184 stops");
        assert_eq!(
            m.primary_swapchain,
            DXGKRNL_FALLBACK_CHAIN_BIT | DXGKRNL_BLIT_FALLBACK_CHAIN_BIT | hwnd
        );
    }
}

// =========================================================================
// WatchGame v2.1 Stage 3: Tightened heuristic 3D detection
// =========================================================================
#[test]
fn heuristic_tightened_thresholds_and_maximized_caption_exclusion() {
    assert_eq!(HEURISTIC_MIN_FPS, 20.0);
    assert_eq!(HEURISTIC_MIN_SAMPLES, 45);
    assert_eq!(HEURISTIC_COVERAGE_THRESHOLD, 0.97);
    assert_eq!(WS_CAPTION_MASK, 0x00C0_0000);

    // Style predicate: must have BOTH WS_CAPTION bits (WS_BORDER | WS_DLGFRAME) AND be zoomed.
    assert!(is_maximized_captioned_style(0x15C7_0000, true));
    assert!(!is_maximized_captioned_style(0x15C7_0000, false));
    assert!(!is_maximized_captioned_style(0x0080_0000, true)); // WS_BORDER only
    assert!(!is_maximized_captioned_style(0x0040_0000, true)); // WS_DLGFRAME only
    assert!(!is_maximized_captioned_style(0x9000_0000, true)); // Borderless popup
    assert!(!is_maximized_captioned_window(HWND::default()));

    let cfg = GameDetectionConfig {
        auto_detect_foreground_3d: true,
        heuristic_enter_debounce_ms: 1000,
        ..GameDetectionConfig::default()
    };
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(1200);
    let self_pid = 9999;

    // 1. Maximized captioned desktop window must NOT trigger even at 100% coverage & MPO flip.
    let mut s_max = HeuristicAutoDetectState::new();
    let desktop_max = HeuristicCandidate {
        pid: 2100,
        exe_name: "CustomDesktopApp.exe".to_string(),
        exe_path: Some(r"C:\Apps\CustomDesktopApp\CustomDesktopApp.exe".to_string()),
        fps: 60.0,
        sample_count: 80,
        present_mode: PresentMode::HardwareIndependentFlip,
        allows_tearing: true,
        monitor_coverage: 1.0,
        is_maximized_captioned: true,
    };
    assert_eq!(s_max.evaluate_candidate(Some(&desktop_max), self_pid, &cfg, t0), None);
    assert_eq!(s_max.evaluate_candidate(Some(&desktop_max), self_pid, &cfg, t1), None);
    assert!(!has_strong_3d_evidence_with_window(
        PresentMode::HardwareIndependentFlip,
        true,
        desktop_max.exe_path.as_deref(),
        1.0,
        true,
        &cfg,
    ));

    // Game library path remains allowed even if flagged maximized+captioned.
    assert!(has_strong_3d_evidence_with_window(
        PresentMode::ComposedFlip,
        false,
        Some(r"D:\SteamLibrary\steamapps\common\SomeTitle\game.exe"),
        0.5,
        true,
        &cfg,
    ));

    // 2. Coverage 0.95 does NOT trigger; borderless coverage 0.98 (no WS_CAPTION) DOES trigger.
    let mut s_cov_low = HeuristicAutoDetectState::new();
    let cov_95 = HeuristicCandidate {
        pid: 2101,
        exe_name: "BorderlessApp.exe".to_string(),
        exe_path: Some(r"D:\Other\BorderlessApp.exe".to_string()),
        fps: 60.0,
        sample_count: 60,
        present_mode: PresentMode::ComposedFlip,
        allows_tearing: false,
        monitor_coverage: 0.95,
        is_maximized_captioned: false,
    };
    assert_eq!(s_cov_low.evaluate_candidate(Some(&cov_95), self_pid, &cfg, t0), None);
    assert_eq!(s_cov_low.evaluate_candidate(Some(&cov_95), self_pid, &cfg, t1), None);

    let mut s_cov_ok = HeuristicAutoDetectState::new();
    let cov_98 = HeuristicCandidate {
        monitor_coverage: 0.98,
        ..cov_95.clone()
    };
    assert_eq!(s_cov_ok.evaluate_candidate(Some(&cov_98), self_pid, &cfg, t0), None);
    assert_eq!(s_cov_ok.evaluate_candidate(Some(&cov_98), self_pid, &cfg, t1), Some(2101));

    // 3. 15 FPS / 50 frames does NOT trigger; 25 FPS / 44 frames does NOT trigger; 25 FPS / 50 frames triggers.
    let mut s_low_fps = HeuristicAutoDetectState::new();
    let fps_15 = HeuristicCandidate {
        pid: 2102,
        fps: 15.0,
        sample_count: 50,
        present_mode: PresentMode::HardwareIndependentFlip,
        ..cov_98.clone()
    };
    assert_eq!(s_low_fps.evaluate_candidate(Some(&fps_15), self_pid, &cfg, t0), None);
    assert_eq!(s_low_fps.evaluate_candidate(Some(&fps_15), self_pid, &cfg, t1), None);

    let mut s_low_samples = HeuristicAutoDetectState::new();
    let samples_44 = HeuristicCandidate {
        pid: 2103,
        fps: 25.0,
        sample_count: 44,
        present_mode: PresentMode::HardwareIndependentFlip,
        ..cov_98.clone()
    };
    assert_eq!(s_low_samples.evaluate_candidate(Some(&samples_44), self_pid, &cfg, t0), None);
    assert_eq!(s_low_samples.evaluate_candidate(Some(&samples_44), self_pid, &cfg, t1), None);

    let mut s_ok = HeuristicAutoDetectState::new();
    let fps_25_50 = HeuristicCandidate {
        pid: 2104,
        fps: 25.0,
        sample_count: 50,
        present_mode: PresentMode::HardwareIndependentFlip,
        ..cov_98
    };
    assert_eq!(s_ok.evaluate_candidate(Some(&fps_25_50), self_pid, &cfg, t0), None);
    assert_eq!(s_ok.evaluate_candidate(Some(&fps_25_50), self_pid, &cfg, t1), Some(2104));
}

// =========================================================================
// WatchGame v2.1 Stage 3: BenchmarkCapture state machine & 4-bin histogram
// =========================================================================
#[test]
fn benchmark_capture_metrics_histogram_and_expiry() {
    let t0 = Instant::now();

    // Standalone histogram boundary & invalid-sample filtering.
    let hist = compute_frametime_histogram(&[
        5.0,
        8.29,
        8.3,
        12.0,
        1000.0 / 60.0,
        16.7,
        1000.0 / 30.0,
        33.34,
        33.35,
        100.0,
        0.0,
        -4.0,
        f32::NAN,
        f32::INFINITY,
    ]);
    assert_eq!(hist.under_8_3_ms, 2);
    assert_eq!(hist.ms_8_3_to_16_7, 3);
    assert_eq!(hist.ms_16_7_to_33_3, 3);
    assert_eq!(hist.over_33_3_ms, 2);
    assert_eq!(hist.total(), 10);

    // 60 FPS workload + 8 mild frames (25ms) + 2 stutter spikes (50ms) = 100 valid frames.
    let mut cap = BenchmarkCapture::start("CyberTest.exe", Some(10), t0);
    assert!(cap.is_active());
    assert!(!cap.is_expired(t0 + Duration::from_secs(9)));
    assert!(cap.is_expired(t0 + Duration::from_secs(10)));

    let mut samples = vec![1000.0 / 60.0; 90];
    samples.extend(std::iter::repeat_n(25.0, 8));
    samples.extend(std::iter::repeat_n(50.0, 2));
    samples.extend([0.0, -1.0, f32::NAN, f32::INFINITY]);
    cap.push_frame_times_ms(&samples);

    let mid = cap.status(t0 + Duration::from_secs(4));
    assert!(mid.active);
    assert_eq!(mid.target_exe.as_deref(), Some("CyberTest.exe"));
    assert_approx(mid.elapsed_secs, 4.0, 0.01, "benchmark elapsed");
    assert_approx(mid.remaining_secs.unwrap_or(-1.0), 6.0, 0.01, "benchmark remaining");
    assert_eq!(mid.frame_count, 100);
    assert!(mid.last_result.is_none());

    let res = cap.finish(t0 + Duration::from_secs(10));
    assert_eq!(res.exe_name, "CyberTest.exe");
    assert_eq!(res.sample_count, 100);
    assert_approx(res.duration_secs, 10.0, 0.01, "benchmark duration");
    assert_approx(res.avg_fps, 55.5556, 0.05, "benchmark avg fps");
    assert_approx(res.fps_1_low, 20.0, 0.05, "benchmark 1% low");
    assert_approx(res.fps_01_low, 20.0, 0.05, "benchmark 0.1% low");
    assert_approx(res.p95_ft_ms, 25.0, 0.05, "benchmark p95");
    assert_approx(res.p99_ft_ms, 50.0, 0.05, "benchmark p99");
    assert_approx(res.stutter_pct, 2.0, 0.01, "benchmark stutter_pct");
    assert_eq!(res.histogram.under_8_3_ms, 0);
    assert_eq!(res.histogram.ms_8_3_to_16_7, 90);
    assert_eq!(res.histogram.ms_16_7_to_33_3, 8);
    assert_eq!(res.histogram.over_33_3_ms, 2);

    // Post-finish calls are idempotent and ignore further frames.
    cap.push_frame_times_ms(&[5.0, 5.0]);
    let after = cap.status(t0 + Duration::from_secs(12));
    assert!(!after.active);
    assert_eq!(after.target_exe, None);
    assert_eq!(after.remaining_secs, None);
    assert_eq!(after.frame_count, 100);
    assert_eq!(after.last_result.as_ref(), Some(&res));
    assert_eq!(cap.finish(t0 + Duration::from_secs(15)), res);

    // Manual stop modes: None and Some(0) never expire; 120 FPS avg check.
    for dur in [None, Some(0)] {
        let mut manual = BenchmarkCapture::start("ManualGame.exe", dur, t0);
        assert!(!manual.is_expired(t0 + Duration::from_secs(3600)));
        assert_eq!(manual.status(t0).remaining_secs, None);
        manual.push_frame_times_ms(&vec![1000.0 / 120.0; 120]);
        let r = manual.finish(t0 + Duration::from_secs(1));
        assert_approx(r.avg_fps, 120.0, 0.05, "120fps benchmark avg");
        assert_approx(r.stutter_pct, 0.0, 0.001, "120fps no stutter");
    }

    // Memory bound: cap at BENCHMARK_SAMPLE_CAP (200_000).
    let mut bounded = BenchmarkCapture::start("CapGame.exe", None, t0);
    let chunk = vec![8.0f32; 50_000];
    for _ in 0..5 {
        bounded.push_frame_times_ms(&chunk);
    }
    assert_eq!(bounded.status(t0).frame_count, BENCHMARK_SAMPLE_CAP as u64);
}

// =========================================================================
// WatchGame v2.1 Stage 3: ETW FlushTimer update properties & idle safety
// =========================================================================
#[test]
fn etw_flush_timer_update_props_and_idle_mode_safety() {
    let mut props = TracePropertiesBuffer::new("WatchGame_UnitTest_FlushUpdate");
    props.prepare_flush_timer_update(true);
    let (mode_idle, flush_idle, _min_idle, max_idle) = props.configured_params();
    assert_ne!(mode_idle & EVENT_TRACE_REAL_TIME_MODE, 0);
    assert_ne!(mode_idle & EVENT_TRACE_USE_MS_FLUSH_TIMER, 0);
    assert_eq!(flush_idle, ETW_IDLE_FLUSH_TIMER_MS);
    assert_eq!(flush_idle, 500);
    assert_eq!(max_idle, 0);
    assert_eq!(props.log_file_name_offset(), 0);

    props.prepare_flush_timer_update(false);
    let (mode_active, flush_active, _min_active, max_active) = props.configured_params();
    assert_ne!(mode_active & EVENT_TRACE_REAL_TIME_MODE, 0);
    assert_ne!(mode_active & EVENT_TRACE_USE_MS_FLUSH_TIMER, 0);
    assert_eq!(flush_active, ETW_FLUSH_TIMER_MS);
    assert_eq!(flush_active, 10);
    assert_eq!(max_active, 0);
    assert_eq!(props.log_file_name_offset(), 0);

    // Preserve namespace suffix contract without touching global env vars.
    assert!(effective_etw_session_name().starts_with(ETW_SESSION_NAME));

    let tracker = std::sync::Arc::new(std::sync::Mutex::new(FpsTracker::new()));
    let mut engine = EtwFpsEngine::start(tracker);
    let status = engine.wait_until_initialized(Duration::from_secs(2));
    if status == EtwStatus::Active {
        assert!(engine.set_idle_mode(true));
        assert!(engine.is_idle_mode());
        // Idempotent repeat call.
        assert!(engine.set_idle_mode(true));
        assert!(engine.set_idle_mode(false));
        assert!(!engine.is_idle_mode());
    } else {
        // Non-admin or unavailable: must safely return false with no status degradation.
        assert!(!engine.set_idle_mode(true));
        assert!(!engine.set_idle_mode(true));
        assert!(!engine.set_idle_mode(false));
        assert!(!engine.is_idle_mode());
        assert_eq!(engine.status(), status);
    }
    engine.stop();
    // Stopped engine must always return false safely.
    assert!(!engine.set_idle_mode(true));
    assert!(!engine.set_idle_mode(false));
}
