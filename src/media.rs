//! RIFF/WAVE inspection and bounded PCM sample decoding for SawitOS.
//!
//! The parser validates PCM WAV geometry. Audio output is a separate device
//! driver and is deliberately not emulated by this module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaveError {
    InvalidHeader,
    UnsupportedEncoding,
    UnsupportedChannels,
    UnsupportedSampleRate,
    UnsupportedBitDepth,
    InvalidChunk,
    TruncatedData,
    OutputTooSmall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaveInfo {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub block_align: u16,
    pub data_offset: usize,
    pub data_length: usize,
    pub duration_millis: u64,
}

pub fn inspect(input: &[u8]) -> Result<WaveInfo, WaveError> {
    if input.len() < 12 || &input[..4] != b"RIFF" || &input[8..12] != b"WAVE" {
        return Err(WaveError::InvalidHeader);
    }
    let riff_length = read_u32(input, 4)? as usize;
    let riff_end = riff_length.checked_add(8).ok_or(WaveError::InvalidChunk)?;
    if riff_end > input.len() || riff_end < 12 {
        return Err(WaveError::TruncatedData);
    }

    let mut format: Option<(u16, u16, u32, u16, u16)> = None;
    let mut data: Option<(usize, usize)> = None;
    let mut cursor = 12usize;
    while cursor.checked_add(8).is_some_and(|end| end <= riff_end) {
        let chunk_length = read_u32(input, cursor + 4)? as usize;
        let chunk_start = cursor + 8;
        let chunk_end = chunk_start
            .checked_add(chunk_length)
            .ok_or(WaveError::InvalidChunk)?;
        if chunk_end > riff_end {
            return Err(WaveError::TruncatedData);
        }
        match &input[cursor..cursor + 4] {
            b"fmt " => {
                if chunk_length < 16 {
                    return Err(WaveError::InvalidChunk);
                }
                format = Some((
                    read_u16(input, chunk_start)?,
                    read_u16(input, chunk_start + 2)?,
                    read_u32(input, chunk_start + 4)?,
                    read_u16(input, chunk_start + 12)?,
                    read_u16(input, chunk_start + 14)?,
                ));
            }
            b"data" => data = Some((chunk_start, chunk_length)),
            _ => {}
        }
        cursor = chunk_end
            .checked_add(chunk_length & 1)
            .ok_or(WaveError::InvalidChunk)?;
    }

    let (encoding, channels, sample_rate, block_align, bits) =
        format.ok_or(WaveError::InvalidChunk)?;
    if encoding != 1 {
        return Err(WaveError::UnsupportedEncoding);
    }
    if !(channels == 1 || channels == 2) {
        return Err(WaveError::UnsupportedChannels);
    }
    if !(8_000..=48_000).contains(&sample_rate) {
        return Err(WaveError::UnsupportedSampleRate);
    }
    if !(bits == 8 || bits == 16) {
        return Err(WaveError::UnsupportedBitDepth);
    }
    let expected_align = channels
        .checked_mul(bits / 8)
        .ok_or(WaveError::InvalidChunk)?;
    if block_align != expected_align {
        return Err(WaveError::InvalidChunk);
    }
    let (data_offset, data_length) = data.ok_or(WaveError::InvalidChunk)?;
    if data_length % usize::from(block_align) != 0 {
        return Err(WaveError::InvalidChunk);
    }
    let frames = data_length / usize::from(block_align);
    let duration_millis = (frames as u64)
        .checked_mul(1000)
        .ok_or(WaveError::InvalidChunk)?
        / u64::from(sample_rate);

    Ok(WaveInfo {
        channels,
        sample_rate,
        bits_per_sample: bits,
        block_align,
        data_offset,
        data_length,
        duration_millis,
    })
}

/// Converts a bounded range of PCM samples to signed 16-bit mono samples.
pub fn decode_mono(
    input: &[u8],
    info: WaveInfo,
    first_frame: usize,
    output: &mut [i16],
) -> Result<usize, WaveError> {
    let frames = info.data_length / usize::from(info.block_align);
    if first_frame >= frames {
        return Ok(0);
    }
    let count = output.len().min(frames - first_frame);
    let bytes_per_sample = usize::from(info.bits_per_sample / 8);
    for (index, sample) in output[..count].iter_mut().enumerate() {
        let frame_offset = info
            .data_offset
            .checked_add((first_frame + index) * usize::from(info.block_align))
            .ok_or(WaveError::InvalidChunk)?;
        if frame_offset + usize::from(info.block_align) > input.len() {
            return Err(WaveError::TruncatedData);
        }
        let mut sum = 0i32;
        for channel in 0..usize::from(info.channels) {
            let offset = frame_offset + channel * bytes_per_sample;
            let value = if info.bits_per_sample == 8 {
                (i32::from(input[offset]) - 128) << 8
            } else {
                i32::from(i16::from_le_bytes([input[offset], input[offset + 1]]))
            };
            sum += value;
        }
        *sample = (sum / i32::from(info.channels)) as i16;
    }
    Ok(count)
}

fn read_u16(input: &[u8], offset: usize) -> Result<u16, WaveError> {
    let bytes = input
        .get(offset..offset + 2)
        .ok_or(WaveError::TruncatedData)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(input: &[u8], offset: usize) -> Result<u32, WaveError> {
    let bytes = input
        .get(offset..offset + 4)
        .ok_or(WaveError::TruncatedData)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_wave() -> [u8; 48] {
        let mut bytes = [0u8; 48];
        bytes[..4].copy_from_slice(b"RIFF");
        bytes[4..8].copy_from_slice(&40u32.to_le_bytes());
        bytes[8..12].copy_from_slice(b"WAVE");
        bytes[12..16].copy_from_slice(b"fmt ");
        bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
        bytes[20..22].copy_from_slice(&1u16.to_le_bytes());
        bytes[22..24].copy_from_slice(&1u16.to_le_bytes());
        bytes[24..28].copy_from_slice(&8000u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&8000u32.to_le_bytes());
        bytes[32..34].copy_from_slice(&1u16.to_le_bytes());
        bytes[34..36].copy_from_slice(&8u16.to_le_bytes());
        bytes[36..40].copy_from_slice(b"data");
        bytes[40..44].copy_from_slice(&4u32.to_le_bytes());
        bytes[44..48].copy_from_slice(&[0, 64, 128, 255]);
        bytes
    }

    #[test]
    fn inspects_and_decodes_pcm_wave() {
        let input = sample_wave();
        let info = inspect(&input).unwrap();
        assert_eq!(info.duration_millis, 0);
        assert_eq!(info.data_length, 4);
        let mut output = [0i16; 4];
        assert_eq!(decode_mono(&input, info, 0, &mut output), Ok(4));
        assert_eq!(output, [-32768, -16384, 0, 32512]);
    }

    #[test]
    fn rejects_compressed_wave() {
        let mut input = sample_wave();
        input[20..22].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(inspect(&input), Err(WaveError::UnsupportedEncoding));
    }
}
