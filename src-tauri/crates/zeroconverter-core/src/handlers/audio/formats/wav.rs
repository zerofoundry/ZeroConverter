//! WAV output: 16-bit PCM, or 24-bit when the source has more than 16 bits.
use super::AudioFormatModule;
use crate::app_error::AppError;
use crate::conversion::types::ConversionResult;
use crate::conversion::types::FormatDescriptor;
use crate::handlers::audio::execute::{success_result, write_atomically};
use crate::handlers::audio::pcm;
use crate::handlers::audio::shape::{self, AudioOptions};
use hound::{WavSpec, WavWriter};
use std::path::Path;

pub const MODULE: AudioFormatModule = AudioFormatModule {
    descriptor: FormatDescriptor {
        id: "wav",
        canonical_extension: "wav",
        aliases: &[],
        can_read: true,
        can_write: true,
    },
    encoder: Some(encode),
    options: &[&shape::SAMPLE_RATE, &shape::CHANNELS],
};

pub fn encode(
    input: &Path,
    output: &Path,
    options: &AudioOptions,
) -> Result<ConversionResult, AppError> {
    let spec = shape::inspect_with(input, options)?;
    let depth = pcm::lossless_depth(input);
    let bits = depth.bits;
    let mut clipped = 0u64;
    let mut data_bytes = 0u64;
    let wav_spec = WavSpec {
        channels: spec.channels as u16,
        sample_rate: spec.sample_rate,
        bits_per_sample: bits as u16,
        sample_format: hound::SampleFormat::Int,
    };
    write_atomically(output, options, |temporary| {
        let mut writer =
            WavWriter::create(temporary, wav_spec).map_err(|e| AppError::Io(e.to_string()))?;
        shape::stream_with(input, options, |samples, found| {
            if found != spec {
                return Err(AppError::Execute(
                    "Source audio specification changed".into(),
                ));
            }
            data_bytes += samples.len() as u64 * u64::from(bits.div_ceil(8));
            if !fits_wav(data_bytes) {
                return Err(AppError::Execute(
                    "This recording is too long for WAV, which holds at most 4 GiB. Convert to FLAC instead.".into(),
                ));
            }
            clipped += pcm::count_clipped(samples);
            for &sample in samples {
                writer
                    .write_sample(pcm::to_int(sample, bits))
                    .map_err(|e| AppError::Io(e.to_string()))?;
            }
            Ok(())
        })?;
        writer.finalize().map_err(|e| AppError::Io(e.to_string()))
    })?;
    Ok(success_result(
        output,
        &pcm::lossless_message(
            "WAV",
            format!("Successfully converted to WAV ({bits}-bit)"),
            depth,
            clipped,
        ),
    ))
}

/// WAV's sizes are 32-bit: past 4 GiB they would wrap, and players would
/// stop early. 128 bytes cover every header.
fn fits_wav(data_bytes: u64) -> bool {
    data_bytes <= u64::from(u32::MAX) - 128
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_recording_past_the_32_bit_size_is_refused() {
        assert!(super::fits_wav(4_000_000_000));
        assert!(!super::fits_wav(u64::from(u32::MAX) - 100));
        assert!(!super::fits_wav(u64::from(u32::MAX) + 1000));
    }
}
