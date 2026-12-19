//! Immutable stack geometry for the oscillator pair and stereo spread plot.
//! Tuning is expressed as a ratio to the played frequency. The sub stays mono.
#[derive(Clone, Copy)]
pub struct Strand {
    pub ratio: f64,
    pub pan: f64,
}

pub fn stack(style: u32, count: usize, amount: f64, width: f64) -> ([Strand; 8], usize) {
    let mut strands = [Strand { ratio: 1., pan: 0. }; 8];
    if style == 0 {
        return (strands, 1);
    }
    let count = count.clamp(2, 8);
    for (i, strand) in strands[..count].iter_mut().enumerate() {
        let x = 2. * i as f64 / (count - 1) as f64 - 1.;
        let detune = x * amount.clamp(0., 1.) * 0.65;
        let semitones = match style {
            2 => detune * (0.6 + 0.4 * x.abs()) * 2.,
            3 => detune + if i % 2 == 1 { 7. } else { 0. },
            4 => detune + if i % 2 == 1 { 12. } else { 0. },
            _ => detune,
        };
        *strand = Strand {
            ratio: (semitones / 12.).exp2(),
            pan: x * width.clamp(0., 1.),
        };
    }
    (strands, count)
}
