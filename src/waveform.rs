//! Opt-in, local-only, bounded audio analysis. No profile, cookie or media file is read or saved.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    os::windows::{fs::MetadataExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
};

pub const BIN_COUNT: usize = 600;
pub const SAMPLE_RATE_HZ: u32 = 8_000;
pub const MAX_DURATION_SECONDS: f64 = 6.0 * 60.0 * 60.0;
const MAX_INPUT_BYTES: u64 = 200 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 16 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 32 * 1024;
const SCAN_TIMEOUT: Duration = Duration::from_secs(300);
const METADATA_TIMEOUT: Duration = Duration::from_secs(45);
const COVERAGE_TOLERANCE_SECONDS: f64 = 2.0;

#[derive(Clone, Debug)]
pub struct ScannerConfig {
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
    pub node: Option<PathBuf>,
}

impl ScannerConfig {
    pub fn validate(&self) -> Result<(), ScanError> {
        validate_tool(&self.yt_dlp, "yt-dlp.exe")?;
        validate_tool(&self.ffmpeg, "ffmpeg.exe")?;
        if let Some(node) = &self.node {
            validate_tool(node, "node.exe")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanError {
    InvalidVideoId,
    InvalidTool,
    ToolFailed,
    ProcessIsolation,
    UnsupportedDuration,
    LiveVideo,
    ResourceLimit,
    InvalidAudio,
    IncompleteAudio,
    Cancelled,
    TimedOut,
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidVideoId => "The video identifier is invalid.",
            Self::InvalidTool => "Select recognised local yt-dlp, FFmpeg and optional Node executables. Redirected or network paths are not supported.",
            Self::ToolFailed => "The local audio tools could not analyse this video. Private, restricted or unavailable videos are not supported.",
            Self::ProcessIsolation => "The audio tools could not be isolated safely. No scan was started.",
            Self::UnsupportedDuration => "A known video duration of at most six hours is required.",
            Self::LiveVideo => "Live and upcoming videos cannot be analysed.",
            Self::ResourceLimit => "The scan exceeded its data or output limit.",
            Self::InvalidAudio => "The audio stream could not be decoded safely.",
            Self::IncompleteAudio => "The full audio duration could not be verified. No partial waveform was saved.",
            Self::Cancelled => "The audio scan was cancelled.",
            Self::TimedOut => "The audio scan exceeded its time limit.",
        })
    }
}
impl std::error::Error for ScanError {}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct WaveformBin {
    pub min: f32,
    pub max: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Waveform {
    pub schema_version: u8,
    pub video_id: String,
    pub duration_seconds: f64,
    pub analysed_duration_seconds: f64,
    pub sample_rate_hz: u32,
    pub bins: Vec<WaveformBin>,
}

pub fn valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn validate_tool(path: &Path, name: &str) -> Result<(), ScanError> {
    let text = path.to_str().ok_or(ScanError::InvalidTool)?;
    crate::paths::normalise(text).map_err(|_| ScanError::InvalidTool)?;
    if !path.is_absolute()
        || !path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(name))
    {
        return Err(ScanError::InvalidTool);
    }
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor).map_err(|_| ScanError::InvalidTool)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ScanError::InvalidTool);
        }
    }
    if !fs::metadata(path)
        .map_err(|_| ScanError::InvalidTool)?
        .is_file()
    {
        return Err(ScanError::InvalidTool);
    }
    Ok(())
}

fn check_cancel(cancelled: &AtomicBool) -> Result<(), ScanError> {
    if cancelled.load(Ordering::Relaxed) {
        Err(ScanError::Cancelled)
    } else {
        Ok(())
    }
}

/// A job contains every tool and descendant (including bundled runtimes). Children are
/// created suspended, assigned to this job and only then resumed: no descendant escape race.
struct ScanJob(HANDLE);
impl ScanJob {
    fn new() -> Result<Self, ScanError> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(ScanError::ProcessIsolation);
        }
        let job = Self(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_JOB_MEMORY;
        limits.BasicLimitInformation.ActiveProcessLimit = 12;
        limits.ProcessMemoryLimit = 512 * 1024 * 1024;
        limits.JobMemoryLimit = 1024 * 1024 * 1024;
        if unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(ScanError::ProcessIsolation);
        }
        Ok(job)
    }
    fn spawn(&self, command: &mut Command) -> Result<Child, ScanError> {
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | BELOW_NORMAL_PRIORITY_CLASS);
        let mut child = command.spawn().map_err(|_| ScanError::ToolFailed)?;
        if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) } == 0
            || !resume_initial_thread(child.id())
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ScanError::ProcessIsolation);
        }
        Ok(child)
    }
    fn terminate(&self) {
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }
}
impl Drop for ScanJob {
    fn drop(&mut self) {
        self.terminate();
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn resume_initial_thread(pid: u32) -> bool {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut found = None;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        let mut ambiguous = false;
        while more {
            if entry.th32OwnerProcessID == pid {
                if found.is_some() {
                    ambiguous = true;
                    break;
                }
                found = Some(entry.th32ThreadID);
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        if ambiguous {
            return false;
        }
        let Some(id) = found else {
            return false;
        };
        let handle = OpenThread(THREAD_SUSPEND_RESUME, 0, id);
        if handle.is_null() {
            return false;
        }
        let previous_count = ResumeThread(handle);
        CloseHandle(handle);
        previous_count == 1
    }
}

fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    // Ignore inherited runtime injection/configuration. Explicit tool paths are the only inputs.
    command.env_clear();
    for name in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn downloader(config: &ScannerConfig, id: &str) -> Command {
    let mut command = command(&config.yt_dlp);
    command.args([
        "--ignore-config",
        "--no-cache-dir",
        "--no-playlist",
        "--no-warnings",
        "--no-progress",
        "--socket-timeout",
        "15",
        "--retries",
        "0",
        "--fragment-retries",
        "0",
        "--no-js-runtimes",
    ]);
    if let Some(node) = &config.node {
        let mut runtime = std::ffi::OsString::from("node:");
        runtime.push(node);
        command.arg("--js-runtimes").arg(runtime);
    }
    command
        .arg("--")
        .arg(format!("https://www.youtube.com/watch?v={id}"));
    command
}

fn bounded_read(mut reader: impl Read, limit: usize) -> Result<Vec<u8>, ScanError> {
    let mut result = Vec::with_capacity(limit.min(4096));
    let mut buffer = [0u8; 4096];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|_| ScanError::ToolFailed)?;
        if count == 0 {
            return Ok(result);
        }
        if result.len().saturating_add(count) > limit {
            return Err(ScanError::ResourceLimit);
        }
        result.extend_from_slice(&buffer[..count]);
    }
}

fn wait_children(
    children: &mut [Child],
    job: &ScanJob,
    cancelled: &AtomicBool,
    aborted: &AtomicBool,
    started: Instant,
    timeout: Duration,
) -> Result<(), ScanError> {
    let result = loop {
        if let Err(error) = check_cancel(cancelled) {
            break Err(error);
        }
        if started.elapsed() >= timeout {
            break Err(ScanError::TimedOut);
        }
        if aborted.load(Ordering::Relaxed) {
            break Err(ScanError::ToolFailed);
        }
        let mut complete = true;
        let mut failure = false;
        for child in children.iter_mut() {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => (),
                Ok(Some(_)) | Err(_) => {
                    failure = true;
                    break;
                }
                Ok(None) => complete = false,
            }
        }
        if failure {
            break Err(ScanError::ToolFailed);
        }
        if complete {
            break Ok(());
        }
        thread::sleep(Duration::from_millis(30));
    };
    // Close descendant pipe handles too, even if the direct child has already exited.
    job.terminate();
    for child in children {
        let _ = child.wait();
    }
    result
}

#[derive(Deserialize)]
struct VideoMetadata {
    duration: Option<f64>,
    is_live: Option<bool>,
    live_status: Option<String>,
}

fn duration_from_metadata(bytes: &[u8]) -> Result<f64, ScanError> {
    let metadata: VideoMetadata =
        serde_json::from_slice(bytes).map_err(|_| ScanError::UnsupportedDuration)?;
    if metadata.is_live == Some(true)
        || metadata
            .live_status
            .as_deref()
            .is_some_and(|status| !matches!(status, "not_live" | "was_live" | "post_live"))
    {
        return Err(ScanError::LiveVideo);
    }
    let duration = metadata.duration.ok_or(ScanError::UnsupportedDuration)?;
    if !duration.is_finite() || duration <= 0.0 || duration > MAX_DURATION_SECONDS {
        return Err(ScanError::UnsupportedDuration);
    }
    Ok(duration)
}

fn metadata(config: &ScannerConfig, id: &str, cancelled: &AtomicBool) -> Result<f64, ScanError> {
    let job = ScanJob::new()?;
    // Arguments added before '--'; downloader's URL is otherwise always the final argument.
    let command = downloader(config, id);
    let arguments: Vec<_> = command
        .get_args()
        .map(|value| value.to_os_string())
        .collect();
    let mut command = command_for_arguments(
        config,
        &arguments,
        &[
            "--skip-download",
            "--print",
            "{\"duration\":%(duration)j,\"is_live\":%(is_live)j,\"live_status\":%(live_status)j}",
        ],
    );
    let mut child = job.spawn(&mut command)?;
    let stdout = child.stdout.take().ok_or(ScanError::ToolFailed)?;
    let stderr = child.stderr.take().ok_or(ScanError::ToolFailed)?;
    let output = thread::spawn(move || bounded_read(stdout, MAX_METADATA_BYTES));
    let diagnostic = thread::spawn(move || bounded_read(stderr, MAX_DIAGNOSTIC_BYTES));
    let status = wait_children(
        std::slice::from_mut(&mut child),
        &job,
        cancelled,
        &AtomicBool::new(false),
        Instant::now(),
        METADATA_TIMEOUT,
    );
    let output = output.join().map_err(|_| ScanError::ToolFailed)?;
    let diagnostic = diagnostic.join().map_err(|_| ScanError::ToolFailed)?;
    if matches!(status, Err(ScanError::Cancelled | ScanError::TimedOut)) {
        status?;
    }
    let output = output?;
    diagnostic?;
    status?;
    duration_from_metadata(&output)
}

fn command_for_arguments(
    config: &ScannerConfig,
    arguments: &[std::ffi::OsString],
    extra: &[&str],
) -> Command {
    let mut result = command(&config.yt_dlp);
    // The only '--' is ours, immediately before the constructed YouTube URL.
    let split = arguments.len() - 2;
    result
        .args(&arguments[..split])
        .args(extra)
        .args(&arguments[split..]);
    result
}

struct Envelope {
    expected_samples: u64,
    samples: u64,
    bins: Vec<WaveformBin>,
    tail: Vec<u8>,
}
impl Envelope {
    fn new(duration: f64) -> Result<Self, ScanError> {
        if !duration.is_finite() || duration <= 0.0 || duration > MAX_DURATION_SECONDS {
            return Err(ScanError::UnsupportedDuration);
        }
        Ok(Self {
            expected_samples: (duration * f64::from(SAMPLE_RATE_HZ)).ceil() as u64,
            samples: 0,
            bins: vec![WaveformBin { min: 0.0, max: 0.0 }; BIN_COUNT],
            tail: Vec::with_capacity(3),
        })
    }
    fn sample(&mut self, value: f32) -> Result<(), ScanError> {
        if !value.is_finite() {
            return Err(ScanError::InvalidAudio);
        }
        if self.samples
            >= self.expected_samples
                + (COVERAGE_TOLERANCE_SECONDS * f64::from(SAMPLE_RATE_HZ)) as u64
        {
            return Err(ScanError::IncompleteAudio);
        }
        let index =
            ((self.samples * BIN_COUNT as u64 / self.expected_samples) as usize).min(BIN_COUNT - 1);
        let value = value.clamp(-1.0, 1.0);
        self.bins[index].min = self.bins[index].min.min(value);
        self.bins[index].max = self.bins[index].max.max(value);
        self.samples += 1;
        Ok(())
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), ScanError> {
        let mut offset = 0;
        if !self.tail.is_empty() {
            let required = (4 - self.tail.len()).min(bytes.len());
            self.tail.extend_from_slice(&bytes[..required]);
            offset += required;
            if self.tail.len() == 4 {
                self.sample(f32::from_le_bytes(self.tail.as_slice().try_into().unwrap()))?;
                self.tail.clear();
            }
        }
        let (samples, remainder) = bytes[offset..].as_chunks::<4>();
        for sample in samples {
            self.sample(f32::from_le_bytes(*sample))?;
        }
        self.tail.extend_from_slice(remainder);
        Ok(())
    }
    fn finish(self, id: &str, duration: f64) -> Result<Waveform, ScanError> {
        let analysed = self.samples as f64 / f64::from(SAMPLE_RATE_HZ);
        // A two-second codec/container tolerance is also constrained to 2% for short clips.
        let tolerance = COVERAGE_TOLERANCE_SECONDS.min(duration * 0.02);
        if !self.tail.is_empty() || self.samples == 0 || (analysed - duration).abs() > tolerance {
            return Err(ScanError::IncompleteAudio);
        }
        Ok(Waveform {
            schema_version: 1,
            video_id: id.to_owned(),
            duration_seconds: duration,
            analysed_duration_seconds: analysed,
            sample_rate_hz: SAMPLE_RATE_HZ,
            bins: self.bins,
        })
    }
}

fn forward_audio(mut source: impl Read, mut destination: impl Write) -> Result<(), ScanError> {
    let mut bytes = 0u64;
    let mut buffer = [0u8; 32 * 1024];
    loop {
        let count = source
            .read(&mut buffer)
            .map_err(|_| ScanError::ToolFailed)?;
        if count == 0 {
            return Ok(());
        }
        bytes += count as u64;
        if bytes > MAX_INPUT_BYTES {
            return Err(ScanError::ResourceLimit);
        }
        destination
            .write_all(&buffer[..count])
            .map_err(|_| ScanError::ToolFailed)?;
    }
}

/// Explicit scans only. Metadata plus decoding are serial, private/restricted videos fail closed.
/// Memory usage is constant with video duration; the decoded stream is never retained.
pub fn scan(
    config: &ScannerConfig,
    video_id: &str,
    cancelled: Arc<AtomicBool>,
) -> Result<Waveform, ScanError> {
    if !valid_video_id(video_id) {
        return Err(ScanError::InvalidVideoId);
    }
    check_cancel(&cancelled)?;
    config.validate()?;
    let started = Instant::now();
    let duration = metadata(config, video_id, &cancelled)?;
    check_cancel(&cancelled)?;
    config.validate()?;
    let job = ScanJob::new()?;
    let arguments: Vec<_> = downloader(config, video_id)
        .get_args()
        .map(|value| value.to_os_string())
        .collect();
    let mut download = command_for_arguments(
        config,
        &arguments,
        &["--format", "worstaudio", "--output", "-"],
    );
    let mut decode = command(&config.ffmpeg);
    decode.stdin(Stdio::piped()).args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-protocol_whitelist",
        "pipe",
        "-i",
        "pipe:0",
        "-map",
        "0:a:0",
        "-vn",
        "-sn",
        "-dn",
        "-af",
        "aresample=8000:async=1000:first_pts=0",
        "-ac",
        "1",
        "-ar",
        "8000",
        "-f",
        "f32le",
        "pipe:1",
    ]);
    let mut decoder = job.spawn(&mut decode)?;
    let mut downloader = match job.spawn(&mut download) {
        Ok(child) => child,
        Err(error) => {
            job.terminate();
            let _ = decoder.wait();
            return Err(error);
        }
    };
    let input = downloader.stdout.take().ok_or(ScanError::ToolFailed)?;
    let input_error = downloader.stderr.take().ok_or(ScanError::ToolFailed)?;
    let decoder_input = decoder.stdin.take().ok_or(ScanError::ToolFailed)?;
    let output = decoder.stdout.take().ok_or(ScanError::ToolFailed)?;
    let output_error = decoder.stderr.take().ok_or(ScanError::ToolFailed)?;
    let aborted = Arc::new(AtomicBool::new(false));
    let pipe_abort = aborted.clone();
    let transfer = thread::spawn(move || {
        let result = forward_audio(input, decoder_input);
        if result.is_err() {
            pipe_abort.store(true, Ordering::Relaxed);
        }
        result
    });
    let decode_abort = aborted.clone();
    let decoded = thread::spawn(move || {
        let result = (|| {
            let mut envelope = Envelope::new(duration)?;
            let mut reader = output;
            let mut buffer = [0u8; 32 * 1024];
            loop {
                let count = reader
                    .read(&mut buffer)
                    .map_err(|_| ScanError::InvalidAudio)?;
                if count == 0 {
                    return Ok(envelope);
                }
                envelope.push(&buffer[..count])?;
            }
        })();
        if result.is_err() {
            decode_abort.store(true, Ordering::Relaxed);
        }
        result
    });
    let downloader_diagnostic =
        thread::spawn(move || bounded_read(input_error, MAX_DIAGNOSTIC_BYTES));
    let decoder_diagnostic =
        thread::spawn(move || bounded_read(output_error, MAX_DIAGNOSTIC_BYTES));
    let status = wait_children(
        &mut [downloader, decoder],
        &job,
        &cancelled,
        &aborted,
        started,
        SCAN_TIMEOUT,
    );
    let transfer = transfer.join().map_err(|_| ScanError::ToolFailed)?;
    let decoded = decoded.join().map_err(|_| ScanError::ToolFailed)?;
    let input_error = downloader_diagnostic
        .join()
        .map_err(|_| ScanError::ToolFailed)?;
    let output_error = decoder_diagnostic
        .join()
        .map_err(|_| ScanError::ToolFailed)?;
    if matches!(status, Err(ScanError::Cancelled | ScanError::TimedOut)) {
        status?;
    }
    // A killed writer may report a broken pipe; preserve the useful decoder/limit error first.
    let envelope = decoded?;
    transfer?;
    input_error?;
    output_error?;
    status?;
    check_cancel(&cancelled)?;
    envelope.finish(video_id, duration)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pcm(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn identifiers_are_only_eleven_ascii_characters() {
        assert!(valid_video_id("Zav47j1vbw4"));
        assert!(valid_video_id("a_-01234567"));
        for id in [
            "",
            "https://youtu.be/Zav47j1vbw4",
            "a&b01234567",
            "a\n01234567",
            "é123456789",
            "123456789012",
        ] {
            assert!(!valid_video_id(id), "{id:?}");
        }
    }
    #[test]
    fn metadata_rejects_live_unknown_and_excessive_duration() {
        assert_eq!(
            duration_from_metadata(
                br#"{"duration":3600,"is_live":false,"live_status":"not_live"}"#
            ),
            Ok(3600.0)
        );
        assert_eq!(
            duration_from_metadata(br#"{"duration":3600,"is_live":true}"#),
            Err(ScanError::LiveVideo)
        );
        assert_eq!(
            duration_from_metadata(br#"{"duration":3600,"live_status":"is_upcoming"}"#),
            Err(ScanError::LiveVideo)
        );
        for text in [
            r#"{"duration":null}"#,
            r#"{"duration":0}"#,
            r#"{"duration":-1}"#,
            r#"{"duration":21601}"#,
            r#"{"duration":"100"}"#,
            "not JSON",
        ] {
            assert_eq!(
                duration_from_metadata(text.as_bytes()),
                Err(ScanError::UnsupportedDuration)
            );
        }
        assert_eq!(
            duration_from_metadata(br#"{"duration":21600,"is_live":false}"#),
            Ok(21600.0)
        );
    }
    #[test]
    fn streamed_envelope_records_peaks_and_troughs_in_correct_bins() {
        let mut envelope = Envelope::new(1.0).unwrap();
        let values: Vec<_> = (0..8000)
            .map(|n| if n < 4000 { 0.5 } else { -0.75 })
            .collect();
        let bytes = pcm(&values);
        for chunk in bytes.chunks(7) {
            envelope.push(chunk).unwrap();
        }
        let waveform = envelope.finish("Zav47j1vbw4", 1.0).unwrap();
        assert_eq!(waveform.bins.len(), BIN_COUNT);
        assert_eq!(waveform.bins[0], WaveformBin { min: 0.0, max: 0.5 });
        assert_eq!(
            waveform.bins[599],
            WaveformBin {
                min: -0.75,
                max: 0.0
            }
        );
        assert_eq!(waveform.analysed_duration_seconds, 1.0);
    }
    #[test]
    fn silence_is_valid_and_keeps_constant_storage() {
        let mut envelope = Envelope::new(1.0).unwrap();
        envelope.push(&vec![0; 8000 * 4]).unwrap();
        let waveform = envelope.finish("Zav47j1vbw4", 1.0).unwrap();
        assert!(
            waveform
                .bins
                .iter()
                .all(|value| value.min == 0.0 && value.max == 0.0)
        );
        assert!(serde_json::to_vec(&waveform).unwrap().len() < 24 * 1024);
    }
    #[test]
    fn non_finite_audio_partial_floats_and_truncated_streams_fail() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                Envelope::new(1.0).unwrap().push(&pcm(&[value])),
                Err(ScanError::InvalidAudio)
            );
        }
        let mut partial = Envelope::new(1.0).unwrap();
        partial.push(&[0, 0, 0]).unwrap();
        assert!(matches!(
            partial.finish("Zav47j1vbw4", 1.0),
            Err(ScanError::IncompleteAudio)
        ));
        let mut truncated = Envelope::new(60.0).unwrap();
        truncated.push(&vec![0; 8000 * 4]).unwrap();
        assert!(matches!(
            truncated.finish("Zav47j1vbw4", 60.0),
            Err(ScanError::IncompleteAudio)
        ));
    }
    #[test]
    fn values_are_bounded_and_duration_is_checked_before_allocation() {
        for duration in [0.0, -1.0, f64::NAN, f64::INFINITY, 21600.1] {
            assert!(matches!(
                Envelope::new(duration),
                Err(ScanError::UnsupportedDuration)
            ));
        }
        let mut envelope = Envelope::new(1.0).unwrap();
        envelope.push(&pcm(&vec![3.0; 8000])).unwrap();
        assert_eq!(
            envelope.finish("Zav47j1vbw4", 1.0).unwrap().bins[0].max,
            1.0
        );
    }
    #[test]
    fn bounded_output_rejects_excess_and_pre_cancelled_scan_never_validates_tools() {
        assert_eq!(
            bounded_read(&[1u8, 2, 3][..], 2),
            Err(ScanError::ResourceLimit)
        );
        let config = ScannerConfig {
            yt_dlp: "nonexistent".into(),
            ffmpeg: "nonexistent".into(),
            node: None,
        };
        assert!(matches!(
            scan(&config, "Zav47j1vbw4", Arc::new(AtomicBool::new(true))),
            Err(ScanError::Cancelled)
        ));
        assert!(matches!(
            scan(&config, "invalid", Arc::new(AtomicBool::new(false))),
            Err(ScanError::InvalidVideoId)
        ));
    }
    #[test]
    fn redirected_network_relative_and_wrong_named_tools_are_refused() {
        for path in [
            r"\\server\tools\yt-dlp.exe",
            r"C:\tools\..\yt-dlp.exe",
            "yt-dlp.exe",
            r"C:\tools\something.exe",
        ] {
            assert_eq!(
                validate_tool(Path::new(path), "yt-dlp.exe"),
                Err(ScanError::InvalidTool)
            );
        }
    }
    #[test]
    fn owned_job_child_entry() {
        if std::env::var_os("YT_WAVEFORM_JOB_CHILD").is_some() {
            thread::sleep(Duration::from_secs(30));
        }
    }
    #[test]
    fn cancellation_terminates_and_reaps_an_owned_suspended_child() {
        let job = ScanJob::new().unwrap();
        let mut command = command(&std::env::current_exe().unwrap());
        command
            .args(["--exact", "waveform::tests::owned_job_child_entry"])
            .env("YT_WAVEFORM_JOB_CHILD", "1");
        let mut child = job.spawn(&mut command).unwrap();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            wait_children(
                std::slice::from_mut(&mut child),
                &job,
                &cancelled,
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(5)
            ),
            Err(ScanError::Cancelled)
        );
        assert!(child.try_wait().unwrap().is_some());
    }
}
