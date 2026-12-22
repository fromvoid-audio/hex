use super::*;
use crate::audio_sources::granular_tests::Fixture;
use hex_project::{ClipCommand, Command, Created, WarpMode};
use std::cell::Cell;

#[derive(Default)]
struct AdmissionProbe {
    inspections: Cell<usize>,
    captured: Option<(usize, usize)>,
}

impl WorkerAudioSink for AdmissionProbe {
    fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
        Ok(48_000)
    }
    fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
    fn poll(&mut self) {}
    fn close(&mut self) {}
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        self.inspections.set(self.inspections.get() + 1);
        [DeviceResourceAdmission::default(); 3]
    }
    fn prepare_resident_file_metadata(
        &mut self,
        input: ResidentFileInput<'_>,
    ) -> Result<Option<ResidentFileMetadata>, String> {
        self.captured = Some((input.repitches.len(), input.granulars.len()));
        Err("stop at metadata capture".into())
    }
}

#[test]
fn derived_admission_does_not_rescan_prior_roots_per_clip() {
    let session = Session::new(48_000, 16, 1024)
        .unwrap()
        .with_native_reservation(sampler_export::tests::reservation())
        .unwrap();
    let old = Session::new(48_000, 16, 1024).unwrap();
    let cancelled = AtomicBool::new(true);
    let mut inputs = session
        .document_replacement_inputs(&old, Default::default(), None)
        .unwrap();
    for count in [4, 16] {
        let mut fixture = Fixture::new(WarpMode::RePitch, false);
        let mut clip = fixture.clip;
        for i in 1..count {
            let Created::Clip(next) = fixture
                .editor
                .execute(Command::from(ClipCommand::DuplicateClip(clip)))
                .unwrap()
            else {
                panic!("duplicate")
            };
            clip = next;
            if i % 2 == 0 {
                let project = fixture.editor.project();
                let warp = hex_project::default_audio_warp(
                    project.clip(clip).unwrap(),
                    project.tempo_map(),
                    WarpMode::Tones { grain_ms: 32 + i },
                )
                .unwrap();
                fixture
                    .editor
                    .execute(Command::from(ClipCommand::SetAudioClipWarp {
                        clip,
                        settings: Some(warp),
                    }))
                    .unwrap();
            }
        }
        let project = fixture.editor.project();
        let resources = PreparedDeviceResources::prepare_on_control(
            &session.native_assets,
            project,
            1 << 20,
            inputs.shutdown,
        )
        .unwrap();
        let bank = fixture.bank();
        let prepare = |inputs: &Inputs<'_>, probe: &mut AdmissionProbe| {
            inputs.prepare_file_sources(
                project,
                &bank,
                probe,
                &resources,
                0,
                hex_engine::AudioSourceContext {
                    project_generation: 1,
                    editor_revision: 1,
                },
            )
        };
        let mut probe = AdmissionProbe::default();
        let result = prepare(&inputs, &mut probe);
        assert!(
            matches!(result, Err(SessionError::NativeAudio(ref e)) if e == "stop at metadata capture"),
            "{:?}",
            result.err()
        );
        assert_eq!(probe.captured, Some((1, count as usize / 2 - 1)));
        assert!(
            probe.inspections.get() <= 3,
            "{} full inspections for {count} clips",
            probe.inspections.get()
        );

        let mut probe = AdmissionProbe::default();
        inputs.cancel = Some(&cancelled);
        assert!(matches!(
            prepare(&inputs, &mut probe),
            Err(SessionError::Invalid("resident preparation cancelled"))
        ));
        assert_eq!(probe.inspections.get(), 0);
        assert!(probe.captured.is_none());
        inputs.cancel = None;
    }
}
