//! Explicit opt-in public-video checks. No browser, personal profile or cookie is used.
use router_core::{audio_setup, waveform};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn verify_public_video(id: &str, expected_duration: f64) {
    let tools = audio_setup::discover_tools()
        .expect("Existing trusted audio tools are required; nothing is installed by this test");
    let started = Instant::now();
    let waveform = waveform::scan(&tools, id, Arc::new(AtomicBool::new(false)))
        .unwrap_or_else(|error| panic!("Public-video scan failed: {error}"));
    assert_eq!(waveform.video_id, id);
    assert_eq!(waveform.bins.len(), waveform::BIN_COUNT);
    assert_eq!(waveform.sample_rate_hz, waveform::SAMPLE_RATE_HZ);
    assert!((waveform.duration_seconds - expected_duration).abs() <= 2.0);
    assert!((waveform.analysed_duration_seconds - waveform.duration_seconds).abs() <= 2.0);
    assert!(waveform.bins.iter().all(|bin| bin.min.is_finite()
        && bin.max.is_finite()
        && bin.min >= -1.0
        && bin.max <= 1.0
        && bin.min <= bin.max));
    assert!(
        waveform
            .bins
            .iter()
            .any(|bin| bin.max > 0.01 || bin.min < -0.01)
    );
    let bytes = serde_json::to_vec(&waveform).unwrap().len();
    assert!(bytes <= 40 * 1024);
    println!(
        "{}",
        serde_json::json!({"test":"public_waveform", "video_id":id,
        "elapsed_seconds": started.elapsed().as_secs_f64(), "duration_seconds": waveform.duration_seconds,
        "analysed_duration_seconds": waveform.analysed_duration_seconds, "bins":waveform.bins.len(),
        "waveform_json_bytes":bytes})
    );
}

#[test]
#[ignore = "Explicit network scan of one fixed public 19-second video; run serially"]
fn public_short_video() {
    verify_public_video("jNQXAC9IVRw", 19.0);
}

#[test]
#[ignore = "Explicit network scan of one fixed public 635-second video; run serially"]
fn public_ten_minute_video() {
    verify_public_video("aqz-KE-bpKQ", 635.0);
}

#[test]
#[ignore = "Explicit network/cancellation check of one fixed public 635-second video; run serially"]
fn cancellation_of_public_scan_is_bounded() {
    let tools = audio_setup::discover_tools()
        .expect("Existing trusted audio tools are required; nothing is installed by this test");
    let cancelled = Arc::new(AtomicBool::new(false));
    let trigger = cancelled.clone();
    let timer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(250));
        trigger.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let result = waveform::scan(&tools, "aqz-KE-bpKQ", cancelled);
    timer.join().unwrap();
    assert!(
        matches!(result, Err(waveform::ScanError::Cancelled)),
        "A cancelled scan must not return/cache partial audio"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "Owned helper termination exceeded five seconds"
    );
    println!(
        "{}",
        serde_json::json!({"test":"public_waveform_cancel", "elapsed_seconds": started.elapsed().as_secs_f64(), "result":"cancelled"})
    );
}
