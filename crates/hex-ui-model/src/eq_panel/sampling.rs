//! Control-side authored response sampling; no live/audio ownership.
use super::axes;
use hex_devices::eq::EqState;

// Same 256-query limit as the registered response API and shared graph. All
// 64 authored bands retain a center and two shoulder samples, even at capacity.
const MAX_RESPONSE_POINTS: usize = 256;
const BASE_RESPONSE_POINTS: usize = 96;
const MIN_FREQUENCY_HZ: f32 = 20.0;
const MAX_SHOULDER_HALF_WIDTH: f32 = 16.0;
pub type Curves = [Vec<[f32; 2]>; 2];

pub fn frequencies(state: &EqState, rate: u32) -> Vec<f32> {
    let upper = axes::upper(rate);
    if !upper.is_finite() || upper <= MIN_FREQUENCY_HZ {
        return vec![MIN_FREQUENCY_HZ];
    }
    let active = state.nodes.iter().filter(|node| node.enabled).count();
    let base =
        BASE_RESPONSE_POINTS.min(MAX_RESPONSE_POINTS.saturating_sub(active.saturating_mul(3)));
    let capacity = base
        .saturating_add(active.saturating_mul(3))
        .min(MAX_RESPONSE_POINTS);
    let mut points = Vec::with_capacity(capacity);
    let log_span = (upper / MIN_FREQUENCY_HZ).ln();
    let denom = base.saturating_sub(1);
    for i in 0..base {
        let t = if denom == 0 {
            0.0
        } else {
            i as f32 / denom as f32
        };
        points.push((MIN_FREQUENCY_HZ * (log_span * t).exp()).clamp(MIN_FREQUENCY_HZ, upper));
    }
    for node in state.nodes.iter().filter(|node| node.enabled) {
        if points.len() >= MAX_RESPONSE_POINTS {
            break;
        }
        if !node.frequency_hz.is_finite() || node.frequency_hz <= 0.0 {
            continue;
        }
        let center = node.frequency_hz.clamp(MIN_FREQUENCY_HZ, upper);
        // Bounded shoulders make narrow authored features readable. These are
        // display samples, not a second filter/Q law or a uniform-error promise.
        if node.q.is_finite() && node.q > 0.0 {
            let half_width = (0.5 / node.q).min(MAX_SHOULDER_HALF_WIDTH);
            for f in [
                center * (-half_width).exp(),
                center,
                center * half_width.exp(),
            ] {
                if points.len() >= MAX_RESPONSE_POINTS {
                    break;
                }
                if f.is_finite() {
                    points.push(f.clamp(MIN_FREQUENCY_HZ, upper));
                }
            }
        } else {
            points.push(center);
        }
    }
    if points.is_empty() {
        points.push(MIN_FREQUENCY_HZ);
    }
    points.sort_unstable_by(f32::total_cmp);
    points.dedup();
    points
}

pub fn curves(
    state: &EqState,
    rate: u32,
    sample: impl FnOnce(&[f32]) -> Option<Vec<[f32; 2]>>,
) -> Option<Curves> {
    let frequencies = frequencies(state, rate);
    let response = sample(&frequencies)?;
    Some(std::array::from_fn(|channel| {
        frequencies
            .iter()
            .zip(&response)
            .map(|(frequency, m)| {
                [
                    axes::x(*frequency, rate),
                    ((m[channel].max(0.00001).log10() * 20.0 + 24.0) / 48.0).clamp(0.0, 1.0),
                ]
            })
            .collect()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_devices::eq::{Node, NodeId};

    fn test_node(id: u64, frequency_hz: f32, q: f32) -> Node {
        let mut node = Node::new(NodeId::new(id + 1).unwrap(), 1_000.0, 0.0, 0).unwrap();
        node.frequency_hz = frequency_hz;
        node.q = q;
        node
    }

    #[test]
    fn frequencies_guard_low_rate_excess_nodes_and_malformed_parameters() {
        let state = EqState {
            nodes: vec![
                test_node(0, 1_000.0, 0.0),
                test_node(1, 2_000.0, -2.0),
                test_node(2, 3_000.0, f32::NAN),
                test_node(3, 4_000.0, f32::INFINITY),
                test_node(4, 5_000.0, f32::MIN_POSITIVE),
                test_node(5, f32::NAN, 1.0),
                test_node(6, f32::INFINITY, 1.0),
                test_node(7, -100.0, 1.0),
            ],
            ..Default::default()
        };

        for rate in [0, 1, 40, 41, 48_000] {
            let freqs = frequencies(&state, rate);
            let top = axes::upper(rate);
            assert!(!freqs.is_empty() && freqs.len() <= MAX_RESPONSE_POINTS);
            assert!(
                freqs
                    .iter()
                    .all(|&f| f.is_finite() && (MIN_FREQUENCY_HZ..=top).contains(&f)),
                "rate={rate} emitted out-of-range frequency: {freqs:?}"
            );
            assert!(freqs.windows(2).all(|w| w[0] < w[1]));
        }

        // Exact boundary where MAX_RESPONSE_POINTS - 3 * 85 == 1 (base == 1) and > 85 active nodes.
        for count in [85usize, 100usize] {
            let dense = EqState {
                nodes: (0..count)
                    .map(|i| test_node(i as u64, 50.0 + i as f32 * 100.0, 2.0))
                    .collect(),
                ..Default::default()
            };
            let freqs = frequencies(&dense, 48_000);
            assert!(!freqs.is_empty() && freqs.len() <= MAX_RESPONSE_POINTS);
            assert!(freqs.iter().all(|f| f.is_finite()));
            assert!(freqs.windows(2).all(|w| w[0] < w[1]));
        }
    }
}
