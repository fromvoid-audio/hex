//! Control-only inputs share one compensation edge per fader and effect.
//! A processor's optional auxiliary input comes first. Modulation slots are
//! sorted by source ID and can address the same tap without advancing it again.
use super::*;

pub(super) fn prepare(
    project: &hex_project::Project,
    tracks: &[TrackPlan],
    builder: &mut Builder,
    count: usize,
) -> Result<Vec<(usize, KeyStage)>, Invalid> {
    let mut routes = Vec::new();
    routes
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve effect input routes"))?;
    routes.extend(
        project
            .sidechains()
            .iter()
            .map(|r| (r.device, None, r.source)),
    );
    routes.extend(
        project
            .audio_modulation_inputs()
            .map(|r| (r.device, Some(r.source), r.track)),
    );
    routes.sort_unstable_by_key(|&(device, source, _)| (device.value(), source));
    let mut stages = Vec::new();
    stages
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve keyed stages"))?;
    for group in routes.chunk_by(|a, b| a.0 == b.0) {
        let (device, first, _) = group[0];
        let sidechain = first.is_none();
        if sidechain {
            let effect = project
                .device(device)
                .ok_or(Invalid("sidechain destination device is missing"))?;
            if effect.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
                // The foreign host accepts either a key or dense parameter
                // lanes. Never discard a chosen track by preferring the key.
                if group.len() > 1 {
                    return Err(Invalid(
                        "plug-in sidechain and routed modulation require separate stages",
                    ));
                }
            } else {
                let capabilities = crate::native_device_port_capabilities_for_class(
                    crate::NativeDeviceClass::Effect,
                    effect.state().type_id(),
                )?;
                if !capabilities.has_sidechain_input() {
                    return Err(Invalid(
                        "sidechain destination device has no sidechain input port",
                    ));
                }
            }
        }
        // Frozen tracks play baked PCM without their live chain.
        if let Ok(RoutingOwner::Track(id)) = project.modulation_input_destination(device)
            && project.track(id).is_some_and(hex_project::Track::is_frozen)
        {
            continue;
        }
        let destination = builder
            .nodes
            .iter()
            .position(|(id, _)| *id == NodeId::Device(device.value()))
            .ok_or(Invalid("control destination was not prepared"))?;
        let main_edge = builder
            .edges
            .iter()
            .position(|&(_, to)| to == destination)
            .ok_or(Invalid("control destination main edge was not prepared"))?;
        let mut taps: Vec<KeyTap> = Vec::new();
        let mut bindings = Vec::new();
        taps.try_reserve_exact(group.len())
            .map_err(|_| Invalid("could not reserve control taps"))?;
        bindings
            .try_reserve_exact(group.len() - usize::from(sidechain))
            .map_err(|_| Invalid("could not reserve control bindings"))?;
        for &(_, modulator, source) in group {
            let source_track = tracks
                .iter()
                .position(|track| track.id == Some(source))
                .ok_or(Invalid("control source was not prepared"))?;
            let lane = taps
                .iter()
                .position(|tap| tap.source_track == source_track)
                .unwrap_or_else(|| {
                    let key_edge = builder.edge(tracks[source_track].fader, destination);
                    taps.push(KeyTap {
                        source_track,
                        key_edge,
                    });
                    taps.len() - 1
                });
            if let Some(id) = modulator {
                bindings.push((id, lane));
            }
        }
        stages.push((
            destination,
            KeyStage {
                main_edge,
                sidechain,
                taps,
                bindings,
            },
        ));
    }
    Ok(stages)
}
