//! An armed scene owns one namespace and one capture job. The output callback
//! publishes the print. The input drain aligns each pair before disk I/O.
use super::super::{console, live_writer::Sink};
use super::*;
use crate::input_capture::{InputPhase, PairCapture, SceneInput};
use std::{sync::atomic::Ordering::Acquire, time::Instant};

const STALLED: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(1);

fn lanes(reader: &Reader) -> impl Iterator<Item = &Arc<console::Take>> {
    reader
        .console
        .iter()
        .filter(|_| !reader.sources().is_empty())
        .chain(&reader.scene_inputs)
}

pub(crate) fn previews(reader: &Reader) -> Vec<(u64, LiveWaveform)> {
    lanes(reader)
        .map(|lane| (lane.scene_track(), LiveWaveform::default()))
        .collect()
}

/// Call after arming the scene. The optional interface must have exactly the
/// selected pairs in capture order. A print alone can use the regular writer.
pub fn spawn_scene_writer(
    reader: Reader,
    input: Option<PairCapture>,
    resolve_root: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    dir_name: String,
) -> io::Result<TakeWriteJob> {
    let Some(owner) = reader.scene_owner.clone() else {
        return Err(io::Error::other("arm the scene before starting its writer"));
    };
    if reader.scene_inputs.is_empty() && input.is_none() {
        return spawn_take_writer(reader, resolve_root, dir_name);
    }
    let Some(input) = input.filter(|_| !reader.scene_inputs.is_empty()) else {
        reader.abort_scene();
        return Err(io::Error::other("the scene input selection changed"));
    };
    let scene = previews(&reader);
    let publishing = scene.clone();
    let scene_stop = Some(input.stop_handle_on_control());
    let (complete, result) = mpsc::sync_channel(1);
    let stop = Some((Arc::clone(&reader.state), Arc::clone(&reader.wake)));
    let handle = thread::Builder::new()
        .name("hex-scene-takes".into())
        .spawn(move || {
            let root = resolve_root().and_then(|root| reader.prepare_recording_root(root));
            let outcome = write_take_in_root(root, &dir_name, |directory| {
                wait_for_input(&reader, &input, STALLED)?;
                let files = SceneFiles::open(&reader, directory, publishing)?;
                let capture =
                    SceneInput::begin_on_worker(input, reader).map_err(io::Error::other)?;
                files.run(capture, STALLED)
            });
            if outcome.is_err() {
                owner.abort_scene();
            }
            let _ = complete.send(outcome);
        })?;
    Ok(TakeWriteJob {
        preview: LiveWaveform::default(),
        preview_source: None,
        scene,
        scene_stop,
        result,
        handle: Some(handle),
        stop,
    })
}

fn wait_for_input(reader: &Reader, input: &PairCapture, timeout: Duration) -> io::Result<()> {
    let start = Instant::now();
    loop {
        if reader.scene_cancelled() || reader.state.load(Acquire) != super::super::PENDING {
            return Err(io::Error::other("scene recording was cancelled"));
        }
        match input.phase() {
            InputPhase::Ready | InputPhase::Capturing => return Ok(()),
            InputPhase::Opening if start.elapsed() < timeout => thread::park_timeout(POLL),
            InputPhase::Opening => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "scene input did not open",
                ));
            }
            _ => return Err(io::Error::other("scene input is unavailable")),
        }
    }
}

struct Lane {
    track: u64,
    take: Arc<console::Take>,
    path: PathBuf,
    sink: Sink<recovery::TakeFile>,
    preview: LiveWaveform,
    submitted: u64,
}

pub(crate) struct SceneFiles {
    rate: u32,
    files: Vec<Lane>,
}
impl SceneFiles {
    pub(crate) fn open(
        reader: &Reader,
        directory: &Path,
        previews: Vec<(u64, LiveWaveform)>,
    ) -> io::Result<Self> {
        if reader.scene_inputs.is_empty()
            || !lanes(reader)
                .map(|t| t.scene_track())
                .eq(previews.iter().map(|(track, _)| *track))
        {
            return Err(io::Error::other(
                "scene destinations do not match the capture",
            ));
        }
        std::fs::create_dir(directory)?;
        let rate = reader.sample_rate();
        let mut files = Vec::with_capacity(previews.len());
        for (take, (track, preview)) in lanes(reader).zip(previews) {
            let path = directory.join(format!("track-{track}.wav"));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            write_open_header(&mut file, rate)?;
            let source = reader
                .sources()
                .contains(&Source::Track(track))
                .then_some(Source::Track(track));
            let file = recovery::TakeFile::new(file, &path, rate, source, Some(take), 0)?;
            let sink = Sink::new(file, Some(take))?;
            files.push(Lane {
                track,
                take: take.clone(),
                path,
                sink,
                preview,
                submitted: 0,
            });
        }
        Ok(Self { rate, files })
    }

    pub(crate) fn run(mut self, mut scene: SceneInput, timeout: Duration) -> io::Result<Takes> {
        let mut activity = Instant::now();
        let mut packets = scene.packets();
        let terminal = loop {
            let seen = scene.output.wake_generation();
            match self.poll(&mut scene) {
                Ok(None) => {}
                result => break result,
            }
            if packets != scene.packets() {
                packets = scene.packets();
                activity = Instant::now();
            } else if activity.elapsed() >= timeout {
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "scene input or output clock stopped advancing",
                ));
            }
            scene.output.wait_for_activity(seen, POLL);
        };
        if terminal.is_err() {
            scene.output.abort_scene();
        }
        drop(scene);
        self.finish(terminal)
    }

    /// Even a failed poll may have published a complete prefix. Offer it to
    /// every healthy sink, including those after a failed sibling.
    pub(crate) fn poll(&mut self, scene: &mut SceneInput) -> io::Result<Option<u64>> {
        let terminal = scene.poll_on_worker().map_err(io::Error::other);
        let mut failure = None;
        let mut block = [[0.; 2]; FRAMES];
        for lane in &mut self.files {
            let end = scene.confirmed_frames().min(lane.take.available());
            if lane.take.writer.snapshot(&lane.take).failed {
                failure.get_or_insert_with(|| io::Error::other("scene WAV writer stopped"));
                continue;
            }
            while lane.submitted < end {
                let count = (end - lane.submitted).min(FRAMES as u64) as usize;
                let data = &mut block[..count];
                if !lane.take.copy_confirmed(lane.submitted, data) {
                    failure.get_or_insert_with(|| io::Error::other("missing scene audio"));
                    break;
                }
                if let Err(error) = lane.sink.submit(lane.submitted, data, |_| {
                    Err(io::Error::other("missing scene reservation"))
                }) {
                    failure.get_or_insert(error);
                    break;
                }
                lane.preview.append(data);
                lane.submitted += count as u64;
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        terminal
    }

    /// Finalize each actual saved prefix even after a sibling's write, join,
    /// header or sync failure. Only equal complete files are importable.
    pub(crate) fn finish(self, terminal: io::Result<Option<u64>>) -> io::Result<Takes> {
        let mut takes = Vec::with_capacity(self.files.len());
        let mut failure = None;
        let expected = match terminal {
            Ok(Some(n)) if n != 0 => n,
            Ok(_) => {
                failure = Some(io::Error::other("scene recording is incomplete"));
                0
            }
            Err(e) => {
                failure = Some(e);
                0
            }
        };
        for lane in self.files {
            let (mut file, saved, result) = match lane.sink.finish(lane.submitted) {
                Ok(result) => result,
                Err(error) => {
                    failure.get_or_insert(error);
                    continue;
                }
            };
            if let Err(error) = result {
                failure.get_or_insert(error);
            }
            if let Err(error) = finalize(&mut file, self.rate, saved) {
                failure.get_or_insert(error);
                continue;
            }
            if saved != expected
                || lane.take.length() != Some(expected)
                || lane.take.available() != expected
            {
                failure.get_or_insert_with(|| {
                    io::Error::other("scene files did not reach one confirmed finish")
                });
                continue;
            }
            takes.push(Take {
                source: Source::Track(lane.track),
                path: lane.path,
                frames: saved,
                sample_rate: self.rate,
                timing: Arc::default(),
            });
        }
        if let Some(error) = failure {
            return Err(error);
        }
        for take in &takes {
            recovery::clear(&take.path)?;
        }
        Ok(Takes {
            takes,
            end: End::Stopped,
            write_error: None,
        })
    }
}
