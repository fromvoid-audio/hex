//! Unit tests for WAV/PCM16/PCM24/Float32/FLAC format encoding, dither, and validation.
use super::*;
use hex_engine::{Audio, Clip, Frame, Project, Track};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TestDir(pub(crate) PathBuf);

impl TestDir {
    pub(crate) fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("hex-export-test-{}-{id}", std::process::id()));
        fs::create_dir(&path).expect("create unique test directory");
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn retained(error: ExportError) -> (PathBuf, ExportError) {
    let ExportError::StagingRetained { path, cause } = error else {
        panic!("expected retained staging path: {error:?}");
    };
    assert!(path.exists());
    (path, *cause)
}

pub(crate) fn project(frames: Vec<Frame>, gain: f32) -> Project {
    let duration = frames.len() as u64;
    let audio = Audio::new(48_000, frames).expect("audio");
    let clip = Clip::new(audio, 0, duration, false).expect("clip");
    let track = Track::new(vec![clip], gain, false).expect("track");
    Project::new(48_000, vec![track]).expect("project")
}

pub(crate) fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("four bytes"))
}

pub(crate) fn pcm_samples(data: &[u8]) -> Vec<i16> {
    data.chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

/// Dithered PCM16 lands within one LSB of plain rounding.
pub(crate) fn assert_within_one_lsb(data: &[u8], expected: &[i16]) {
    let actual = pcm_samples(data);
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert!(
            (i32::from(*actual) - i32::from(*expected)).abs() <= 1,
            "{actual} not within one lsb of {expected}"
        );
    }
}

#[test]
fn writes_exact_pcm16_header_samples_and_requested_range() {
    let dir = TestDir::new();
    let path = dir.0.join("range.wav");
    let project = project(vec![[0.5, -0.5], [2.0, -2.0]], 1.0);
    let report = render_new(&path, &project, 1, 1).expect("export");
    let bytes = fs::read(&path).expect("read export");

    assert_eq!(report.path, path);
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.frames, 1);
    assert_eq!(report.data_bytes, 4);
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(read_u32(&bytes, 4), 40);
    assert_eq!(&bytes[8..16], b"WAVEfmt ");
    assert_eq!(read_u32(&bytes, 16), 16);
    assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 1);
    assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
    assert_eq!(read_u32(&bytes, 24), 48_000);
    assert_eq!(read_u32(&bytes, 28), 192_000);
    assert_eq!(&bytes[36..40], b"data");
    assert_eq!(read_u32(&bytes, 40), 4);
    assert_within_one_lsb(&bytes[44..], &[32_767, -32_767]);
}

#[cfg(unix)]
#[test]
fn export_preserves_unowned_matching_temporary() {
    let dir = TestDir::new();
    let abandoned = dir
        .0
        .join(stale_temporary::name(std::process::id().wrapping_add(1), 9));
    fs::write(&abandoned, b"interrupted render").unwrap();
    let recovery = dir.0.join(stale_temporary::name(
        std::process::id().wrapping_add(2),
        10,
    ));
    fs::write(&recovery, b"displaced recovery data").unwrap();
    let path = dir.0.join("swept.wav");
    let _report = render_new(&path, &project(vec![[0.5, -0.5]; 2], 1.0), 0, 2).unwrap();
    assert_eq!(fs::read(&abandoned).unwrap(), b"interrupted render");
    assert_eq!(fs::read(&recovery).unwrap(), b"displaced recovery data");
    assert!(path.exists());
    let later = dir.0.join("later.wav");
    render_new(&later, &project(vec![[0.25, -0.25]; 2], 1.0), 0, 2).unwrap();
    assert_eq!(fs::read(&abandoned).unwrap(), b"interrupted render");
    assert_eq!(fs::read(&recovery).unwrap(), b"displaced recovery data");
    let leftovers = fs::read_dir(&dir.0)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".hex-export-")
        })
        .count();
    assert_eq!(leftovers, 2, "each export removes only its own temporary");
}

#[test]
fn dithers_pcm_within_one_lsb_and_still_counts_clipping() {
    let dir = TestDir::new();
    let path = dir.0.join("conversion.wav");
    let project = project(vec![[0.5, -0.5], [2.0, -2.0]], 1.0);
    let report = render_new(&path, &project, 0, 2).expect("export");
    let bytes = fs::read(path).expect("read export");
    assert_within_one_lsb(&bytes[44..], &[16_384, -16_384, 32_767, -32_767]);
    assert_eq!(report.clipped_samples, 2, "both channels of the over clip");
}

#[test]
fn repeated_pcm16_exports_of_one_render_are_byte_identical() {
    let dir = TestDir::new();
    let frames: Vec<Frame> = (0..2_000)
        .map(|n| {
            let s = 1.0e-4 * (n as f32 * 0.05).sin();
            [s, -s]
        })
        .collect();
    let project = project(frames, 1.0);
    let first = dir.0.join("first.wav");
    let second = dir.0.join("second.wav");
    render_new(&first, &project, 0, 2_000).expect("first export");
    render_new(&second, &project, 0, 2_000).expect("second export");
    let first = fs::read(first).expect("read first");
    assert_eq!(first, fs::read(second).expect("read second"));
    assert!(pcm_samples(&first[44..]).iter().any(|s| *s != 0));
}

#[test]
fn pcm16_digital_silence_stays_exact_zero() {
    let dir = TestDir::new();
    let path = dir.0.join("silence.wav");
    render_new(&path, &project(vec![[0.0, 0.0]; 2], 1.0), 0, 2).expect("export");
    let bytes = fs::read(path).expect("read export");
    assert!(bytes[44..].iter().all(|byte| *byte == 0));
}

pub(crate) struct Constant(pub(crate) Frame);
impl BlockRenderer for Constant {
    fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
        frames.fill(self.0);
        Ok(())
    }
}

#[test]
fn float32_header_is_conformant_ieee_float_with_fact_and_keeps_overs() {
    let dir = TestDir::new();
    let path = dir.0.join("float.wav");
    let frames = (2 * FRAMES_PER_BLOCK + 3) as u32;
    let data_bytes = frames * 8;
    let report = publish_encoded(
        &path,
        44_100,
        0,
        u64::from(frames),
        &Publication::CreateNew,
        ExportFormat::Float32,
        || Ok(Constant([1.5, -0.25])),
    )
    .expect("float export");
    assert_eq!(report.data_bytes, u64::from(data_bytes));
    assert_eq!(report.clipped_samples, 0, "float output does not clip");
    let bytes = fs::read(&path).expect("read float export");
    let mut expected = Vec::new();
    expected.extend_from_slice(b"RIFF");
    expected.extend_from_slice(&(50 + data_bytes).to_le_bytes());
    expected.extend_from_slice(b"WAVEfmt ");
    expected.extend_from_slice(&18_u32.to_le_bytes());
    expected.extend_from_slice(&3_u16.to_le_bytes()); // WAVE_FORMAT_IEEE_FLOAT
    expected.extend_from_slice(&2_u16.to_le_bytes());
    expected.extend_from_slice(&44_100_u32.to_le_bytes());
    expected.extend_from_slice(&(44_100_u32 * 8).to_le_bytes());
    expected.extend_from_slice(&8_u16.to_le_bytes());
    expected.extend_from_slice(&32_u16.to_le_bytes());
    expected.extend_from_slice(&0_u16.to_le_bytes()); // cbSize
    expected.extend_from_slice(b"fact");
    expected.extend_from_slice(&4_u32.to_le_bytes());
    expected.extend_from_slice(&frames.to_le_bytes());
    expected.extend_from_slice(b"data");
    expected.extend_from_slice(&data_bytes.to_le_bytes());
    assert_eq!(expected.len() as u64, FLOAT32_WAV_HEADER_BYTES);
    for _ in 0..frames {
        expected.extend_from_slice(&1.5_f32.to_le_bytes());
        expected.extend_from_slice(&(-0.25_f32).to_le_bytes());
    }
    assert_eq!(bytes, expected);
}

#[test]
fn pcm24_header_is_packed_integer_pcm_and_counts_clamped_overs() {
    let dir = TestDir::new();
    let path = dir.0.join("pcm24.wav");
    let report = publish_encoded(
        &path,
        44_100,
        0,
        2,
        &Publication::CreateNew,
        ExportFormat::Pcm24,
        || Ok(Constant([1.5, -0.25])),
    )
    .expect("pcm24 export");
    assert_eq!(report.data_bytes, 12);
    assert_eq!(report.clipped_samples, 2, "one clamped left over per frame");
    let bytes = fs::read(&path).expect("read pcm24 export");
    let mut expected = Vec::new();
    expected.extend_from_slice(b"RIFF");
    expected.extend_from_slice(&(36_u32 + 12).to_le_bytes());
    expected.extend_from_slice(b"WAVEfmt ");
    expected.extend_from_slice(&16_u32.to_le_bytes());
    expected.extend_from_slice(&1_u16.to_le_bytes()); // WAVE_FORMAT_PCM
    expected.extend_from_slice(&2_u16.to_le_bytes());
    expected.extend_from_slice(&44_100_u32.to_le_bytes());
    expected.extend_from_slice(&(44_100_u32 * 6).to_le_bytes());
    expected.extend_from_slice(&6_u16.to_le_bytes());
    expected.extend_from_slice(&24_u16.to_le_bytes());
    expected.extend_from_slice(b"data");
    expected.extend_from_slice(&12_u32.to_le_bytes());
    assert_eq!(expected.len() as u64, PCM16_WAV_HEADER_BYTES);
    // 8_388_607 full scale, then -0.25 * 8_388_607 = -2_097_151.75 -> -2_097_152.
    for _ in 0..2 {
        expected.extend_from_slice(&8_388_607_i32.to_le_bytes()[..3]);
        expected.extend_from_slice(&(-2_097_152_i32).to_le_bytes()[..3]);
    }
    assert_eq!(bytes, expected);
}

#[test]
fn empty_float32_export_is_a_valid_header_with_zero_fact_frames() {
    let dir = TestDir::new();
    let path = dir.0.join("empty-float.wav");
    publish_encoded(
        &path,
        48_000,
        0,
        0,
        &Publication::CreateNew,
        ExportFormat::Float32,
        || Ok(Constant([0.0; 2])),
    )
    .expect("empty float export");
    let bytes = fs::read(&path).expect("read empty float export");
    assert_eq!(bytes.len() as u64, FLOAT32_WAV_HEADER_BYTES);
    assert_eq!(read_u32(&bytes, 4), 50);
    assert_eq!(read_u32(&bytes, 46), 0);
    assert_eq!(read_u32(&bytes, 54), 0);
}

#[test]
fn float32_riff_limit_accounts_for_the_larger_header() {
    let dir = TestDir::new();
    let path = dir.0.join("huge-float.wav");
    // One frame past the largest float payload whose RIFF size still fits u32.
    let frames = u64::from((u32::MAX - 50) / 8) + 1;
    assert!(matches!(
        publish_encoded(
            &path,
            48_000,
            0,
            frames,
            &Publication::CreateNew,
            ExportFormat::Float32,
            || Ok(Constant([0.0; 2])),
        ),
        Err(ExportError::Invalid("wav exceeds the RIFF size limit"))
    ));
    assert_eq!(fs::read_dir(&dir.0).expect("list directory").count(), 0);
}

#[test]
fn exports_empty_range_as_a_valid_header_only_wav() {
    let dir = TestDir::new();
    let path = dir.0.join("empty.wav");
    let project = project(vec![[0.0, 0.0], [0.0, 0.0]], 1.0);
    let report = render_new(&path, &project, 9, 0).expect("empty export");
    let bytes = fs::read(path).expect("read empty export");
    assert_eq!(report.frames, 0);
    assert_eq!(report.data_bytes, 0);
    assert_eq!(bytes.len(), 44);
    assert_eq!(read_u32(&bytes, 4), 36);
    assert_eq!(read_u32(&bytes, 40), 0);
}

#[test]
fn preserves_existing_destination_on_collision() {
    let dir = TestDir::new();
    let path = dir.0.join("existing.wav");
    fs::write(&path, b"keep this").expect("write destination");
    // This finite source would overflow during mixing. A known destination
    // must be refused before any render work or temporary-file creation.
    let project = project(vec![[f32::MAX, f32::MAX]; 2], 2.0);
    let error = render_new(&path, &project, 0, 1).expect_err("must not overwrite");
    assert!(matches!(error, ExportError::Io { source, .. }
        if source.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(fs::read(&path).expect("read existing"), b"keep this");
    assert_eq!(fs::read_dir(&dir.0).expect("list directory").count(), 1);
}

#[cfg(unix)]
#[test]
fn exports_to_a_long_valid_filename_without_expanding_its_temporary_name() {
    let dir = TestDir::new();
    let path = dir.0.join(format!("{}.wav", "x".repeat(240)));
    let project = project(vec![[0.25, -0.25]; 2], 1.0);
    render_new(&path, &project, 0, 2).expect("export long filename");
    assert_eq!(fs::metadata(path).expect("published").len(), 52);
    assert_eq!(fs::read_dir(&dir.0).expect("list directory").count(), 1);
}

#[test]
fn rejects_range_and_riff_overflow_before_creating_temporary_or_target() {
    let dir = TestDir::new();
    let project = project(vec![[0.0, 0.0], [0.0, 0.0]], 1.0);
    let range_path = dir.0.join("range.wav");
    assert!(matches!(
        render_new(&range_path, &project, u64::MAX, 1),
        Err(ExportError::Invalid("frame range overflows"))
    ));
    let size_path = dir.0.join("size.wav");
    assert!(matches!(
        render_new(&size_path, &project, 0, u64::MAX),
        Err(ExportError::Invalid("wav exceeds the RIFF size limit"))
    ));
    assert!(!range_path.exists());
    assert!(!size_path.exists());
    assert_eq!(fs::read_dir(&dir.0).expect("list directory").count(), 0);
}

#[test]
fn rejects_unrepresentable_sample_byte_rate_before_creating_output() {
    let dir = TestDir::new();
    let path = dir.0.join("rate.wav");
    let project = Project::new(u32::MAX / 2 + 1, Vec::new()).expect("project");
    assert!(matches!(
        render_new(&path, &project, 0, 0),
        Err(ExportError::Invalid("sample rate is too large"))
    ));
    assert!(!path.exists());
    assert_eq!(fs::read_dir(&dir.0).expect("list directory").count(), 0);
}

#[test]
fn rejects_non_finite_mix_and_retains_incomplete_temporary_file() {
    let dir = TestDir::new();
    let path = dir.0.join("overflow.wav");
    let audio = Audio::new(48_000, vec![[f32::MAX, f32::MAX]; 2]).expect("finite input");
    let clips = vec![
        Clip::new(audio.clone(), 0, 2, false).expect("first clip"),
        Clip::new(audio, 0, 2, false).expect("second clip"),
    ];
    let tracks = clips
        .into_iter()
        .map(|clip| Track::new(vec![clip], 2.0, false).expect("track"))
        .collect();
    let project = Project::new(48_000, tracks).expect("project");

    let (_, cause) = retained(render_new(&path, &project, 0, 1).unwrap_err());
    assert!(matches!(
        cause,
        ExportError::Invalid("render produced a non-finite sample")
    ));
    assert!(!path.exists());
    assert_eq!(fs::read_dir(&dir.0).expect("list directory").count(), 1);
}

#[test]
fn float32_block_with_a_non_finite_sample_does_not_publish() {
    let dir = TestDir::new();
    let path = dir.0.join("overflow.wav");
    let cancel = AtomicBool::new(false);
    let error = write_float_wav_new(
        &path,
        48_000,
        (FRAMES_PER_BLOCK + 3) as u64,
        &cancel,
        |output| {
            output.fill([0.5, -0.5]);
            if output.len() < FRAMES_PER_BLOCK {
                output[1][0] = f32::NAN;
            }
            Ok(())
        },
    )
    .unwrap_err();

    let (stage, cause) = retained(error);
    assert!(matches!(
        cause,
        ExportError::Invalid("render produced a non-finite sample")
    ));
    assert!(stage.exists());
    assert!(!path.exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn full_disk_during_staged_wav_write_preserves_existing_files() {
    struct Constant;
    impl BlockRenderer for Constant {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.5, -0.5]);
            Ok(())
        }
    }
    let mid_write_frames = (IO_BUFFER_BYTES / 4 + 1_024) as u64;
    for replace in [false, true] {
        for (frames, limit, operation) in [
            (2, 0, "flush the temporary wav"),
            (mid_write_frames, 3_000, "write samples"),
        ] {
            let dir = TestDir::new();
            let path = dir.0.join("output.wav");
            let project_path = dir.0.join("project.hex");
            fs::write(&project_path, b"original project").unwrap();
            if replace {
                fs::write(&path, b"original wav").unwrap();
            }
            let consent = Publication::confirmed_save(&path).unwrap();
            let _fault = write_fault::after(limit);
            let error = publish(&path, 48_000, 0, frames, &consent, || Ok(Constant)).unwrap_err();
            let (_, error) = retained(error);
            assert!(
                matches!(error, ExportError::Io { operation: actual, source }
                if actual == operation && source.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error()))
            );
            assert_eq!(fs::read(project_path).unwrap(), b"original project");
            if replace {
                assert_eq!(fs::read(&path).unwrap(), b"original wav");
            } else {
                assert!(!path.exists());
            }
            assert_eq!(
                fs::read_dir(&dir.0).unwrap().count(),
                2 + usize::from(replace)
            );
        }
    }
}

#[test]
fn pre_prepare_failure_creates_no_temporary_file() {
    struct UnusedRenderer;
    impl BlockRenderer for UnusedRenderer {
        fn render_block(&mut self, _: &mut [Frame]) -> Result<(), ExportError> {
            Ok(())
        }
    }
    let dir = TestDir::new();
    let target = dir.0.join("refused.wav");
    let error = publish_new(
        &target,
        48_000,
        0,
        256,
        || -> Result<UnusedRenderer, ExportError> {
            Err(ExportError::Invalid("pre-render preparation failed"))
        },
    )
    .unwrap_err();
    assert!(matches!(
        error,
        ExportError::Invalid("pre-render preparation failed")
    ));
    assert!(!target.exists());
    assert_eq!(
        fs::read_dir(&dir.0).unwrap().count(),
        0,
        "pre-prepare failure must leave zero temporary files on disk"
    );
}

#[test]
fn zero_frame_flac_export_is_refused_before_touching_disk() {
    struct UnusedRenderer;
    impl BlockRenderer for UnusedRenderer {
        fn render_block(&mut self, _: &mut [Frame]) -> Result<(), ExportError> {
            Ok(())
        }
    }
    let dir = TestDir::new();
    for format in [ExportFormat::Flac16, ExportFormat::Flac24] {
        let target = dir.0.join(format!("empty-{format:?}.flac"));
        let error = publish_encoded(
            &target,
            48_000,
            0,
            0,
            &Publication::CreateNew,
            format,
            || -> Result<UnusedRenderer, ExportError> { Ok(UnusedRenderer) },
        )
        .unwrap_err();
        assert!(matches!(error, ExportError::Invalid(_)));
        assert!(!target.exists());
    }
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn unsupported_directory_sync_errors_do_not_mask_real_io_errors() {
    assert!(is_unsupported_directory_sync(&io::Error::new(
        io::ErrorKind::Unsupported,
        "unsupported"
    )));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        for errno in [
            rustix::io::Errno::INVAL,
            rustix::io::Errno::NOTSUP,
            rustix::io::Errno::OPNOTSUPP,
        ] {
            assert!(is_unsupported_directory_sync(
                &io::Error::from_raw_os_error(errno.raw_os_error())
            ));
        }
        for errno in [rustix::io::Errno::IO, rustix::io::Errno::NOSPC] {
            assert!(!is_unsupported_directory_sync(
                &io::Error::from_raw_os_error(errno.raw_os_error())
            ));
        }
    }
    assert!(!is_unsupported_directory_sync(&io::Error::other(
        "injected directory sync failure"
    )));
}
