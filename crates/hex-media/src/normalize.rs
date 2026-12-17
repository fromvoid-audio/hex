//! Worker-only peak normalization. Keep every byte outside the audio payload.
use crate::{
    ImportError, MAX_RESIDENT_HEADER_COUNT,
    aiff::AiffEncoding,
    file_identity::{Observation, open_source},
    media::{self, MediaLayout},
};
use std::{
    fs::{self, File},
    io::{self, Cursor, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// Replace a writable regular sample atomically after checking the original
/// identity again. Returns false for silence or an already full-scale peak.
/// One shared gain preserves channel balance. Compressed sources are refused.
pub fn normalize_sample_file(path: &Path) -> io::Result<bool> {
    const MAX_BYTES: usize = 256 * 1024 * 1024;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.permissions().readonly() {
        return Err(io::Error::other(
            "choose a writable sample file, not a link",
        ));
    }
    let original = Observation::of(&metadata);
    let (mut source, opened) = open_source(path).map_err(io::Error::other)?;
    if original != Observation::of(&opened) || original.identity().is_none() {
        return Err(io::Error::other("sample changed or cannot be verified"));
    }
    let mut bytes =
        crate::read_bounded(&mut source, opened.len(), MAX_BYTES, &crate::NOT_CANCELLED)
            .map_err(io::Error::other)?;
    if !normalize(&mut bytes).map_err(io::Error::other)? {
        return Ok(false);
    }
    publish(path, &metadata, &bytes)?;
    Ok(true)
}

fn publish(path: &Path, metadata: &fs::Metadata, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".hex-normalize-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = File::create_new(&temp)?;
    let result = (|| {
        output.set_permissions(metadata.permissions())?;
        output.write_all(bytes)?;
        output.sync_all()?;
        drop(output);
        if Observation::of(&fs::symlink_metadata(path)?) != Observation::of(metadata) {
            return Err(io::Error::other("sample changed during normalization"));
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn normalize(bytes: &mut [u8]) -> Result<bool, ImportError> {
    let layout = media::scan(
        &mut Cursor::new(&*bytes),
        bytes.len() as u64,
        MAX_RESIDENT_HEADER_COUNT,
    )?;
    let bits = layout.bits_per_sample();
    let (offset, len, big_endian, unsigned) = match &layout {
        MediaLayout::Wav(w)
            if w.format.valid_bits == bits && matches!(w.format.encoding, 1 | 3) =>
        {
            (w.data_offset, w.data_bytes, false, bits == 8)
        }
        MediaLayout::Aiff(a)
            if matches!(
                a.format.encoding,
                AiffEncoding::PcmBe | AiffEncoding::PcmLe | AiffEncoding::FloatBe
            ) =>
        {
            (
                a.data_offset,
                a.data_bytes,
                a.format.encoding != AiffEncoding::PcmLe,
                false,
            )
        }
        _ => {
            return Err(ImportError::Invalid(
                "normalize requires pcm or float wav or aiff",
            ));
        }
    };
    let data = bytes
        .get_mut(offset as usize..)
        .and_then(|b| b.get_mut(..len as usize))
        .ok_or(ImportError::Invalid("invalid sample range"))?;
    let width = usize::from(bits / 8);
    let float = layout.compat_encoding() == 3;
    // Convert to little endian and signed PCM in the private buffer only.
    let read = |b: &[u8]| -> f64 {
        let mut word = [0; 8];
        word[..width].copy_from_slice(b);
        let raw = u64::from_le_bytes(word);
        match (float, bits) {
            (true, 32) => f64::from(f32::from_bits(raw as u32)),
            (true, 64) => f64::from_bits(raw),
            _ => (((raw << (64 - bits)) as i64) >> (64 - bits)) as f64,
        }
    };
    let mut peak = 0.0_f64;
    for sample in data.chunks_exact_mut(width) {
        if big_endian {
            sample.reverse();
        }
        if unsigned {
            sample[0] ^= 128;
        }
        let value = read(sample);
        if !value.is_finite() {
            return Err(ImportError::Invalid("cannot normalize non-finite audio"));
        }
        peak = peak.max(value.abs());
    }
    let target = if float {
        1.0
    } else {
        ((1_u64 << (bits - 1)) - 1) as f64
    };
    if peak == 0.0 || peak == target || (!float && peak > target) {
        return Ok(false);
    }
    for sample in data.chunks_exact_mut(width) {
        let value = read(sample) / peak * target;
        let raw = match (float, bits) {
            (true, 32) => u64::from((value as f32).to_bits()),
            (true, 64) => value.to_bits(),
            _ => value.round() as i64 as u64,
        };
        sample.copy_from_slice(&raw.to_le_bytes()[..width]);
        if unsigned {
            sample[0] ^= 128;
        }
        if big_endian {
            sample.reverse();
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_refuses_external_replacement_and_removes_staging_file() {
        let dir = crate::test_temp::TestTempDir::new("normalize-conflict");
        let path = dir.join("sample.wav");
        fs::write(&path, b"old").unwrap();
        let original = fs::metadata(&path).unwrap();
        fs::write(&path, b"external edit").unwrap();
        assert!(publish(&path, &original, b"normalized").is_err());
        assert_eq!(fs::read(path).unwrap(), b"external edit");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}
