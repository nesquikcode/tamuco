//! Unit tests for the overlay's frame/scene parsers and the capture ring.
use std::sync::Mutex;

use log::Log as _;

use super::CAPTURE_CAPACITY;
use super::render::{last_line, parse_frame};
use super::state::{CaptureLogger, clear_captured, snapshot, store};

/// The capture ring is global; serialize the two tests that touch it.
static TEST_LOCK: Mutex<()> = Mutex::new(());

const FRAME: &str = "gpui-wgpu frames=32 fps=15.9 acquire=0.10ms acquire>8ms=0 render=1.20ms present=1.49ms present>2ms=7 other=60.41ms interval=62.95ms max_interval=508.44ms probe_drain=0.25ms probe_gpu=4.42ms probe_present=1.30ms probe_scene=q40/5.0M,qx5.0M,qo12/4.6M,qb1/0.4M,qc27/0.1M,s0/0.0M,p1/0.0M/18v,m112/0.1M,u0/0.0M,c1/0.0M";
const FRAME_NO_PROBE: &str = "gpui-wgpu frames=32 fps=15.9 acquire=-1.00ms acquire>8ms=0 render=-1.00ms present=-1.00ms present>2ms=0 other=-1.00ms interval=62.95ms max_interval=508.44ms probe_drain=-1.00ms probe_gpu=-1.00ms probe_present=-1.00ms probe_scene=-";

#[test]
fn parses_the_frame_line_verbatim() {
    let frame = parse_frame(FRAME).expect("frame line");
    let get = |label: &str| {
        frame
            .summary
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| value.as_str())
            .unwrap()
    };

    assert_eq!(get("fps"), "15.9");
    assert_eq!(get("acquire"), "0.10ms");
    assert_eq!(get("render"), "1.20ms");
    assert_eq!(get("interval"), "62.95ms");
    assert_eq!(get("max_interval"), "508.44ms");
    assert_eq!(get("probe_gpu"), "4.42ms");
    assert_eq!(get("frames"), "32");
    // `probe_scene` becomes its own breakdown, not a cell.
    assert!(!frame.summary.iter().any(|(name, _)| name == "probe_scene"));
}

#[test]
fn parses_the_scene_breakdown() {
    let frame = parse_frame(FRAME).expect("frame line");
    let get = |label: &str| {
        frame
            .scene
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| value.as_str())
            .unwrap()
    };

    assert_eq!(get("quads"), "40/5.0M");
    assert_eq!(get("raster"), "5.0M");
    assert_eq!(get("opaque"), "12/4.6M");
    assert_eq!(get("complex"), "27/0.1M");
    assert_eq!(get("shadow"), "0/0.0M");
    assert_eq!(get("paths"), "1/0.0M/18v");
    assert_eq!(get("mono"), "112/0.1M");
    assert_eq!(get("poly"), "1/0.0M");
}

#[test]
fn missing_probe_is_an_empty_breakdown() {
    let frame = parse_frame(FRAME_NO_PROBE).expect("frame line");
    assert!(frame.scene.is_empty());
    assert_eq!(
        frame
            .summary
            .iter()
            .find(|(name, _)| name == "probe_gpu")
            .map(|(_, value)| value.as_str()),
        Some("-1.00ms")
    );
}

#[test]
fn only_gpui_wgpu_lines_are_captured() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    clear_captured();
    let logger = CaptureLogger::new();
    for message in [
        "gpui-wgpu frames=1 fps=60.0",
        "unrelated",
        "gpui-wgpu probe quad 1x2@0,0 alpha=1.00",
    ] {
        logger.log(
            &log::Record::builder()
                .args(format_args!("{message}"))
                .level(log::Level::Info)
                .target("test")
                .build(),
        );
    }
    let lines = snapshot();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("gpui-wgpu frames="));
    assert_eq!(
        last_line(&lines, "gpui-wgpu probe quad "),
        Some("gpui-wgpu probe quad 1x2@0,0 alpha=1.00")
    );
    clear_captured();
}

#[test]
fn capture_ring_is_bounded() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    clear_captured();
    for index in 0..(CAPTURE_CAPACITY + 5) {
        store(&format!("gpui-wgpu line={index}"));
    }
    let lines = snapshot();
    assert_eq!(lines.len(), CAPTURE_CAPACITY);
    assert_eq!(lines[0], "gpui-wgpu line=5");
    clear_captured();
}
